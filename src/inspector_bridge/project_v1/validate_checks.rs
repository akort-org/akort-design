use super::*;

pub(super) fn validate_root(root: RawRoot) -> DesignResult<()> {
    let schema_version = root.schema_version.ok_or_else(|| {
        validation_err("invalid design at root: missing or invalid schema_version")
    })?;
    if schema_version != SCHEMA_VERSION {
        return Err(validation_err(format!(
            "unsupported design schema version {schema_version}"
        )));
    }
    validate_optional_name(root.name.as_deref(), "root")?;
    let color_tokens = validate_tokens(root.tokens)?;
    let artboards = root
        .artboards
        .ok_or_else(|| validation_err("invalid design at root: missing field `artboards`"))?;
    if artboards.is_empty() {
        return Err(validation_err(
            "invalid design at root: at least one artboard is required",
        ));
    }
    if artboards.len() > MAX_ARTBOARDS {
        return Err(validation_err(format!(
            "invalid design at artboards: exceeds {MAX_ARTBOARDS} artboards"
        )));
    }
    let (mut ids, mut total_layers) = (HashSet::new(), 0usize);
    for (index, ab) in artboards.iter().enumerate() {
        validate_artboard(ab, index, &color_tokens, &mut ids, &mut total_layers)?;
    }
    if let Some(fig) = root.fig {
        let file_key = fig
            .file_key
            .ok_or_else(|| validation_err("invalid design at fig: missing field `file_key`"))?;
        validate_fig_ref(&InspectorFigRef {
            file_key,
            node_id: fig.node_id,
            url: fig.url,
        })?;
    }
    Ok(())
}

fn validate_tokens(tokens: Option<RawTokens>) -> DesignResult<HashSet<String>> {
    let mut color_keys = HashSet::new();
    let Some(tokens) = tokens else {
        return Ok(color_keys);
    };
    for (key, value) in tokens.colors.unwrap_or_default() {
        if !is_id(&key) || !is_hex_color(&value) {
            return Err(validation_err(format!(
                "invalid design at tokens.colors.{key}: token needs an id key and a #rgb, #rrggbb or #rrggbbaa value"
            )));
        }
        color_keys.insert(key);
    }
    for (key, value) in tokens.spacing.unwrap_or_default() {
        if !is_id(&key) {
            return Err(validation_err(format!(
                "invalid design at tokens.spacing.{key}: bad token key"
            )));
        }
        check_range(
            value,
            0.0,
            MAX_COORD,
            &format!("tokens.spacing.{key}"),
            "value",
        )?;
    }
    for (key, value) in tokens.font_sizes.unwrap_or_default() {
        if !is_id(&key) {
            return Err(validation_err(format!(
                "invalid design at tokens.font_sizes.{key}: bad token key"
            )));
        }
        if value <= 0.0 {
            return Err(validation_err(format!(
                "invalid design at tokens.font_sizes.{key}: value must be positive"
            )));
        }
        check_range(
            value,
            0.0,
            MAX_FONT_SIZE,
            &format!("tokens.font_sizes.{key}"),
            "value",
        )?;
    }
    Ok(color_keys)
}

struct ValidateCursor<'a> {
    items: &'a [RawLayer],
    next_index: usize,
    stacked: bool,
    depth: usize,
    parent_at: String,
}

fn push_cursor<'a>(
    stack: &mut Vec<ValidateCursor<'a>>,
    children: &'a [RawLayer],
    stacked: bool,
    depth: usize,
    at: &str,
) -> DesignResult<()> {
    if children.is_empty() {
        return Ok(());
    }
    if depth > MAX_INSPECTOR_DEPTH {
        return Err(validation_err(format!(
            "invalid design at {at}: depth exceeds {MAX_INSPECTOR_DEPTH}"
        )));
    }
    stack.push(ValidateCursor {
        items: children,
        next_index: 0,
        stacked,
        depth,
        parent_at: at.to_owned(),
    });
    Ok(())
}

fn validate_artboard(
    ab: &RawLayer,
    index: usize,
    color_tokens: &HashSet<String>,
    ids: &mut HashSet<String>,
    total_layers: &mut usize,
) -> DesignResult<()> {
    let at = format!("artboards[{index}]");
    let id = ab
        .id
        .as_deref()
        .ok_or_else(|| validation_err(format!("invalid design at {at}: missing field `id`")))?;
    if !is_id(id) {
        return Err(validation_err(format!(
            "invalid design at {at}: id must be 1-64 of [A-Za-z0-9_.-]"
        )));
    }
    if !ids.insert(id.to_owned()) {
        return Err(validation_err(format!(
            "invalid design at {at}: duplicate id `{id}`"
        )));
    }
    validate_optional_name(ab.name.as_deref(), &at)?;
    check_opt_num(ab.x, -MAX_COORD, MAX_COORD, &at, "x")?;
    check_opt_num(ab.y, -MAX_COORD, MAX_COORD, &at, "y")?;
    check_req_pos(ab.width, MAX_COORD, &at, "width")?;
    check_req_pos(ab.height, MAX_COORD, &at, "height")?;
    validate_fill(ab.fill.as_deref(), color_tokens, &at)?;
    let stacked = validate_stack(ab.layout.as_ref(), &at)?;
    check_opt_num(ab.gap, 0.0, MAX_COORD, &at, "gap")?;
    check_opt_num(ab.padding, 0.0, MAX_COORD, &at, "padding")?;

    let (mut stack, mut remaining_steps) = (Vec::new(), MAX_TRAVERSAL_STEPS);
    push_cursor(&mut stack, &ab.children, stacked, 1, &at)?;
    while let Some(top) = stack.last_mut() {
        if top.next_index >= top.items.len() {
            stack.pop();
            continue;
        }
        if remaining_steps == 0 {
            return Err(validation_err(format!(
                "invalid design at {}: traversal exceeded {MAX_TRAVERSAL_STEPS} steps",
                top.parent_at
            )));
        }
        remaining_steps -= 1;
        let idx = top.next_index;
        top.next_index += 1;
        let (item, item_stacked, item_depth) = (&top.items[idx], top.stacked, top.depth);
        let item_at = format!("{}.children[{idx}]", top.parent_at);
        validate_layer(
            item,
            item_stacked,
            item_depth,
            &item_at,
            color_tokens,
            ids,
            total_layers,
            &mut stack,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_layer<'a>(
    l: &'a RawLayer,
    stacked: bool,
    depth: usize,
    at: &str,
    color_tokens: &HashSet<String>,
    ids: &mut HashSet<String>,
    total_layers: &mut usize,
    stack: &mut Vec<ValidateCursor<'a>>,
) -> DesignResult<()> {
    *total_layers += 1;
    if *total_layers > MAX_NODES {
        return Err(validation_err(format!(
            "invalid design at {at}: total layers exceed {MAX_NODES}"
        )));
    }
    let kind = l
        .kind
        .as_deref()
        .ok_or_else(|| validation_err(format!("invalid design at {at}: missing field `type`")))?;
    let id =
        l.id.as_deref()
            .ok_or_else(|| validation_err(format!("invalid design at {at}: missing field `id`")))?;
    if !is_id(id) {
        return Err(validation_err(format!(
            "invalid design at {at}: id must be 1-64 of [A-Za-z0-9_.-]"
        )));
    }
    if !ids.insert(id.to_owned()) {
        return Err(validation_err(format!(
            "invalid design at {id}: duplicate id"
        )));
    }
    check_opt_num(l.x, -MAX_COORD, MAX_COORD, id, "x")?;
    check_opt_num(l.y, -MAX_COORD, MAX_COORD, id, "y")?;
    if stacked && (l.x.is_some() || l.y.is_some()) {
        return Err(validation_err(format!(
            "invalid design at {id}: a child of a row or column stack must not set x or y"
        )));
    }
    match kind {
        "frame" => {
            check_allowed_layer_fields(l.seen_fields, ALLOWED_FRAME, id)?;
            check_req_extent(l.width, id, "width")?;
            check_req_extent(l.height, id, "height")?;
            validate_fill(l.fill.as_deref(), color_tokens, id)?;
            check_opt_num(l.radius, 0.0, MAX_COORD, id, "radius")?;
            let child_stacked = validate_stack(l.layout.as_ref(), id)?;
            check_opt_num(l.gap, 0.0, MAX_COORD, id, "gap")?;
            check_opt_num(l.padding, 0.0, MAX_COORD, id, "padding")?;
            push_cursor(stack, &l.children, child_stacked, depth + 1, id)
        }
        "rect" => {
            check_allowed_layer_fields(l.seen_fields, ALLOWED_RECT, id)?;
            check_req_extent(l.width, id, "width")?;
            check_req_extent(l.height, id, "height")?;
            validate_fill(l.fill.as_deref(), color_tokens, id)?;
            check_opt_num(l.radius, 0.0, MAX_COORD, id, "radius")
        }
        "text" => {
            check_allowed_layer_fields(l.seen_fields, ALLOWED_TEXT, id)?;
            let text = l.text.as_deref().ok_or_else(|| {
                validation_err(format!("invalid design at {id}: missing field `text`"))
            })?;
            if text.len() > MAX_TEXT_BYTES {
                return Err(validation_err(format!(
                    "invalid design at {id}: text exceeds {MAX_TEXT_BYTES} bytes"
                )));
            }
            if text.chars().any(is_forbidden_xml_char) {
                return Err(validation_err(format!(
                    "invalid design at {id}: text must not contain control or noncharacter characters"
                )));
            }
            check_req_pos(l.font_size, MAX_FONT_SIZE, id, "font_size")?;
            validate_fill(l.fill.as_deref(), color_tokens, id)
        }
        "image" => {
            check_allowed_layer_fields(l.seen_fields, ALLOWED_IMAGE, id)?;
            check_req_extent(l.width, id, "width")?;
            check_req_extent(l.height, id, "height")?;
            let asset = l.asset.as_deref().ok_or_else(|| {
                validation_err(format!("invalid design at {id}: missing field `asset`"))
            })?;
            if !is_valid_asset_path(asset) {
                return Err(validation_err(format!(
                    "invalid design at {id}: asset must be a relative .png path"
                )));
            }
            Ok(())
        }
        other => Err(validation_err(format!(
            "invalid design at {at}: unknown layer type `{other}`"
        ))),
    }
}

fn check_allowed_layer_fields(seen: u16, allowed: u16, id: &str) -> DesignResult<()> {
    let extra = seen & !allowed;
    if extra != 0
        && let Some((_, name)) = LAYER_FIELDS.iter().find(|(bit, _)| extra & bit != 0)
    {
        return Err(validation_err(format!(
            "invalid design at {id}: unknown field `{name}`"
        )));
    }
    Ok(())
}

fn check_range(v: f64, lo: f64, hi: f64, at: &str, field: &str) -> DesignResult<()> {
    if v.is_finite() && (lo..=hi).contains(&v) {
        Ok(())
    } else {
        Err(validation_err(format!(
            "invalid design at {at}: {field} out of range"
        )))
    }
}
fn check_opt_num(val: Option<f64>, lo: f64, hi: f64, at: &str, field: &str) -> DesignResult<()> {
    match val {
        None => Ok(()),
        Some(v) => check_range(v, lo, hi, at, field),
    }
}
fn check_req_extent(val: Option<f64>, at: &str, field: &str) -> DesignResult<()> {
    check_range(
        val.ok_or_else(|| {
            validation_err(format!(
                "invalid design at {at}: `{field}` must be a number"
            ))
        })?,
        0.0,
        MAX_COORD,
        at,
        field,
    )
}
fn check_req_pos(val: Option<f64>, hi: f64, at: &str, field: &str) -> DesignResult<()> {
    let v = val.ok_or_else(|| {
        validation_err(format!(
            "invalid design at {at}: `{field}` must be a number"
        ))
    })?;
    if !v.is_finite() {
        return Err(validation_err(format!(
            "invalid design at {at}: {field} out of range"
        )));
    }
    if v > 0.0 {
        check_range(v, 0.0, hi, at, field)
    } else {
        Err(validation_err(format!(
            "invalid design at {at}: {field} must be positive"
        )))
    }
}
fn validate_optional_name(name: Option<&str>, at: &str) -> DesignResult<()> {
    if let Some(name) = name
        && !is_valid_name(name)
    {
        return Err(validation_err(format!(
            "invalid design at {at}: name must be short single-line text"
        )));
    }
    Ok(())
}
fn validate_fill(fill: Option<&str>, color_tokens: &HashSet<String>, at: &str) -> DesignResult<()> {
    let Some(fill) = fill else { return Ok(()) };
    let valid = match fill.strip_prefix('$') {
        Some(name) => color_tokens.contains(name),
        None => is_hex_color(fill),
    };
    if valid {
        Ok(())
    } else {
        Err(validation_err(format!(
            "invalid design at {at}: fill must be #rgb, #rrggbb, #rrggbbaa or $token"
        )))
    }
}
fn validate_stack(layout: Option<&RawLayout>, at: &str) -> DesignResult<bool> {
    match layout {
        None => Ok(false),
        Some(RawLayout::Valid(s)) if matches!(s.as_str(), "row" | "column") => Ok(true),
        Some(_) => Err(validation_err(format!(
            "invalid design at {at}: layout must be \"row\" or \"column\""
        ))),
    }
}
