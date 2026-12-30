use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CodeConnectEntry, CodeConnectLabel, McpCodeConnectEntry,
    McpStructuredContent, McpToolResult, NodeId, OccurrenceId, ResolvedView,
};

fn path_outside(path: &str, reason: &str) -> DesignError {
    DesignError::PathOutsideRoot {
        path: path.to_owned(),
        reason: reason.to_owned(),
    }
}

pub fn validate_code_connect_source(source: &str) -> DesignResult<()> {
    if source.is_empty() || source.trim().is_empty() {
        return Err(path_outside(source, "empty code connect source path"));
    }
    if source.contains('\0') {
        return Err(path_outside(source, "contains NUL byte"));
    }
    if source.starts_with('/') || source.starts_with('\\') {
        return Err(path_outside(source, "absolute path is forbidden"));
    }
    if source.contains('\\') {
        return Err(path_outside(source, "backslash separator is forbidden"));
    }
    let bytes = source.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(path_outside(source, "Windows drive prefix is forbidden"));
    }
    for segment in source.split('/') {
        if segment.is_empty() {
            return Err(path_outside(source, "empty path segment"));
        }
        if segment == "." || segment == ".." {
            return Err(path_outside(source, "dot path segment is forbidden"));
        }
    }
    Ok(())
}

pub fn validate_code_connect_entry(key: &str, entry: &CodeConnectEntry) -> DesignResult<()> {
    if key.trim().is_empty() {
        return Err(DesignError::Validation(
            "code connect map key must not be empty".to_owned(),
        ));
    }
    if entry.node_id.trim().is_empty() {
        return Err(DesignError::Validation(format!(
            "code connect entry `{key}` has empty node_id"
        )));
    }
    if entry.node_id != key {
        return Err(DesignError::Validation(format!(
            "code connect entry key `{key}` does not match node_id `{}`",
            entry.node_id
        )));
    }
    if entry.component_name.trim().is_empty() {
        return Err(DesignError::Validation(format!(
            "code connect entry `{key}` has empty component_name"
        )));
    }
    if let CodeConnectLabel::Custom(label) = &entry.label
        && label.trim().is_empty()
    {
        return Err(DesignError::Validation(format!(
            "code connect entry `{key}` has empty custom label"
        )));
    }
    for (prop_key, prop_val) in &entry.prop_map {
        if prop_key.trim().is_empty() || prop_val.trim().is_empty() {
            return Err(DesignError::Validation(format!(
                "code connect entry `{key}` has empty prop_map key or value"
            )));
        }
    }
    validate_code_connect_source(&entry.source)
}

pub(crate) fn format_code_connect_label(label: &CodeConnectLabel) -> &str {
    match label {
        CodeConnectLabel::Gpui => "gpui",
        CodeConnectLabel::React => "react",
        CodeConnectLabel::SwiftUi => "swiftui",
        CodeConnectLabel::KotlinCompose => "kotlin-compose",
        CodeConnectLabel::Custom(value) => value.as_str(),
    }
}

pub fn get_code_connect_map(
    doc: &AkDesignDocument,
    node_ids: Option<&[String]>,
) -> DesignResult<BTreeMap<String, CodeConnectEntry>> {
    for (key, entry) in &doc.code_connect {
        validate_code_connect_entry(key, entry)?;
    }

    match node_ids {
        None => Ok(doc.code_connect.clone()),
        Some(ids) => {
            let mut filtered = BTreeMap::new();
            for id in ids {
                match doc.find_node(id) {
                    crate::ir::FoundNode::One(canonical) => {
                        if let Some(entry) = doc.code_connect.get(canonical.as_str()) {
                            filtered.insert(canonical.as_str().to_owned(), entry.clone());
                        }
                    }
                    crate::ir::FoundNode::Many(addrs) => {
                        return Err(DesignError::InvalidParams(
                            crate::ir::scoped_id::ambiguous_node_message(id, &addrs),
                        ));
                    }
                    crate::ir::FoundNode::None => {
                        if let Some(entry) = doc.code_connect.get(id) {
                            filtered.insert(id.clone(), entry.clone());
                        }
                    }
                }
            }
            Ok(filtered)
        }
    }
}

fn insert_if_present(
    doc: &AkDesignDocument,
    key: &str,
    out: &mut BTreeMap<String, CodeConnectEntry>,
) -> DesignResult<()> {
    if out.contains_key(key) {
        return Ok(());
    }
    if let Some(entry) = doc.code_connect.get(key) {
        validate_code_connect_entry(key, entry)?;
        out.insert(key.to_owned(), entry.clone());
    }
    Ok(())
}

pub fn collect_subtree_code_connect(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    root_occurrence: &OccurrenceId,
) -> DesignResult<BTreeMap<String, CodeConnectEntry>> {
    let mut out = BTreeMap::new();

    if resolved.instances.contains_key(root_occurrence) {
        let mut queue = VecDeque::new();
        let mut visited = BTreeSet::new();
        queue.push_back(root_occurrence.clone());

        while let Some(occ_id) = queue.pop_front() {
            if !visited.insert(occ_id.clone()) {
                continue;
            }
            if let Some(inst) = resolved.instances.get(&occ_id) {
                insert_if_present(doc, inst.occurrence_id.as_str(), &mut out)?;
                insert_if_present(doc, inst.source_node_id.as_str(), &mut out)?;
                if let Some(component_id) = &inst.component_id {
                    insert_if_present(doc, component_id.as_str(), &mut out)?;
                }
                for child in &inst.children {
                    if !visited.contains(child) {
                        queue.push_back(child.clone());
                    }
                }
            }
        }
        return Ok(out);
    }

    let root_node_id = NodeId::new(root_occurrence.as_str());
    if !doc.nodes.contains_key(&root_node_id) {
        return Err(DesignError::NotFound(format!("node `{root_occurrence}`")));
    }

    let mut queue = VecDeque::new();
    let mut visited = BTreeSet::new();
    queue.push_back(root_node_id);

    while let Some(node_id) = queue.pop_front() {
        if !visited.insert(node_id.clone()) {
            continue;
        }
        insert_if_present(doc, node_id.as_str(), &mut out)?;
        if let Some(node) = doc.nodes.get(&node_id) {
            if let Some(component_id) = &node.component_id {
                insert_if_present(doc, component_id.as_str(), &mut out)?;
            }
            for child in &node.children {
                if !visited.contains(child) {
                    queue.push_back(child.clone());
                }
            }
        }
    }

    Ok(out)
}

pub fn get_code_connect_map_mcp(
    doc: &AkDesignDocument,
    node_ids: Option<&[String]>,
) -> DesignResult<McpToolResult> {
    let map = get_code_connect_map(doc, node_ids)?;
    let summary = if map.is_empty() {
        "No Code Connect mappings found.".to_owned()
    } else {
        let mut lines = Vec::with_capacity(map.len() + 1);
        lines.push(format!("Found {} Code Connect mapping(s):", map.len()));
        for (node_id, entry) in &map {
            lines.push(format!(
                "- {node_id}: {} ({}) [{}]",
                entry.component_name,
                entry.source,
                format_code_connect_label(&entry.label)
            ));
        }
        lines.join("\n")
    };
    let wire_map: BTreeMap<String, McpCodeConnectEntry> = map
        .into_iter()
        .map(|(node_id, entry)| {
            let label = format_code_connect_label(&entry.label).to_owned();
            (
                node_id,
                McpCodeConnectEntry {
                    source: entry.source,
                    component_name: entry.component_name,
                    label,
                },
            )
        })
        .collect();
    Ok(McpToolResult::ok(
        summary,
        McpStructuredContent::CodeConnectMap(wire_map),
    ))
}
