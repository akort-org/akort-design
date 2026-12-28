//! Which node drew which commands of a list, and the clips and masks around it.

use std::collections::BTreeMap;
use std::ops::Range;

use serde::Serialize;

use super::charge::{ArenaItem, push_charged, slot_bytes};
use super::{DisplayList, PaintCmd};
use crate::error::DesignResult;
use crate::ir::{
    ColorRgba, MaskKind, NodeDetails, NodeId, NodeKind, OccurrenceId, PaintKindDetails, SourceSpan,
    Transform2D,
};
use crate::layout::transformed_rect_aabb;
use crate::limits::{MemoryReservation, RequestMemoryBudget, ReservationHandle};

/// For the node table and the details of one frame, apart from the memory of its request.
pub(crate) const MAX_FRAME_METADATA_BYTES: usize = 128 * 1024 * 1024;

/// Index of a row in [`DisplayList::nodes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProvenanceId(pub u32);

/// Index of a row in [`DisplayList::clip_scopes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClipScopeId(pub u32);

/// One node that a list draws, in the order in which their commands begin.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeProvenance {
    pub occurrence_id: OccurrenceId,
    pub node_id: NodeId,
    pub kind: NodeKind,
    pub parent: Option<ProvenanceId>,
    /// Half open: from its `BeginSubtree` to the command behind its `EndSubtree`.
    pub commands: Range<u32>,
    /// Drawn by its parent in closed form, which has the same `commands`.
    pub is_inlined: bool,
    /// The innermost clip or mask that cuts it; what draws a mask is not cut by that mask.
    pub clip: Option<ClipScopeId>,
    /// From the box of the node, `[0, 0, w, h]`, to the scene.
    pub transform: Transform2D,
    pub size: [f32; 2],
    /// Of that box, without strokes and effects: `[x0, y0, x1, y1]`.
    pub scene_bounds: [f32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ClipKind {
    Clip,
    InvertedClip,
    Mask(MaskKind),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClipOwner {
    /// The node that clips its content.
    Node(ProvenanceId),
    /// The layer that masks its siblings. It has no row where it is a plain outline.
    Mask {
        occurrence_id: OccurrenceId,
        node_id: NodeId,
    },
    /// In lists that were not recorded from a document.
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClipScope {
    /// Its `PushClip` or `PushMaskGroup`.
    pub command: u32,
    /// The `BeginMaskContent` of a mask group; the commands between the two draw the mask.
    pub content: Option<u32>,
    pub kind: ClipKind,
    pub parent: Option<ClipScopeId>,
    pub owner: ClipOwner,
}

/// Why a list has no node table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodesLost {
    TooMuchMemory { limit: usize },
    DoesNotFit,
}

/// What a recorder keeps about the nodes it draws.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) enum NodeNotes<'a> {
    /// Pattern cells and underlays.
    Off,
    #[default]
    Provenance,
    Details {
        sources: Option<&'a BTreeMap<NodeId, SourceSpan>>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NodeFacts {
    pub(crate) occurrence_id: OccurrenceId,
    pub(crate) node_id: NodeId,
    pub(crate) kind: NodeKind,
    pub(crate) transform: Transform2D,
    pub(crate) size: [f32; 2],
    pub(crate) scene_bounds: [f32; 4],
}

impl NodeFacts {
    pub(super) fn with_kind(
        (occurrence_id, node_id): (OccurrenceId, NodeId),
        kind: NodeKind,
        transform: Transform2D,
        size: [f32; 2],
    ) -> Self {
        let bounds = transformed_rect_aabb(transform, 0.0, 0.0, size[0], size[1]);
        Self {
            occurrence_id,
            node_id,
            kind,
            transform,
            size,
            scene_bounds: bounds.into(),
        }
    }

    #[cfg(test)]
    pub(super) fn new(ids: (OccurrenceId, NodeId), transform: Transform2D, size: [f32; 2]) -> Self {
        Self::with_kind(ids, NodeKind::Frame, transform, size)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct MarkedNode {
    pub(super) facts: NodeFacts,
    pub(super) details: Option<Box<NodeDetails>>,
}

impl MarkedNode {
    fn heap_bytes(&self) -> usize {
        let ids = self.facts.occurrence_id.capacity() + self.facts.node_id.capacity();
        let details = self.details.as_deref();
        ids + details.map_or(0, |it| size_of::<NodeDetails>() + it.heap_bytes())
    }
}

/// Belongs to the `BeginSubtree` or `PushMaskGroup` with the same rank among such commands.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum NodeMark {
    Subtree {
        node: Option<MarkedNode>,
        /// Boxed, as few nodes have one.
        inlined: Option<Box<MarkedNode>>,
    },
    Mask(Option<(OccurrenceId, NodeId)>),
}

impl NodeMark {
    /// The empty mark of `cmd`, if that has one.
    pub(super) fn of(cmd: &PaintCmd) -> Option<Self> {
        match cmd {
            PaintCmd::BeginSubtree { .. } => Some(Self::Subtree {
                node: None,
                inlined: None,
            }),
            PaintCmd::PushMaskGroup { .. } => Some(Self::Mask(None)),
            _ => None,
        }
    }

    fn nodes(&self) -> impl Iterator<Item = &MarkedNode> {
        let (node, inlined) = match self {
            Self::Subtree { node, inlined } => (node.as_ref(), inlined.as_deref()),
            Self::Mask(_) => (None, None),
        };
        node.into_iter().chain(inlined)
    }
}

/// How many of `commands` have a mark.
pub(super) fn count_marked(commands: &[PaintCmd]) -> usize {
    let marked = commands.iter().filter(|cmd| NodeMark::of(cmd).is_some());
    marked.count()
}

impl ArenaItem for NodeMark {
    fn compact(&mut self) {}

    fn owned_heap_bytes(&self) -> Option<usize> {
        let mut nodes = self.nodes().map(MarkedNode::heap_bytes);
        let own = match self {
            Self::Subtree {
                inlined: Some(_), ..
            } => size_of::<MarkedNode>(),
            Self::Mask(Some((occurrence, node))) => occurrence.capacity() + node.capacity(),
            Self::Subtree { inlined: None, .. } | Self::Mask(None) => 0,
        };
        nodes.try_fold(own, usize::checked_add)
    }
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct NodeTable {
    pub(super) nodes: Vec<NodeProvenance>,
    pub(super) clip_scopes: Vec<ClipScope>,
    /// As long as `nodes`, or empty.
    pub(super) details: Vec<NodeDetails>,
}

/// Rows, clip scopes and details that a table will hold.
fn table_sizes(commands: &[PaintCmd], marks: &[NodeMark]) -> [usize; 3] {
    let clips = |cmd: &&PaintCmd| matches!(cmd, PaintCmd::PushClip { .. });
    let masks = |mark: &&NodeMark| matches!(mark, NodeMark::Mask(_));
    let nodes = marks.iter().flat_map(NodeMark::nodes);
    let (rows, details) = nodes.fold((0, 0), |(rows, details), node| {
        (rows + 1, details + usize::from(node.details.is_some()))
    });
    let scopes = commands.iter().filter(clips).count() + marks.iter().filter(masks).count();
    [rows, scopes, details]
}

fn table_slots([rows, scopes, details]: [usize; 3]) -> Option<usize> {
    slot_bytes::<NodeProvenance>(rows)?
        .checked_add(slot_bytes::<ClipScope>(scopes)?)?
        .checked_add(slot_bytes::<NodeDetails>(details)?)
}

impl NodeTable {
    fn bytes(&self) -> Option<usize> {
        let rows = self.nodes.iter();
        let ids = rows.map(|row| row.occurrence_id.capacity() + row.node_id.capacity());
        let owners = self.clip_scopes.iter().map(|scope| match &scope.owner {
            ClipOwner::Mask {
                occurrence_id,
                node_id,
            } => occurrence_id.capacity() + node_id.capacity(),
            ClipOwner::Node(_) | ClipOwner::Unknown => 0,
        });
        let details = self.details.iter().map(NodeDetails::heap_bytes);
        let slots = table_slots([
            self.nodes.capacity(),
            self.clip_scopes.capacity(),
            self.details.capacity(),
        ]);
        let mut heap = ids.chain(owners).chain(details);
        heap.try_fold(slots?, usize::checked_add)
    }

    fn push_node(&mut self, node: MarkedNode, place: (Range<u32>, bool), around: Around) -> bool {
        let NodeFacts {
            occurrence_id,
            node_id,
            kind,
            transform,
            size,
            scene_bounds,
        } = node.facts;
        let (commands, is_inlined) = place;
        self.nodes.push(NodeProvenance {
            occurrence_id,
            node_id,
            kind,
            parent: around.parent,
            commands,
            is_inlined,
            clip: around.clip,
            transform,
            size,
            scene_bounds,
        });
        self.details.extend(node.details.map(|details| *details));
        self.details.is_empty() || self.details.len() == self.nodes.len()
    }
}

/// Who draws the commands at some place.
#[derive(Debug, Clone, Copy)]
enum Drawer {
    Node(ProvenanceId),
    /// The layer whose picture is the mask of this scope.
    Mask(ClipScopeId),
    Unknown,
}

#[derive(Debug, Clone, Copy)]
struct Around {
    parent: Option<ProvenanceId>,
    clip: Option<ClipScopeId>,
    drawer: Drawer,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Opened {
    Subtree { end: u32 },
    Clip,
    Mask(ClipScopeId),
    Isolated,
    PassThrough,
}

fn last_index<T>(items: &[T]) -> Option<u32> {
    u32::try_from(items.len().checked_sub(1)?).ok()
}

/// Builds the table of `commands`; `None` if the marks do not fit them, or if they are not balanced.
pub(super) fn index_nodes(commands: &[PaintCmd], marks: Vec<NodeMark>) -> Option<NodeTable> {
    let [rows, scopes, details] = table_sizes(commands, &marks);
    let mut table = NodeTable {
        nodes: Vec::with_capacity(rows),
        clip_scopes: Vec::with_capacity(scopes),
        details: Vec::with_capacity(details),
    };
    let mut marks = marks.into_iter();
    let mut open: Vec<(Opened, Around)> = Vec::new();
    let mut around = Around {
        parent: None,
        clip: None,
        drawer: Drawer::Unknown,
    };
    for (at, cmd) in commands.iter().enumerate() {
        let at = u32::try_from(at).ok()?;
        let closed = match cmd {
            PaintCmd::BeginSubtree { end_index, .. } => {
                let NodeMark::Subtree { node, inlined } = marks.next()? else {
                    return None;
                };
                open.push((Opened::Subtree { end: *end_index }, around));
                let commands = at..end_index.checked_add(1)?;
                around.drawer = Drawer::Unknown;
                if let Some(node) = node {
                    if !table.push_node(node, (commands.clone(), false), around) {
                        return None;
                    }
                    let id = ProvenanceId(last_index(&table.nodes)?);
                    (around.parent, around.drawer) = (Some(id), Drawer::Node(id));
                }
                if let Some(child) = inlined
                    && !table.push_node(*child, (commands, true), around)
                {
                    return None;
                }
                continue;
            }
            PaintCmd::PushClip { inverted, .. } => {
                open.push((Opened::Clip, around));
                let owner = match around.drawer {
                    Drawer::Node(id) => ClipOwner::Node(id),
                    Drawer::Mask(id) => {
                        let mask = table.clip_scopes.get(usize::try_from(id.0).ok()?)?;
                        mask.owner.clone()
                    }
                    Drawer::Unknown => ClipOwner::Unknown,
                };
                table.clip_scopes.push(ClipScope {
                    command: at,
                    content: None,
                    kind: if *inverted {
                        ClipKind::InvertedClip
                    } else {
                        ClipKind::Clip
                    },
                    parent: around.clip,
                    owner,
                });
                around.clip = Some(ClipScopeId(last_index(&table.clip_scopes)?));
                continue;
            }
            PaintCmd::PushMaskGroup { kind, .. } => {
                let NodeMark::Mask(source) = marks.next()? else {
                    return None;
                };
                let owner = source.map_or(ClipOwner::Unknown, |(occurrence_id, node_id)| {
                    ClipOwner::Mask {
                        occurrence_id,
                        node_id,
                    }
                });
                table.clip_scopes.push(ClipScope {
                    command: at,
                    content: None,
                    kind: ClipKind::Mask(*kind),
                    parent: around.clip,
                    owner,
                });
                let id = ClipScopeId(last_index(&table.clip_scopes)?);
                open.push((Opened::Mask(id), around));
                around.drawer = Drawer::Mask(id);
                continue;
            }
            PaintCmd::BeginMaskContent => {
                let Some((Opened::Mask(id), outside)) = open.last() else {
                    return None;
                };
                let scope = table.clip_scopes.get_mut(usize::try_from(id.0).ok()?)?;
                if scope.content.replace(at).is_some() {
                    return None;
                }
                around = Around {
                    clip: Some(*id),
                    ..*outside
                };
                continue;
            }
            PaintCmd::PushIsolatedLayer { .. } => {
                open.push((Opened::Isolated, around));
                continue;
            }
            PaintCmd::PushPassThroughLayer { .. } => {
                open.push((Opened::PassThrough, around));
                continue;
            }
            PaintCmd::EndSubtree
            | PaintCmd::PopClip
            | PaintCmd::PopMaskGroup
            | PaintCmd::PopIsolatedLayer
            | PaintCmd::PopPassThroughLayer => open.pop()?,
            PaintCmd::FillPath { .. }
            | PaintCmd::StrokePath { .. }
            | PaintCmd::FillBoolean { .. }
            | PaintCmd::StrokeBoolean { .. }
            | PaintCmd::DrawSvgIcon { .. }
            | PaintCmd::DrawInlineImage { .. }
            | PaintCmd::BackgroundBlur { .. }
            | PaintCmd::Glass { .. }
            | PaintCmd::ApplyNoise { .. }
            | PaintCmd::DropShadow { .. }
            | PaintCmd::InnerShadow { .. } => continue,
        };
        let (opened, outside) = closed;
        let fits = match opened {
            Opened::Subtree { end } => matches!(cmd, PaintCmd::EndSubtree) && end == at,
            Opened::Clip => matches!(cmd, PaintCmd::PopClip),
            Opened::Mask(_) => matches!(cmd, PaintCmd::PopMaskGroup),
            Opened::Isolated => matches!(cmd, PaintCmd::PopIsolatedLayer),
            Opened::PassThrough => matches!(cmd, PaintCmd::PopPassThroughLayer),
        };
        if !fits {
            return None;
        }
        around = outside;
    }
    (open.is_empty() && marks.next().is_none()).then_some(table)
}

#[derive(Debug)]
enum MarksState {
    Off,
    Kept {
        marks: Vec<NodeMark>,
        held: MemoryReservation,
    },
    Lost(NodesLost),
}

/// The marks of a list that is being recorded. Losing them never disturbs the recording.
#[derive(Debug)]
pub(super) struct NodeMarks {
    state: MarksState,
    metadata: RequestMemoryBudget,
}

impl NodeMarks {
    /// Keeps marks, which are charged to `metadata`.
    pub(super) fn new(metadata: &RequestMemoryBudget) -> Self {
        let state = match metadata.try_reserve(0) {
            Ok(held) => MarksState::Kept {
                marks: Vec::new(),
                held,
            },
            Err(_) => MarksState::Lost(too_much(metadata)),
        };
        Self {
            state,
            metadata: metadata.clone(),
        }
    }

    /// Keeps none, and the list says neither nodes nor scopes.
    pub(super) fn off() -> Self {
        Self {
            state: MarksState::Off,
            metadata: RequestMemoryBudget::new(0),
        }
    }

    fn change(
        &mut self,
        act: impl FnOnce(
            &mut Vec<NodeMark>,
            &mut MemoryReservation,
            &RequestMemoryBudget,
        ) -> Result<(), NodesLost>,
    ) {
        if let MarksState::Kept { marks, held } = &mut self.state
            && let Err(lost) = act(marks, held, &self.metadata)
        {
            self.state = MarksState::Lost(lost);
        }
    }

    pub(super) fn push(&mut self, mark: NodeMark) {
        self.change(|marks, held, metadata| {
            push_charged(marks, mark, metadata, held).map_err(|_| too_much(metadata))
        });
    }

    /// `fill` answers whether the last mark is one that it can fill.
    fn note(&mut self, fill: impl FnOnce(&mut NodeMark) -> bool) {
        self.change(|marks, held, metadata| {
            let last = marks.last_mut().ok_or(NodesLost::DoesNotFit)?;
            let before = last.owned_heap_bytes();
            if !fill(last) {
                return Err(NodesLost::DoesNotFit);
            }
            recharge(held, before, last.owned_heap_bytes(), metadata)
        });
    }

    /// Names the node of the `BeginSubtree` that was recorded last.
    pub(super) fn note_node(&mut self, new: impl FnOnce() -> MarkedNode) {
        self.note(|mark| match mark {
            NodeMark::Subtree {
                node: node @ None, ..
            } => {
                *node = Some(new());
                true
            }
            NodeMark::Subtree { .. } | NodeMark::Mask(_) => false,
        });
    }

    /// Names the child that the node of the last `BeginSubtree` draws itself.
    pub(super) fn note_inlined_child(&mut self, new: impl FnOnce() -> MarkedNode) {
        self.note(|mark| match mark {
            NodeMark::Subtree {
                inlined: inlined @ None,
                ..
            } => {
                *inlined = Some(Box::new(new()));
                true
            }
            NodeMark::Subtree { .. } | NodeMark::Mask(_) => false,
        });
    }

    /// Names the masking layer of the `PushMaskGroup` that was recorded last.
    pub(super) fn note_mask(&mut self, new: impl FnOnce() -> (OccurrenceId, NodeId)) {
        self.note(|mark| match mark {
            NodeMark::Mask(source @ None) => {
                *source = Some(new());
                true
            }
            NodeMark::Mask(Some(_)) | NodeMark::Subtree { .. } => false,
        });
    }

    /// Drops the marks of `tail`, the last commands of the list.
    pub(super) fn drop_tail(&mut self, tail: &[PaintCmd]) {
        self.change(|marks, held, metadata| {
            for _ in 0..count_marked(tail) {
                let mark = marks.pop().ok_or(NodesLost::DoesNotFit)?;
                recharge(held, mark.owned_heap_bytes(), Some(0), metadata)?;
            }
            Ok(())
        });
    }

    /// Follows the last command to the front of `moved`, the last commands of the list.
    pub(super) fn follow_to_front(&mut self, moved: &[PaintCmd]) {
        if moved.first().and_then(NodeMark::of).is_none() {
            return;
        }
        self.change(|marks, _, _| {
            let first = marks.len().checked_sub(count_marked(moved));
            let tail = first.and_then(|first| marks.get_mut(first..));
            tail.ok_or(NodesLost::DoesNotFit)?.rotate_right(1);
            Ok(())
        });
    }

    pub(super) fn into_nodes(self, commands: &[PaintCmd]) -> ListNodes {
        let (marks, held) = match self.state {
            MarksState::Off => return ListNodes::default(),
            MarksState::Lost(lost) => return ListNodes::lost(lost),
            MarksState::Kept { marks, held } => (marks, held),
        };
        index_charged(commands, marks, held, &self.metadata).unwrap_or_else(ListNodes::lost)
    }
}

fn too_much(metadata: &RequestMemoryBudget) -> NodesLost {
    NodesLost::TooMuchMemory {
        limit: metadata.limit_bytes(),
    }
}

fn recharge(
    held: &mut MemoryReservation,
    before: Option<usize>,
    after: Option<usize>,
    metadata: &RequestMemoryBudget,
) -> Result<(), NodesLost> {
    let resize = |held: &mut MemoryReservation| -> Option<DesignResult<()>> {
        let rest = held.bytes().checked_sub(before?)?;
        Some(held.resize(rest.checked_add(after?)?))
    };
    match resize(held) {
        Some(Ok(())) => Ok(()),
        Some(Err(_)) | None => Err(too_much(metadata)),
    }
}

fn index_charged(
    commands: &[PaintCmd],
    marks: Vec<NodeMark>,
    mut held: MemoryReservation,
    metadata: &RequestMemoryBudget,
) -> Result<ListNodes, NodesLost> {
    let slots = table_slots(table_sizes(commands, &marks));
    recharge(&mut held, Some(0), slots, metadata)?;
    let table = index_nodes(commands, marks).ok_or(NodesLost::DoesNotFit)?;
    let before = Some(held.bytes());
    recharge(&mut held, before, table.bytes(), metadata)?;
    Ok(ListNodes {
        table,
        lost: None,
        _held: ReservationHandle::from_reservation(held),
    })
}

/// The node table of a finished list, with its memory.
#[derive(Debug, Default)]
pub(super) struct ListNodes {
    table: NodeTable,
    lost: Option<NodesLost>,
    _held: ReservationHandle,
}

impl ListNodes {
    fn lost(lost: NodesLost) -> Self {
        Self {
            lost: Some(lost),
            ..Self::default()
        }
    }
}

impl DisplayList {
    /// Empty if [`Self::nodes_lost`] says why, and in pattern cells and underlays.
    pub fn nodes(&self) -> &[NodeProvenance] {
        &self.nodes.table.nodes
    }

    pub fn clip_scopes(&self) -> &[ClipScope] {
        &self.nodes.table.clip_scopes
    }

    pub fn nodes_lost(&self) -> Option<&NodesLost> {
        self.nodes.lost.as_ref()
    }

    /// From the scene to the page; unchanged without `page_origin`.
    pub fn to_page(&self, scene: [f32; 4]) -> [f32; 4] {
        self.page_origin.map_or(scene, |[x, y]| {
            let [x0, y0, x1, y1] = scene;
            [x0 + x, y0 + y, x1 + x, y1 + y]
        })
    }

    /// As long as [`Self::nodes`], or empty.
    pub(crate) fn node_details(&self) -> &[NodeDetails] {
        &self.nodes.table.details
    }

    /// Whether it, its underlay or one of its pattern cells asked for an installed emoji font.
    pub(crate) fn uses_emoji_fonts(&self) -> bool {
        self.uses_emoji_fonts
    }

    pub(super) fn set_node_placement(
        &mut self,
        index: usize,
        transform: Transform2D,
        scene_bounds: [f32; 4],
    ) {
        if let Some(row) = self.nodes.table.nodes.get_mut(index) {
            row.transform = transform;
            row.scene_bounds = scene_bounds;
        }
    }

    pub(super) fn set_detail_opacity(&mut self, index: usize, opacity: f32) {
        if let Some(detail) = self.nodes.table.details.get_mut(index) {
            detail.opacity = opacity;
        }
    }

    pub(super) fn set_detail_solid_fill_color(
        &mut self,
        index: usize,
        fill_index: usize,
        color: ColorRgba,
    ) {
        if let Some(detail) = self.nodes.table.details.get_mut(index)
            && let Some(paint) = detail.fills.get_mut(fill_index)
            && let PaintKindDetails::Solid {
                color: dst,
                token: None,
            } = &mut paint.kind
        {
            *dst = color;
        }
    }
}

#[cfg(test)]
#[path = "provenance_emoji_tests.rs"]
mod emoji_tests;
#[cfg(test)]
#[path = "provenance_tests.rs"]
mod tests;
