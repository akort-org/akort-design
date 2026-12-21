use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlendMode, ColorRgba, GradientStop, ImageFilters, NodeKind, NodeRecord, OccurrenceId,
    ResolvedView, Stroke, StrokeCap, StrokeJoin, Transform2D,
};
use crate::limits::MemoryReservation;
use crate::raster::{RequestMemoryBudget, is_identity_transform2d};

use super::BooleanRenderSource;

pub(super) struct BudgetedStringBuf<'a> {
    budget: &'a RequestMemoryBudget,
    buf: String,
    res: MemoryReservation,
}

impl<'a> BudgetedStringBuf<'a> {
    pub(super) fn new(budget: &'a RequestMemoryBudget) -> DesignResult<Self> {
        let res = budget.try_reserve(0)?;
        Ok(Self {
            budget,
            buf: String::new(),
            res,
        })
    }

    pub(super) fn with_exact_capacity(
        budget: &'a RequestMemoryBudget,
        cap: usize,
    ) -> DesignResult<Self> {
        let mut res = budget.try_reserve(cap)?;
        let mut buf = String::new();
        buf.reserve_exact(cap);
        if buf.capacity() != res.bytes() {
            res.resize(buf.capacity())?;
        }
        Ok(Self { budget, buf, res })
    }

    fn reserve_for_append(&mut self, additional: usize) -> DesignResult<()> {
        if additional == 0 {
            return Ok(());
        }
        let needed = self
            .buf
            .len()
            .checked_add(additional)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            })?;
        let old_cap = self.buf.capacity();
        if needed > old_cap {
            let _copy_overlap = if old_cap > 0 {
                Some(self.budget.try_reserve(old_cap)?)
            } else {
                None
            };
            let grown = needed.max(old_cap.saturating_mul(2)).max(256);
            let target_cap = if self.res.resize(grown).is_ok() {
                grown
            } else {
                self.res.resize(needed)?;
                needed
            };
            self.buf.reserve_exact(target_cap - self.buf.len());
            if self.buf.capacity() != self.res.bytes() {
                self.res.resize(self.buf.capacity())?;
            }
        }
        Ok(())
    }

    pub(super) fn push_str(&mut self, s: &str) -> DesignResult<()> {
        self.reserve_for_append(s.len())?;
        self.buf.push_str(s);
        Ok(())
    }

    pub(super) fn push(&mut self, ch: char) -> DesignResult<()> {
        self.reserve_for_append(ch.len_utf8())?;
        self.buf.push(ch);
        Ok(())
    }

    pub(super) fn as_str(&self) -> &str {
        self.buf.as_str()
    }

    pub(super) fn len(&self) -> usize {
        self.buf.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub(super) fn into_parts(self) -> (String, MemoryReservation) {
        (self.buf, self.res)
    }
}

pub(super) fn assemble_svg_document(
    width: f32,
    height: f32,
    defs: BudgetedStringBuf<'_>,
    body: BudgetedStringBuf<'_>,
    budget: &RequestMemoryBudget,
) -> DesignResult<(String, MemoryReservation)> {
    let mut header = String::new();
    let mut root_attrs = BTreeMap::new();
    root_attrs.insert("height", fmt_f32(height));
    root_attrs.insert(
        "viewBox",
        format!("0 0 {} {}", fmt_f32(width), fmt_f32(height)),
    );
    root_attrs.insert("width", fmt_f32(width));
    root_attrs.insert("xmlns", "http://www.w3.org/2000/svg".to_owned());
    write_tag_to_string(&mut header, "svg", &root_attrs, false);
    header.push('\n');

    let defs_overhead = if defs.is_empty() {
        0
    } else {
        "  <defs>\n".len() + "  </defs>\n".len()
    };
    let footer = "</svg>\n";
    let total_len = header
        .len()
        .checked_add(defs_overhead)
        .and_then(|v| v.checked_add(defs.len()))
        .and_then(|v| v.checked_add(body.len()))
        .and_then(|v| v.checked_add(footer.len()))
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;

    let mut out = BudgetedStringBuf::with_exact_capacity(budget, total_len)?;
    out.push_str(&header)?;
    if !defs.is_empty() {
        out.push_str("  <defs>\n")?;
        out.push_str(defs.as_str())?;
        out.push_str("  </defs>\n")?;
    }
    drop(defs);
    out.push_str(body.as_str())?;
    drop(body);
    out.push_str(footer)?;
    Ok(out.into_parts())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_masked_rect(
    out: &mut BudgetedStringBuf<'_>,
    depth: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: &str,
    mask_id: &str,
) -> DesignResult<()> {
    let mut r_attrs = BTreeMap::new();
    r_attrs.insert("fill", color.to_owned());
    r_attrs.insert("height", fmt_f32(h));
    r_attrs.insert("mask", format!("url(#{mask_id})"));
    r_attrs.insert("width", fmt_f32(w));
    r_attrs.insert("x", fmt_f32(x));
    r_attrs.insert("y", fmt_f32(y));
    write_indent(out, depth)?;
    write_tag(out, "rect", &r_attrs, true)?;
    out.push('\n')?;
    Ok(())
}

pub(super) fn emit_boolean_silhouette(
    out: &mut BudgetedStringBuf<'_>,
    depth: usize,
    source: &BooleanRenderSource,
    is_evenodd: bool,
) -> DesignResult<()> {
    match source {
        BooleanRenderSource::Mask {
            final_mask,
            bounds: (bx, by, bw, bh),
        } => {
            emit_masked_rect(out, depth, *bx, *by, *bw, *bh, "#ffffff", final_mask)?;
        }
        BooleanRenderSource::Vector { path_d, .. } => {
            let mut p_attrs = BTreeMap::new();
            p_attrs.insert("d", path_d.clone());
            p_attrs.insert("fill", "#ffffff".to_owned());
            if is_evenodd {
                p_attrs.insert("fill-rule", "evenodd".to_owned());
            }
            write_indent(out, depth)?;
            write_tag(out, "path", &p_attrs, true)?;
            out.push('\n')?;
        }
    }
    Ok(())
}

pub(super) fn apply_stroke_attrs(attrs: &mut BTreeMap<&str, String>, stroke: &Stroke, width: f32) {
    attrs.insert("stroke-width", fmt_f32(width));
    match stroke.cap {
        StrokeCap::Round => {
            attrs.insert("stroke-linecap", "round".to_owned());
        }
        StrokeCap::Square => {
            attrs.insert("stroke-linecap", "square".to_owned());
        }
        StrokeCap::None | StrokeCap::LineArrow | StrokeCap::TriangleArrow => {}
    }
    match stroke.join {
        StrokeJoin::Bevel => {
            attrs.insert("stroke-linejoin", "bevel".to_owned());
        }
        StrokeJoin::Round => {
            attrs.insert("stroke-linejoin", "round".to_owned());
        }
        StrokeJoin::Miter => {
            if (stroke.miter_limit - 4.0).abs() > 1e-4 {
                attrs.insert("stroke-miterlimit", fmt_f32(stroke.miter_limit));
            }
        }
    }
    if !stroke.dash_pattern.is_empty() {
        let list: Vec<String> = stroke.dash_pattern.iter().map(|v| fmt_f32(*v)).collect();
        attrs.insert("stroke-dasharray", list.join(" "));
    }
}

pub(super) fn invert_transform2d(t: Transform2D) -> Option<Transform2D> {
    let det = t.m00 * t.m11 - t.m01 * t.m10;
    if !det.is_finite() || det.abs() <= 1e-6 {
        return None;
    }
    let inv_det = 1.0 / det;
    let m00 = t.m11 * inv_det;
    let m01 = -t.m01 * inv_det;
    let m10 = -t.m10 * inv_det;
    let m11 = t.m00 * inv_det;
    let m02 = -(m00 * t.m02 + m01 * t.m12);
    let m12 = -(m10 * t.m02 + m11 * t.m12);
    if !m00.is_finite()
        || !m01.is_finite()
        || !m02.is_finite()
        || !m10.is_finite()
        || !m11.is_finite()
        || !m12.is_finite()
    {
        return None;
    }
    let mut out = Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    };
    out.normalize();
    Some(out)
}

pub(super) fn has_layout_box(
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    node: &NodeRecord,
) -> bool {
    if resolved.layout.contains_key(occ_id) {
        return true;
    }
    let direct = OccurrenceId::new(node.id.as_str());
    if resolved.layout.contains_key(&direct) {
        return true;
    }
    node.source_id.as_ref().is_some_and(|src| {
        resolved
            .layout
            .contains_key(&OccurrenceId::new(src.as_str()))
    })
}

pub(super) fn image_filters_are_identity(filters: ImageFilters) -> bool {
    filters.exposure == 0.0
        && filters.contrast == 0.0
        && filters.saturation == 0.0
        && filters.temperature == 0.0
        && filters.tint == 0.0
        && filters.highlights == 0.0
        && filters.shadows == 0.0
}

pub(super) fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub(super) fn is_plain_unrounded_rect(node: &NodeRecord) -> bool {
    matches!(
        node.kind,
        NodeKind::Rectangle
            | NodeKind::RoundedRectangle
            | NodeKind::Frame
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
            | NodeKind::Section
            | NodeKind::Image
    ) && node.corner_smoothing <= 0.0
        && node.corner_radii.top_left <= 1e-4
        && node.corner_radii.top_right <= 1e-4
        && node.corner_radii.bottom_right <= 1e-4
        && node.corner_radii.bottom_left <= 1e-4
}

pub(super) fn grad_point_to_node(t: Transform2D, gx: f32, gy: f32, w: f32, h: f32) -> (f32, f32) {
    let det = t.m00 * t.m11 - t.m01 * t.m10;
    if det.abs() <= 1e-6 {
        return (gx * w, gy * h);
    }
    let inv_det = 1.0 / det;
    let dx = gx - t.m02;
    let dy = gy - t.m12;
    let u = (t.m11 * dx - t.m01 * dy) * inv_det;
    let v = (-t.m10 * dx + t.m00 * dy) * inv_det;
    (u * w, v * h)
}

pub(super) fn grad_to_node_matrix(
    t: Transform2D,
    w: f32,
    h: f32,
) -> (f32, f32, f32, f32, f32, f32) {
    let det = t.m00 * t.m11 - t.m01 * t.m10;
    if det.abs() <= 1e-6 {
        return (w, 0.0, 0.0, h, 0.0, 0.0);
    }
    let inv_det = 1.0 / det;
    let a = w * t.m11 * inv_det;
    let b = -h * t.m10 * inv_det;
    let c = -w * t.m01 * inv_det;
    let d = h * t.m00 * inv_det;
    let e = w * (-t.m11 * t.m02 + t.m01 * t.m12) * inv_det;
    let f = h * (t.m10 * t.m02 - t.m00 * t.m12) * inv_det;
    (a, b, c, d, e, f)
}

pub(super) fn grad_extent_radius_for_rect(
    t: Transform2D,
    rect: (f32, f32, f32, f32),
    paint_w: f32,
    paint_h: f32,
) -> f32 {
    let (rx, ry, rw, rh) = rect;
    let inv_w = 1.0 / paint_w.max(1e-4);
    let inv_h = 1.0 / paint_h.max(1e-4);
    let u0 = (rx * inv_w).min(0.0);
    let v0 = (ry * inv_h).min(0.0);
    let u1 = ((rx + rw) * inv_w).max(1.0);
    let v1 = ((ry + rh) * inv_h).max(1.0);
    let corners = [(u0, v0), (u1, v0), (u1, v1), (u0, v1)];
    let mut max_d = 1.0_f32;
    for (u, v) in corners {
        let gx = t.m00 * u + t.m01 * v + t.m02;
        let gy = t.m10 * u + t.m11 * v + t.m12;
        if gx.is_finite() && gy.is_finite() {
            let d = (gx - 0.5).hypot(gy - 0.5);
            if d.is_finite() {
                max_d = max_d.max(d);
            }
        }
    }
    (max_d * 2.0).clamp(2.0, 1024.0)
}

pub(super) fn emit_gradient_stops(
    out: &mut BudgetedStringBuf<'_>,
    stops: &[GradientStop],
    opacity: f32,
) -> DesignResult<()> {
    let mut sorted: Vec<&GradientStop> = stops.iter().collect();
    sorted.sort_by(|a, b| a.position.total_cmp(&b.position));
    for stop in sorted {
        let mut s_attrs = BTreeMap::new();
        s_attrs.insert("offset", fmt_f32(stop.position.clamp(0.0, 1.0)));
        s_attrs.insert("stop-color", color_hex_rgb(stop.color));
        let eff_a = (stop.color.a * opacity).clamp(0.0, 1.0);
        if (eff_a - 1.0).abs() > 1e-4 {
            s_attrs.insert("stop-opacity", fmt_f32(eff_a));
        }
        out.push_str("      ")?;
        write_tag(out, "stop", &s_attrs, true)?;
        out.push('\n')?;
    }
    Ok(())
}

pub(super) fn format_svg_transform2d(t: Transform2D) -> Option<String> {
    if is_identity_transform2d(t) {
        return None;
    }
    let is_pure_translate = (t.m00 - 1.0).abs() <= 1e-4
        && t.m01.abs() <= 1e-4
        && t.m10.abs() <= 1e-4
        && (t.m11 - 1.0).abs() <= 1e-4;
    if is_pure_translate {
        Some(format!("translate({} {})", fmt_f32(t.m02), fmt_f32(t.m12)))
    } else {
        Some(format!(
            "matrix({} {} {} {} {} {})",
            fmt_f32(t.m00),
            fmt_f32(t.m10),
            fmt_f32(t.m01),
            fmt_f32(t.m11),
            fmt_f32(t.m02),
            fmt_f32(t.m12),
        ))
    }
}

pub(super) fn build_svg_node_transform(
    local_x: f32,
    local_y: f32,
    w: f32,
    h: f32,
    node: &NodeRecord,
) -> Option<String> {
    let mut parts = Vec::new();
    let raw = node.transform;
    let has_linear = (raw.m00 - 1.0).abs() > 1e-4
        || raw.m01.abs() > 1e-4
        || raw.m10.abs() > 1e-4
        || (raw.m11 - 1.0).abs() > 1e-4;
    if has_linear {
        parts.push(format!(
            "matrix({} {} {} {} {} {})",
            fmt_f32(raw.m00),
            fmt_f32(raw.m10),
            fmt_f32(raw.m01),
            fmt_f32(raw.m11),
            fmt_f32(local_x),
            fmt_f32(local_y),
        ));
    } else if local_x.abs() > 1e-4 || local_y.abs() > 1e-4 {
        parts.push(format!(
            "translate({} {})",
            fmt_f32(local_x),
            fmt_f32(local_y)
        ));
    }
    if node.rotation.abs() > 1e-4 {
        parts.push(format!(
            "rotate({} {} {})",
            fmt_f32(node.rotation),
            fmt_f32(w * 0.5),
            fmt_f32(h * 0.5)
        ));
    }
    if node.flip_x || node.flip_y {
        let sx = if node.flip_x { -1.0 } else { 1.0 };
        let sy = if node.flip_y { -1.0 } else { 1.0 };
        let tx = if node.flip_x { w } else { 0.0 };
        let ty = if node.flip_y { h } else { 0.0 };
        parts.push(format!(
            "translate({} {}) scale({} {})",
            fmt_f32(tx),
            fmt_f32(ty),
            fmt_f32(sx),
            fmt_f32(sy)
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

pub(super) fn blend_mode_to_css(mode: BlendMode) -> Option<&'static str> {
    match mode {
        BlendMode::PassThrough | BlendMode::Normal => None,
        BlendMode::Darken => Some("darken"),
        BlendMode::Multiply => Some("multiply"),
        BlendMode::LinearBurn | BlendMode::ColorBurn => Some("color-burn"),
        BlendMode::Lighten => Some("lighten"),
        BlendMode::Screen => Some("screen"),
        BlendMode::LinearDodge | BlendMode::ColorDodge => Some("color-dodge"),
        BlendMode::Overlay => Some("overlay"),
        BlendMode::SoftLight => Some("soft-light"),
        BlendMode::HardLight => Some("hard-light"),
        BlendMode::Difference => Some("difference"),
        BlendMode::Exclusion => Some("exclusion"),
        BlendMode::Hue => Some("hue"),
        BlendMode::Saturation => Some("saturation"),
        BlendMode::Color => Some("color"),
        BlendMode::Luminosity => Some("luminosity"),
    }
}

pub(super) fn color_hex_rgb(color: ColorRgba) -> String {
    let to_u8 = |c: f32| -> u8 { (c.clamp(0.0, 1.0) * 255.0).round() as u8 };
    format!(
        "#{:02x}{:02x}{:02x}",
        to_u8(color.r),
        to_u8(color.g),
        to_u8(color.b)
    )
}

pub(super) fn write_indent(out: &mut BudgetedStringBuf<'_>, depth: usize) -> DesignResult<()> {
    for _ in 0..depth {
        out.push_str("  ")?;
    }
    Ok(())
}

pub(super) fn write_tag(
    out: &mut BudgetedStringBuf<'_>,
    tag: &str,
    attrs: &BTreeMap<&str, String>,
    self_close: bool,
) -> DesignResult<()> {
    out.push('<')?;
    out.push_str(tag)?;
    for (k, v) in attrs {
        out.push(' ')?;
        out.push_str(k)?;
        out.push_str("=\"")?;
        out.push_str(&escape_xml_attr(v))?;
        out.push('"')?;
    }
    if self_close {
        out.push_str("/>")?;
    } else {
        out.push('>')?;
    }
    Ok(())
}

fn write_tag_to_string(
    out: &mut String,
    tag: &str,
    attrs: &BTreeMap<&str, String>,
    self_close: bool,
) {
    out.push('<');
    out.push_str(tag);
    for (k, v) in attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        out.push_str(&escape_xml_attr(v));
        out.push('"');
    }
    if self_close {
        out.push_str("/>");
    } else {
        out.push('>');
    }
}

fn escape_xml_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(super) fn escape_xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn fmt_f32(v: f32) -> String {
    let v = if !v.is_finite() || v == 0.0 { 0.0 } else { v };
    let rounded = (v * 10_000.0).round() / 10_000.0;
    let rounded = if rounded == 0.0 { 0.0 } else { rounded };
    let mut s = String::new();
    let _ = write!(&mut s, "{rounded:.4}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".to_owned() } else { s }
}
