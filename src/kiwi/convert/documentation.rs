//! Descriptions, links to documentation, and the scopes and code names of variables.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::ir::{AkDesignDocument, Documentation, NodeId, NodeKind, NodeRecord, VariableUsage};
use crate::kiwi::schema_table::KiwiValue;

use super::blob_table::rows_of;
use super::import_pass::ImportPurpose;

const TEXT: &str = "symbolDescription";
const STYLE_TEXT: &str = "styleDescription";
/// The formatted copy, which older files leave out or fill with the plain text.
const HTML: &str = "description";
const LINKS: &str = "symbolLinks";
const SCOPES: &str = "variableScopes";
const EVERYWHERE: &str = "ALL_SCOPES";
const CODE: &str = "codeSyntax";

type Fields = BTreeMap<String, KiwiValue>;

/// The words of a formatted text whose only tags are paragraphs and line breaks.
fn plain_words(html: &str) -> Option<String> {
    let mut words = String::with_capacity(html.len());
    let mut rest = html;
    while let Some((before, tagged)) = rest.split_once('<') {
        words.push_str(before);
        let (tag, after) = tagged.split_once('>')?;
        let name = tag.trim_matches(|c: char| c == '/' || c.is_whitespace());
        if !matches!(name, "p" | "br") {
            return None;
        }
        words.push(' ');
        rest = after;
    }
    words.push_str(rest);
    let entities = [
        ("&nbsp;", " "),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&amp;", "&"),
    ];
    let words = entities
        .iter()
        .fold(words, |words, (entity, plain)| words.replace(entity, plain));
    Some(words)
}

fn says_more(html: &str, text: &str) -> bool {
    let same = |words: &str| words.split_whitespace().eq(text.split_whitespace());
    !(same(html) || plain_words(html).is_some_and(|words| same(&words)))
}

fn string<'a>(nc: &'a KiwiValue, field: &str) -> Option<&'a str> {
    let text = nc.field(field).and_then(KiwiValue::as_str);
    text.filter(|text| !text.is_empty())
}

fn links_of(nc: &KiwiValue) -> Vec<String> {
    let links = rows_of(Some(nc), LINKS).iter();
    let links = links.filter_map(|link| string(link, "uri"));
    links.map(str::to_owned).collect()
}

fn read(nc: &KiwiValue, text_field: &str) -> Option<Box<Documentation>> {
    let text = string(nc, text_field);
    let html = string(nc, HTML).filter(|html| says_more(html, text.unwrap_or_default()));
    let own = Documentation {
        text: text.map(str::to_owned),
        html: html.map(str::to_owned),
        links: Some(links_of(nc)),
    };
    own.stated()
}

/// `None` for a picture, which shows none of it.
pub(super) fn from_node(nc: &KiwiValue, purpose: ImportPurpose) -> Option<Box<Documentation>> {
    (purpose == ImportPurpose::Editable).then(|| read(nc, TEXT))?
}

pub(super) fn from_style(nc: &KiwiValue) -> Option<Box<Documentation>> {
    read(nc, STYLE_TEXT)
}

fn write(nc: &mut Fields, own: Option<&Documentation>, raw: Option<&KiwiValue>, text_field: &str) {
    // A field that the file states without saying anything stays as it is.
    for field in [text_field, HTML, LINKS] {
        let stated = raw.and_then(|raw| raw.field(field));
        let is_empty = |value: &&KiwiValue| match value {
            KiwiValue::String(text) => text.is_empty(),
            KiwiValue::Array(rows) => rows.is_empty(),
            _ => false,
        };
        if let Some(empty) = stated.filter(is_empty) {
            nc.insert(field.to_owned(), empty.clone());
        }
    }
    let Some(own) = own else {
        return;
    };
    let text = own.text.as_deref().unwrap_or_default();
    if !text.is_empty() {
        nc.insert(text_field.to_owned(), KiwiValue::String(text.to_owned()));
    }
    // A stored copy that says the same stays as it is.
    let stored = raw.and_then(|raw| string(raw, HTML));
    let stored = stored.filter(|html| !says_more(html, text));
    if let Some(html) = own
        .html
        .as_deref()
        .or(stored)
        .filter(|html| !html.is_empty())
    {
        nc.insert(HTML.to_owned(), KiwiValue::String(html.to_owned()));
    }
    let links = own.links.as_deref().unwrap_or_default();
    if links.is_empty() {
        return;
    }
    let stored = raw.filter(|raw| links_of(raw) == links);
    let rows = stored.and_then(|raw| raw.field(LINKS)).cloned();
    let rows = rows.unwrap_or_else(|| {
        let link = |uri: &String| {
            KiwiValue::Object([("uri".to_owned(), KiwiValue::String(uri.clone()))].into())
        };
        KiwiValue::Array(links.iter().map(link).collect())
    });
    nc.insert(LINKS.to_owned(), rows);
}

pub(super) fn write_node(nc: &mut Fields, node: &NodeRecord, raw: Option<&KiwiValue>) {
    write(nc, node.documentation.as_deref(), raw, TEXT);
}

pub(super) fn write_style(nc: &mut Fields, own: Option<&Documentation>, raw: Option<&KiwiValue>) {
    write(nc, own, raw, STYLE_TEXT);
}

fn component_of<'d>(doc: &'d AkDesignDocument, node: &NodeRecord) -> Option<&'d NodeRecord> {
    let id = node.component_id.as_ref();
    let id = id.filter(|_| node.kind == NodeKind::Instance);
    id.and_then(|id| doc.nodes.get(id))
}

/// Figma repeats the words of a component on each instance; the text states them only where they differ.
pub(super) fn leave_out_repeated(doc: &mut AkDesignDocument) {
    let own = |node: &NodeRecord| -> Option<(NodeId, Option<Box<Documentation>>)> {
        let component = component_of(doc, node)?.documentation.as_deref();
        let own = node.documentation.as_deref();
        let is_silent = own.is_none() && component.is_none();
        (!is_silent).then(|| (node.id.clone(), Documentation::beside(own, component)))
    };
    let found: Vec<_> = doc.nodes.values().filter_map(own).collect();
    for (id, documentation) in found {
        if let Some(node) = doc.nodes.get_mut(&id) {
            node.documentation = documentation;
        }
    }
}

/// `node` with the words of its component, if it is an instance that leaves them to it.
pub(super) fn with_component<'n>(
    doc: &AkDesignDocument,
    node: &'n NodeRecord,
) -> Cow<'n, NodeRecord> {
    let Some(component) = component_of(doc, node) else {
        return Cow::Borrowed(node);
    };
    let own = node.documentation.as_deref();
    let resolved = Documentation::resolved(own, component.documentation.as_deref());
    if resolved == node.documentation {
        return Cow::Borrowed(node);
    }
    Cow::Owned(NodeRecord {
        documentation: resolved,
        ..node.clone()
    })
}

pub(super) fn usage_from_kiwi(nc: &KiwiValue) -> Option<Box<VariableUsage>> {
    let names = |scopes: &[KiwiValue]| -> Vec<String> {
        let names = scopes.iter().filter_map(KiwiValue::as_str);
        names.map(str::to_owned).collect()
    };
    let scopes = nc.field(SCOPES).and_then(KiwiValue::as_array).map(names);
    let entry = |entry: &KiwiValue| {
        let platform = string(entry, "platform")?;
        Some((platform.to_owned(), string(entry, "value")?.to_owned()))
    };
    let code = rows_of(nc.field(CODE), "entries").iter();
    let usage = VariableUsage {
        scopes: scopes.filter(|scopes| *scopes != [EVERYWHERE]),
        code: code.filter_map(entry).collect(),
    };
    usage.stated()
}

pub(super) fn write_usage(nc: &mut Fields, own: Option<&VariableUsage>, raw: Option<&KiwiValue>) {
    let everywhere = || vec![EVERYWHERE.to_owned()];
    let states = |field: &str| raw.is_some_and(|raw| raw.field(field).is_some());
    let scopes = own.and_then(|own| own.scopes.clone());
    if let Some(scopes) = scopes.or_else(|| states(SCOPES).then(everywhere)) {
        let names = scopes.iter().map(|name| KiwiValue::enum_named(name));
        nc.insert(SCOPES.to_owned(), KiwiValue::Array(names.collect()));
    }
    let code = own.map(|own| &own.code).filter(|code| !code.is_empty());
    if code.is_none() && !states(CODE) {
        return;
    }
    let entry = |(platform, name): (&String, &String)| {
        let fields = [
            ("platform".to_owned(), KiwiValue::enum_named(platform)),
            ("value".to_owned(), KiwiValue::String(name.clone())),
        ];
        KiwiValue::Object(fields.into())
    };
    let entries = code.into_iter().flatten().map(entry).collect();
    let entries = [("entries".to_owned(), KiwiValue::Array(entries))];
    nc.insert(CODE.to_owned(), KiwiValue::Object(entries.into()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_and_breaks_say_no_more_than_the_plain_text() {
        for html in [
            "Keywords: a & b",
            "<p>Keywords: a &amp; b</p>",
            "<p>Keywords:<br>a</p><p>&amp; b </p>",
        ] {
            assert!(!says_more(html, "Keywords: a & b"), "{html}");
        }
        for html in [
            "<p>Keywords: <strong>a</strong> &amp; b</p>",
            "<p>Keywords: a &amp; c</p>",
            "<p>Keywords: a &amp; b <",
        ] {
            assert!(says_more(html, "Keywords: a & b"), "{html}");
        }
    }
}
