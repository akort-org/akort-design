//! The node table fits the commands after everything that moves, drops or replaces commands.
use super::super::record_boolean::test_support::{command_tags, node, solid};
use super::super::record_scene::blurred_rect_outline;
use super::super::{
    DisplayListBuilder, PathData, PathFillRule, RecordInputs, ResolvedPaint,
    record_node_display_list, record_node_frame, record_page_display_list, record_page_frame,
};
use super::*;
use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, Effect, EffectKind, NodeKind, NodeRecord, PageMeta,
    ResolvedView, Stroke, StrokeAlign,
};
use crate::limits::DesignLimits;
use crate::raster::resolve_standalone_target;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

const MIB: usize = 1024 * 1024;

fn with_doc<T>(
    nodes: Vec<NodeRecord>,
    budget: &RequestMemoryBudget,
    record: impl FnOnce(&AkDesignDocument, RecordInputs<'_>) -> T,
) -> T {
    let on_page = nodes.first().map(|node| node.id.clone());
    let doc = AkDesignDocument {
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        pages: vec![PageMeta {
            id: NodeId::new("page"),
            name: "page".to_owned(),
            background: None,
            background_token: None,
            root_children: on_page.into_iter().collect(),
        }],
        ..AkDesignDocument::default()
    };
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let resolved = ResolvedView::default();
    let inputs = RecordInputs {
        doc: &doc,
        resolved: &resolved,
        shaper: &shaper,
        icons: &icons,
        prepared: None,
        cosmic_shaper: None,
        limits: DesignLimits::default(),
        budget: budget.clone(),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    record(&doc, inputs)
}

fn root_id(id: &str) -> (OccurrenceId, NodeId) {
    (OccurrenceId::new(id), NodeId::new(id))
}

/// The page with the first node on it.
fn record(nodes: Vec<NodeRecord>) -> DisplayList {
    let root = nodes[0].id.0.clone();
    let budget = RequestMemoryBudget::new(8 * MIB);
    let list = with_doc(nodes, &budget, |_, inputs| {
        let page = [0.0, 0.0, 200.0, 200.0];
        record_page_display_list(inputs, &[root_id(&root)], page, None)
    });
    let list = list.unwrap().0;
    assert_fits(&list);
    list
}

fn export(nodes: Vec<NodeRecord>, id: &str) -> DisplayList {
    let budget = RequestMemoryBudget::new(8 * MIB);
    with_doc(nodes, &budget, |doc, inputs| {
        let target = resolve_standalone_target(doc, inputs.resolved, &NodeId::new(id)).unwrap();
        let recorded = record_node_display_list(inputs, &target, None, Some(1.0));
        recorded.unwrap().0
    })
}

fn at(index: u32) -> usize {
    index as usize
}

/// Every `BeginSubtree` has the row of its rank, and rows and scopes nest.
#[track_caller]
fn assert_fits(list: &DisplayList) {
    assert_eq!(list.nodes_lost(), None);
    let begins = (0u32..).zip(&list.commands);
    let begins = begins.filter_map(|(begin, cmd)| match cmd {
        PaintCmd::BeginSubtree { end_index, .. } => Some(begin..end_index + 1),
        _ => None,
    });
    let own = list.nodes().iter().filter(|row| !row.is_inlined);
    let ranges: Vec<_> = own.map(|row| row.commands.clone()).collect();
    assert_eq!(ranges, begins.collect::<Vec<_>>());
    for row in list.nodes() {
        let last = &list.commands[at(row.commands.end) - 1];
        assert_eq!(*last, PaintCmd::EndSubtree);
        if let Some(parent) = row.parent {
            let around = &list.nodes()[at(parent.0)].commands;
            assert!(around.start <= row.commands.start && row.commands.end <= around.end);
        }
        if let Some(clip) = row.clip {
            assert!(list.clip_scopes()[at(clip.0)].command < row.commands.start);
        }
    }
    for scope in list.clip_scopes() {
        let opens = &list.commands[at(scope.command)];
        let is_mask = matches!(scope.kind, ClipKind::Mask(_));
        assert_eq!(matches!(opens, PaintCmd::PushMaskGroup { .. }), is_mask);
        assert_eq!(matches!(opens, PaintCmd::PushClip { .. }), !is_mask);
        assert_eq!(scope.content.is_some(), is_mask);
        if let Some(content) = scope.content {
            assert_eq!(list.commands[at(content)], PaintCmd::BeginMaskContent);
        }
    }
}

fn names(list: &DisplayList) -> Vec<&str> {
    let rows = list.nodes().iter();
    rows.map(|row| row.occurrence_id.as_str()).collect()
}

fn row<'l>(list: &'l DisplayList, name: &str) -> &'l NodeProvenance {
    let mut rows = list.nodes().iter();
    rows.find(|row| row.occurrence_id.as_str() == name).unwrap()
}

fn rect(id: &str, xywh: [f32; 4]) -> NodeRecord {
    let mut rect = node(id, NodeKind::Rectangle, xywh, &[]);
    rect.fills = vec![solid(0.5)];
    rect
}

fn frame(id: &str, xywh: [f32; 4], children: &[&str]) -> NodeRecord {
    let mut frame = node(id, NodeKind::Frame, xywh, children);
    frame.clips_content = false;
    frame
}

fn masking(mut layer: NodeRecord, kind: MaskKind) -> NodeRecord {
    (layer.is_mask, layer.mask_kind) = (true, Some(kind));
    layer
}

fn effect(kind: EffectKind) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind,
        color_token: None,
    }
}

const BOX: [f32; 4] = [10.0, 20.0, 40.0, 30.0];

fn builder() -> DisplayListBuilder {
    DisplayListBuilder::new([0.0; 4], None, RequestMemoryBudget::new(MIB)).unwrap()
}

fn marked(name: &str) -> MarkedNode {
    let (occurrence, node) = root_id(name);
    MarkedNode {
        facts: NodeFacts::new((occurrence, node), Transform2D::identity(), [1.0; 2]),
        details: None,
    }
}

fn begin(b: &mut DisplayListBuilder, name: &str) -> usize {
    let begin = b.begin_subtree(None).unwrap();
    b.marks.note_node(|| marked(name));
    begin
}

fn push_mask(b: &mut DisplayListBuilder, name: &str) {
    b.push_cmd(mask_group()).unwrap();
    b.marks.note_mask(|| root_id(name));
}

fn mask_group() -> PaintCmd {
    PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    }
}

fn layer() -> PaintCmd {
    PaintCmd::PushPassThroughLayer {
        opacity: 0.5,
        roi_scene_bounds: None,
    }
}

fn fill(b: &mut DisplayListBuilder, red: f32) -> PaintCmd {
    let path = b.push_path(PathData::rect([0.0, 0.0, 9.0, 9.0])).unwrap();
    PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [9.0; 2],
        paint: ResolvedPaint::Solid(ColorRgba::new(red, 0.0, 0.0, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

fn mark_count(b: &DisplayListBuilder) -> usize {
    match &b.marks.state {
        MarksState::Kept { marks, .. } => marks.len(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn rows_say_who_draws_what_and_where() {
    let mut root = frame("root", BOX, &["a", "b"]);
    root.fills = vec![solid(1.0)];
    root.clips_content = true;
    let list = record(vec![
        root,
        frame("a", [5.0, 5.0, 10.0, 10.0], &["leaf"]),
        rect("leaf", [1.0, 2.0, 3.0, 4.0]),
        rect("b", [20.0, 5.0, 10.0, 10.0]),
    ]);
    assert_eq!(names(&list), ["root", "a", "leaf", "b"]);
    let parents: Vec<_> = list.nodes().iter().map(|row| row.parent).collect();
    let id = |id| Some(ProvenanceId(id));
    assert_eq!(parents, [None, id(0), id(1), id(0)]);
    let leaf = row(&list, "leaf");
    assert_eq!(leaf.size, [3.0, 4.0]);
    assert_eq!([leaf.transform.m02, leaf.transform.m12], [16.0, 27.0]);
    assert_eq!(leaf.scene_bounds, [16.0, 27.0, 19.0, 31.0]);
    assert_eq!(row(&list, "root").clip, None);
    let [clip] = list.clip_scopes() else {
        panic!("{:?}", list.clip_scopes())
    };
    assert_eq!((clip.kind, clip.parent), (ClipKind::Clip, None));
    assert_eq!(clip.owner, ClipOwner::Node(ProvenanceId(0)));
    assert!(
        list.nodes()[1..]
            .iter()
            .all(|r| r.clip == Some(ClipScopeId(0)))
    );
    assert_eq!(list.node_details(), []);
}

#[test]
fn an_export_far_out_leads_back_to_the_page() {
    let far = [1000.25, 520.0, 40.0, 20.0];
    let list = export(vec![rect("root", far)], "root");
    assert_fits(&list);
    let bounds = list.nodes()[0].scene_bounds;
    assert_eq!(bounds, [0.25, 0.0, 40.25, 20.0]);
    assert_eq!(list.to_page(bounds), [1000.25, 520.0, 1040.25, 540.0]);
}

#[test]
fn two_occurrences_of_a_node_have_a_row_each() {
    let budget = RequestMemoryBudget::new(8 * MIB);
    let list = with_doc(vec![rect("main", BOX)], &budget, |_, inputs| {
        let roots = ["one", "two"].map(|id| (OccurrenceId::new(id), NodeId::new("main")));
        record_page_display_list(inputs, &roots, [0.0, 0.0, 200.0, 200.0], None)
    });
    let list = list.unwrap().0;
    assert_fits(&list);
    assert_eq!(names(&list), ["one", "two"]);
    assert!(list.nodes().iter().all(|r| r.node_id.as_str() == "main"));
}

/// The scope of the mask `m` over the sibling `b`, in a list that must name both.
#[track_caller]
fn mask_scope(mask: NodeRecord, more: Vec<NodeRecord>, draws_itself: bool) -> ClipScope {
    let mut nodes = vec![frame("root", BOX, &["m", "b"]), mask];
    nodes.extend(more);
    nodes.push(rect("b", [0.0, 0.0, 9.0, 9.0]));
    let list = record(nodes);
    let scope = list.clip_scopes()[0].clone();
    let (occurrence_id, node_id) = root_id("m");
    let owner = ClipOwner::Mask {
        occurrence_id,
        node_id,
    };
    assert_eq!(scope.owner, owner);
    assert_eq!(names(&list).contains(&"m"), draws_itself);
    if draws_itself {
        let mask = row(&list, "m");
        assert_eq!(mask.clip, None, "a mask does not cut itself");
        assert!(mask.commands.start > scope.command);
        assert!(mask.commands.end <= scope.content.unwrap());
    }
    let cut = row(&list, "b");
    assert_eq!(cut.clip, Some(ClipScopeId(0)));
    assert!(cut.commands.start > scope.content.unwrap());
    scope
}

#[test]
fn each_kind_of_mask_names_the_masking_layer() {
    let small = [0.0, 0.0, 5.0, 5.0];
    let vector = |layer| masking(layer, MaskKind::Vector);

    let group = vector(node("m", NodeKind::Group, small, &["x"]));
    let scope = mask_scope(group, vec![rect("x", small)], false);
    assert_eq!(scope.kind, ClipKind::Mask(MaskKind::Alpha));

    let mut stroked = rect("m", small);
    stroked.strokes = vec![Stroke {
        paint: solid(1.0),
        weight: 2.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    }];
    let scope = mask_scope(vector(stroked), Vec::new(), false);
    assert_eq!(scope.kind, ClipKind::Mask(MaskKind::Alpha));

    let scope = mask_scope(vector(rect("m", small)), Vec::new(), false);
    assert_eq!(scope.kind, ClipKind::Mask(MaskKind::Vector));
    assert_eq!(scope.content, Some(scope.command + 1));

    for kind in [MaskKind::Alpha, MaskKind::Luminance] {
        let scope = mask_scope(masking(rect("m", small), kind), Vec::new(), true);
        assert_eq!(scope.kind, ClipKind::Mask(kind));
    }
}

#[test]
fn clips_belong_to_the_layer_that_draws_them() {
    let clip = |b: &mut DisplayListBuilder, inverted| {
        let path = b.push_path(PathData::empty()).unwrap();
        b.push_cmd(PaintCmd::PushClip {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            inverted,
        })
        .unwrap();
        b.push_cmd(PaintCmd::PopClip).unwrap();
    };
    let mut b = builder();
    clip(&mut b, false);
    let root = begin(&mut b, "root");
    push_mask(&mut b, "m");
    clip(&mut b, false);
    b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
    clip(&mut b, true);
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();
    clip(&mut b, false);
    b.end_subtree(root).unwrap();
    let list = b.finish();
    assert_fits(&list);
    let (occurrence_id, node_id) = root_id("m");
    let mask = ClipOwner::Mask {
        occurrence_id,
        node_id,
    };
    let root = ClipOwner::Node(ProvenanceId(0));
    let found: Vec<_> = (list.clip_scopes().iter())
        .map(|scope| (scope.kind, scope.parent, scope.owner.clone()))
        .collect();
    let expected = [
        (ClipKind::Clip, None, ClipOwner::Unknown),
        (ClipKind::Mask(MaskKind::Alpha), None, mask.clone()),
        (ClipKind::Clip, None, mask),
        (ClipKind::InvertedClip, Some(ClipScopeId(1)), root.clone()),
        (ClipKind::Clip, None, root),
    ];
    assert_eq!(found, expected);
}

#[test]
fn a_child_in_closed_form_has_a_row_with_its_sharp_outline() {
    let mut root = frame("root", BOX, &["dot"]);
    root.effects = vec![effect(EffectKind::LayerBlur { radius: 8.0 })];
    let list = record(vec![root, rect("dot", [5.0, 6.0, 10.0, 8.0])]);
    assert_eq!(names(&list), ["root", "dot"]);
    let [parent, dot] = list.nodes() else {
        panic!("two rows")
    };
    assert_eq!((parent.is_inlined, dot.is_inlined), (false, true));
    assert_eq!(dot.parent, Some(ProvenanceId(0)));
    assert_eq!(dot.commands, parent.commands);
    assert_eq!(dot.scene_bounds, [15.0, 26.0, 25.0, 34.0]);
    let mut commands = 0..list.commands.len();
    let outline = commands.find_map(|at| blurred_rect_outline(&list.commands, at));
    let (path, _, transform) = outline.expect("a closed form");
    assert_eq!(list.path(path).unwrap().bounds, [0.0, 0.0, 10.0, 8.0]);
    assert_eq!(transform, dot.transform);

    let mut blurred = rect("root", BOX);
    blurred.effects = vec![effect(EffectKind::LayerBlur { radius: 8.0 })];
    let list = record(vec![blurred]);
    let mut commands = 0..list.commands.len();
    assert!(commands.any(|at| blurred_rect_outline(&list.commands, at).is_some()));
    assert_eq!(names(&list), ["root"]);
}

#[test]
fn a_layer_put_around_recorded_content_moves_the_ranges() {
    let mut root = frame("root", BOX, &["a"]);
    root.opacity = 0.5;
    let mut inner = frame("a", [0.0, 0.0, 20.0, 20.0], &["m", "b", "c"]);
    inner.opacity = 0.5;
    let small = [0.0, 0.0, 9.0, 9.0];
    let list = record(vec![
        root,
        inner,
        masking(rect("m", small), MaskKind::Alpha),
        rect("b", small),
        rect("c", small),
    ]);
    assert_eq!(names(&list), ["root", "a", "m", "b", "c"]);
}

#[test]
fn marks_follow_enclosed_commands() {
    for open in [layer(), mask_group()] {
        let is_mask = NodeMark::of(&open).is_some();
        let mut b = builder();
        let root = begin(&mut b, "root");
        let start = b.commands.len();
        push_mask(&mut b, "m");
        let inner = begin(&mut b, "inner");
        b.end_subtree(inner).unwrap();
        b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
        b.push_cmd(PaintCmd::PopMaskGroup).unwrap();
        let close = if is_mask {
            PaintCmd::PopMaskGroup
        } else {
            PaintCmd::PopPassThroughLayer
        };
        b.enclose_commands(start, open, close).unwrap();
        b.end_subtree(root).unwrap();
        assert_eq!(mark_count(&b), count_marked(&b.commands));
        let list = b.finish();
        assert_eq!(list.nodes_lost(), None);
        assert_eq!(names(&list), ["root", "inner"]);
        assert_eq!(list.nodes()[1].commands, 3..5);
        let scopes = list.clip_scopes();
        assert_eq!(scopes.len(), 1 + usize::from(is_mask));
        let own = &scopes[scopes.len() - 1];
        assert_eq!((own.command, own.content), (2, Some(5)));
        assert!(matches!(&own.owner, ClipOwner::Mask { node_id, .. } if node_id.as_str() == "m"));
        if is_mask {
            assert_eq!(scopes[0].owner, ClipOwner::Unknown);
        }
    }
}

#[test]
fn truncated_commands_take_their_marks_along() {
    let head = |b: &mut DisplayListBuilder| {
        let root = begin(b, "root");
        let first = begin(b, "first");
        b.end_subtree(first).unwrap();
        root
    };
    let mut b = builder();
    let root = head(&mut b);
    let len = b.commands.len();
    let held = held_bytes(&b);
    push_mask(&mut b, "gone");
    let gone = begin(&mut b, "gone");
    b.marks.note_inlined_child(|| marked("gone-too"));
    b.end_subtree(gone).unwrap();
    b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();
    assert!(held_bytes(&b) > held);
    b.truncate_commands(len);
    assert_eq!(held_bytes(&b), held);
    assert_eq!(mark_count(&b), 2);
    let next = begin(&mut b, "next");
    b.end_subtree(next).unwrap();
    b.end_subtree(root).unwrap();
    let list = b.finish();
    assert_fits(&list);
    assert_eq!(names(&list), ["root", "first", "next"]);
    assert_eq!(list.clip_scopes(), []);
}

fn held_bytes(b: &DisplayListBuilder) -> usize {
    match &b.marks.state {
        MarksState::Kept { held, .. } => held.bytes(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn reordered_glyphs_leave_the_marks_alone() {
    let mut b = builder();
    let root = begin(&mut b, "root");
    let text = begin(&mut b, "text");
    for _ in 0..3 {
        for red in [0.0, 1.0] {
            let cmd = fill(&mut b, red);
            b.push_cmd(cmd).unwrap();
        }
        b.mark_filled_glyph(2).unwrap();
    }
    b.close_fill_stack().unwrap();
    b.end_subtree(text).unwrap();
    let next = begin(&mut b, "next");
    b.end_subtree(next).unwrap();
    b.end_subtree(root).unwrap();
    let list = b.finish();
    assert_fits(&list);
    let runs: Vec<_> = list.glyph_runs().iter().map(|run| run.commands()).collect();
    assert_eq!(runs, [2..5, 5..8], "the fills were reordered");
    assert_eq!(names(&list), ["root", "text", "next"]);
    assert_eq!(row(&list, "text").commands, 1..9);
}

#[test]
fn a_command_that_did_not_fit_leaves_no_mark() {
    let mut failed = [false; 2];
    for limit in (0..12_000).step_by(size_of::<PaintCmd>() / 4) {
        let budget = RequestMemoryBudget::new(limit);
        let mut b = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
        for turn in 0..40 {
            let is_mask = turn % 2 == 1;
            let cmd = if is_mask {
                mask_group()
            } else {
                PaintCmd::BeginSubtree {
                    cull_bounds: None,
                    end_index: 0,
                }
            };
            let len = b.commands.len();
            if b.push_cmd(cmd).is_err() {
                failed[usize::from(is_mask)] = true;
                assert_eq!(b.commands.len(), len);
            }
            assert_eq!(mark_count(&b), count_marked(&b.commands));
        }
    }
    assert_eq!(failed, [true; 2]);
}

#[test]
fn a_backdrop_that_drops_empty_groups_stays_indexed() {
    let mut b = builder();
    let root = begin(&mut b, "root");
    for red in [0.0, 1.0] {
        b.push_cmd(layer()).unwrap();
        push_mask(&mut b, "m");
        let mask = fill(&mut b, red);
        b.push_cmd(mask).unwrap();
        b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
        let content = fill(&mut b, red);
        b.push_cmd(content).unwrap();
        b.push_cmd(PaintCmd::PopMaskGroup).unwrap();
        b.push_cmd(PaintCmd::PopPassThroughLayer).unwrap();
    }
    b.end_subtree(root).unwrap();
    let list = b.finish();
    assert_fits(&list);
    let is_red = |cmd: &PaintCmd| {
        let PaintCmd::FillPath { paint, .. } = cmd else {
            return false;
        };
        matches!(paint, ResolvedPaint::Solid(color) if color.r > 0.5)
    };
    let budget = RequestMemoryBudget::new(MIB);
    let backdrop = |touches: &dyn Fn(&PaintCmd) -> bool| {
        let all = list.commands.len();
        let area = [0.0, 0.0, 9.0, 9.0];
        let below = list.glass_backdrop(all, area, None, &budget, |_, cmd| touches(cmd));
        below.unwrap()
    };
    for (below, groups) in [
        (backdrop(&|_| true), 2),
        (backdrop(&is_red), 1),
        (backdrop(&|_| false), 0),
    ] {
        assert_eq!(below.nodes_lost(), None);
        let scopes = below.clip_scopes();
        assert_eq!(scopes.len(), groups, "{:?}", command_tags(&below));
        for scope in scopes {
            assert_eq!(scope.owner, ClipOwner::Unknown);
            let opens = &below.commands[at(scope.command)];
            assert!(matches!(opens, PaintCmd::PushMaskGroup { .. }));
        }
    }
}

fn many_nodes() -> Vec<NodeRecord> {
    let ids: Vec<_> = (0..40).map(|i| format!("child-{i}")).collect();
    let children: Vec<_> = ids.iter().map(String::as_str).collect();
    let mut nodes = vec![frame("root", BOX, &children)];
    nodes.extend(children.iter().map(|id| rect(id, [0.0, 0.0, 9.0, 9.0])));
    nodes
}

#[test]
fn metadata_has_its_own_budget_and_losing_it_changes_nothing() {
    let run = |limit: usize| {
        let (budget, metadata) = (
            RequestMemoryBudget::new(8 * MIB),
            RequestMemoryBudget::new(limit),
        );
        let list = with_doc(many_nodes(), &budget, |_, inputs| {
            let notes = NodeNotes::Details { sources: None };
            let page = [0.0, 0.0, 200.0, 200.0];
            record_page_frame(inputs, &[root_id("root")], page, None, notes, &metadata)
        });
        (list.unwrap().0, budget, metadata)
    };
    let (full, budget, metadata) = run(MAX_FRAME_METADATA_BYTES);
    assert_fits(&full);
    assert_eq!(full.nodes().len(), 41);
    let needed = metadata.peak_bytes();
    let table = Some(metadata.current_bytes());
    assert_eq!(table, full.nodes.table.bytes());
    for limit in [0, 1024, needed / 2, needed - 1] {
        let (list, small, metadata) = run(limit);
        assert_eq!(list.nodes_lost(), Some(&NodesLost::TooMuchMemory { limit }));
        assert_eq!((list.nodes(), list.clip_scopes()), (&[][..], &[][..]));
        assert_eq!(list.node_details(), []);
        assert_eq!(metadata.current_bytes(), 0);
        assert_eq!(list.commands, full.commands);
        assert_eq!(list.paths, full.paths);
        assert_eq!(list.diagnostics, full.diagnostics);
        assert_eq!(list.reserved_bytes(), full.reserved_bytes());
        assert_eq!(small.peak_bytes(), budget.peak_bytes());
        assert_eq!(small.current_bytes(), budget.current_bytes());
    }
    assert_eq!(run(needed).0.nodes_lost(), None);
    drop(full);
    assert_eq!(metadata.current_bytes(), 0);
}

#[test]
fn details_are_only_taken_when_asked_for() {
    let mut nodes = many_nodes();
    nodes[1].name = "First".to_owned();
    let budget = RequestMemoryBudget::new(8 * MIB);
    let metadata = RequestMemoryBudget::new(MIB);
    let list = with_doc(nodes, &budget, |doc, inputs| {
        let root = NodeId::new("root");
        let target = resolve_standalone_target(doc, inputs.resolved, &root).unwrap();
        let notes = NodeNotes::Details { sources: None };
        record_node_frame(inputs, &target, None, Some(1.0), notes, &metadata)
    });
    let list = list.unwrap().0;
    assert_fits(&list);
    assert_eq!(list.node_details().len(), list.nodes().len());
    let first = &list.node_details()[1];
    assert_eq!(
        (first.name.as_str(), first.kind),
        ("First", NodeKind::Rectangle)
    );
}

#[test]
fn an_underlay_has_no_table() {
    let mut glass = rect("glass", [5.0, 5.0, 20.0, 10.0]);
    glass.effects = vec![effect(EffectKind::BackgroundBlur { radius: 6.0 })];
    let mut root = frame("root", BOX, &["below", "glass"]);
    root.fills = vec![solid(1.0)];
    let list = export(
        vec![root, rect("below", [0.0, 0.0, 30.0, 20.0]), glass],
        "glass",
    );
    assert_fits(&list);
    assert_eq!(names(&list), ["glass"]);
    let below = list.underlay.as_deref().expect("a page behind the glass");
    assert!(!below.commands.is_empty());
    assert_eq!((below.nodes(), below.nodes_lost()), (&[][..], None));
}

#[test]
fn marks_that_do_not_fit_give_no_table() {
    let begin = |end_index| PaintCmd::BeginSubtree {
        cull_bounds: None,
        end_index,
    };
    let subtree = || NodeMark::of(&begin(0)).unwrap();
    let mask = || NodeMark::Mask(None);
    let end = PaintCmd::EndSubtree;
    let fits = [begin(1), end.clone()];
    assert!(index_nodes(&fits, vec![subtree()]).is_some());
    for (commands, marks) in [
        (fits.to_vec(), Vec::new()),
        (fits.to_vec(), vec![subtree(), subtree()]),
        (fits.to_vec(), vec![mask()]),
        (vec![begin(0), end.clone()], vec![subtree()]),
        (vec![begin(1)], vec![subtree()]),
        (vec![end], Vec::new()),
        (vec![layer(), PaintCmd::PopClip], Vec::new()),
        (vec![PaintCmd::BeginMaskContent], Vec::new()),
        (vec![mask_group(), PaintCmd::PopMaskGroup], vec![subtree()]),
    ] {
        assert_eq!(index_nodes(&commands, marks), None, "{commands:?}");
    }
    let mut b = builder();
    b.push_cmd(layer()).unwrap();
    assert_eq!(b.finish().nodes_lost(), Some(&NodesLost::DoesNotFit));
}

#[test]
fn details_must_be_there_for_all_nodes_or_none() {
    let commands = [(3, 0), (2, 0)].map(|(end_index, _)| PaintCmd::BeginSubtree {
        cull_bounds: None,
        end_index,
    });
    let commands = [&commands[..], &[PaintCmd::EndSubtree, PaintCmd::EndSubtree]].concat();
    let mark = |has_details: bool| NodeMark::Subtree {
        node: Some(MarkedNode {
            details: has_details.then(Box::default),
            ..marked("n")
        }),
        inlined: None,
    };
    for (details, fits) in [
        ([true, true], true),
        ([false, false], true),
        ([true, false], false),
        ([false, true], false),
    ] {
        let table = index_nodes(&commands, details.map(mark).into());
        assert_eq!(table.is_some(), fits, "{details:?}");
    }
}
