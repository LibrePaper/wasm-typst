//! An HTML page and the source range each piece of its text came from, for a
//! host that edits the source through the page. All offsets are UTF-8 bytes.

use ecow::{eco_format, EcoString};
use serde_json::{json, Value};
use std::{collections::HashMap, ops::Range, path::Path};
use typst::{
    syntax::{LinkedNode, Source, Span, SpanKind, SyntaxKind, VirtualRoot},
    World,
};
use typst_html::{HtmlDocument, HtmlElement, HtmlNode, HtmlOptions};
use wasm_helpers::diagnostic::RenderedDocument;

use crate::typst::compile_html_observed;

#[derive(Default)]
struct Claim {
    location: Option<(Range<usize>, &'static str)>,
    repeated: bool,
}

fn context(kind: SyntaxKind, outer: Option<&'static str>) -> Option<&'static str> {
    outer.or(match kind {
        SyntaxKind::ShowRule => Some("show"),
        SyntaxKind::LetBinding | SyntaxKind::Closure | SyntaxKind::SetRule => Some("definition"),
        _ => None,
    })
}

fn classify(node: &LinkedNode, outer: Option<&'static str>) -> &'static str {
    if let Some(scope) = outer {
        return scope;
    }
    // Typst evaluates literal raw markup with each line's own Text span.
    // Admit only the complete payload of one single-backtick pair. Other
    // raw lines may carry language annotations, trimming or highlighting.
    if let Some(raw) = node.parent().filter(|n| n.kind() == SyntaxKind::Raw) {
        let delim = |n: LinkedNode| n.kind() == SyntaxKind::RawDelim && n.len() == 1;
        let mut parts = raw.children();
        return if raw.parent().is_some_and(|p| p.kind() == SyntaxKind::Markup)
            && node.kind() == SyntaxKind::Text
            && parts.next().is_some_and(delim)
            && parts.next().is_some_and(|n| n.range() == node.range())
            && parts.next().is_some_and(delim)
            && parts.next().is_none()
        {
            "inline-code"
        } else {
            "unknown"
        };
    }
    match node.kind() {
        SyntaxKind::Text | SyntaxKind::Space => "literal",
        _ => "unknown",
    }
}

// Numbered spans name syntax nodes directly. Walk each compiler tree once,
// retaining only emitted nodes. Repeated Source::find calls rescan siblings.
fn index(node: LinkedNode, outer: Option<&'static str>, claims: &mut HashMap<Span, Claim>) {
    let scope = context(node.kind(), outer);
    if let Some(claim) = claims.get_mut(&node.span()) {
        claim.location = Some((node.range(), classify(&node, scope)));
    }
    if node.get().children().len() > 0 {
        for child in node.children() {
            index(child, scope, claims);
        }
    }
}

fn emission(span: Span, text: &str, claim: &Claim, source: Option<&Source>) -> Value {
    let mut row = json!({"text":text, "origin":"unknown"});
    let Some(id) = span.id() else {
        row["origin"] = "detached".into();
        return row;
    };
    let (range, kind) = match span.get() {
        SpanKind::Range { range, .. } if matches!(id.root(), VirtualRoot::Project) => {
            // A raw byte span can name just part of an expression. Keep its
            // jump even when no exact syntax node exists.
            let kind = source
                .and_then(|s| s.find(span).filter(|leaf| leaf.range() == range))
                .map_or("unknown", |leaf| {
                    let mut scope = None;
                    let mut node = Some(&leaf);
                    while let Some(n) = node {
                        scope = context(n.kind(), scope);
                        node = n.parent();
                    }
                    classify(&leaf, scope)
                });
            (range, kind)
        }
        _ => match &claim.location {
            Some((range, kind)) => (range.clone(), *kind),
            None => return row,
        },
    };
    let origin = match source.and_then(|s| s.text().get(range.clone())) {
        None => "unknown",
        Some(raw) if raw != text => "transformed",
        Some(_) if matches!(kind, "literal" | "inline-code") && claim.repeated => "repeated",
        Some(_) => kind,
    };
    row["file"] = id.vpath().get_without_slash().to_string().into();
    row["range"] = json!([range.start, range.end]);
    row["origin"] = origin.into();
    row
}

// typst-html's writer is private. Serialize a marked copy, then compare
// every intervening byte to the ordinary page without rebuilding that page.
const MARK: char = '\u{e000}';
const ENTITY: &str = "&#xe000;";
fn mark(element: &mut HtmlElement, rows: &mut Vec<(Span, EcoString)>) {
    for child in element.children.make_mut() {
        match child {
            HtmlNode::Element(el) => mark(el, rows),
            HtmlNode::Text(text, span) => {
                let marked = eco_format!("{MARK}{text}{MARK}");
                rows.push((*span, std::mem::replace(text, marked)));
            }
            HtmlNode::Frame(_) | HtmlNode::Tag(_) => {}
        }
    }
}

fn capture(world: &dyn World, doc: &HtmlDocument, ordinary: &str) -> Option<Vec<Value>> {
    if ordinary.contains(MARK) || ordinary.contains(ENTITY) {
        return None;
    }
    let mut copy = doc.clone();
    let mut rows = vec![];
    mark(copy.root_mut(), &mut rows);
    let marked = typst_html::html(&copy, &HtmlOptions::default()).ok()?;
    drop(copy);

    // World::source constructs a fresh Source on every included-file read.
    let mut sources = HashMap::new();
    let mut claims = HashMap::<Span, Claim>::new();
    for (span, _) in &rows {
        claims
            .entry(*span)
            .and_modify(|c| c.repeated = true)
            .or_default();
        if let Some(id) = span
            .id()
            .filter(|id| matches!(id.root(), VirtualRoot::Project))
        {
            sources.entry(id).or_insert_with(|| world.source(id).ok());
        }
    }
    for source in sources.values().flatten() {
        index(LinkedNode::new(source.root()), None, &mut claims);
    }

    // In preformatted text the same marker can appear as a numeric entity.
    let mut parts = marked.split(MARK).flat_map(|piece| piece.split(ENTITY));
    let mut rest = ordinary.strip_prefix(parts.next()?)?;
    let mut output = Vec::with_capacity(rows.len());
    for (span, text) in rows {
        let start = ordinary.len() - rest.len();
        rest = rest.strip_prefix(parts.next()?)?;
        let source = span.id().and_then(|id| sources.get(&id)?.as_ref());
        let mut row = emission(span, &text, &claims[&span], source);
        row["html"] = json!([start, ordinary.len() - rest.len()]);
        output.push(row);
        rest = rest.strip_prefix(parts.next()?)?;
    }
    (parts.next().is_none() && rest.is_empty()).then_some(output)
}

fn run(input: &Value) -> Result<Value, String> {
    let main = input["main"].as_str().ok_or("missing main")?;
    let texts = &input["texts"];
    let source = texts[main].as_str().ok_or("missing source")?;
    let files = |path: &Path| {
        let name = path.to_str()?;
        if let Some(text) = texts[name].as_str() {
            return Some(text.as_bytes().to_vec());
        }
        // Binary strings encode one byte per U+0000..U+00FF scalar.
        input["assets"][name]
            .as_str()?
            .chars()
            .map(|ch| u8::try_from(ch).ok())
            .collect()
    };
    let mut emissions = Some(vec![]);
    let result = compile_html_observed(source, main, &files, &[], None, |world, doc, html| {
        if input["capture"] == true {
            emissions = capture(world, doc, html);
        }
    });
    match result.compiled.output {
        Some(RenderedDocument::Html(html)) => {
            // The HTML source tags use the compiler's table, not the emission file indices.
            let mut result = json!({"declined": emissions.is_none(), "sources": result.sources});
            result["html"] = Value::String(html);
            result["emissions"] = Value::Array(emissions.unwrap_or_default());
            Ok(result)
        }
        _ => Err(format!("{:?}", result.compiled.diagnostics)),
    }
}

/// Answers one request as JSON. A request it cannot serve is an `error`.
pub fn answer(request: &str) -> String {
    serde_json::from_str(request)
        .map_err(|_| "invalid JSON".to_owned())
        .and_then(|request| run(&request).map_err(|error| error.to_string()))
        .unwrap_or_else(|error| json!({ "error": error }))
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every literal piece names source bytes equal to its text, at the place in
    /// the page where that text stands, and the page is the ordinary one.
    fn literals(main: &str, texts: Value, ordinary: &str) -> Vec<String> {
        let request = json!({ "main": main, "texts": texts, "capture": true });
        let reply: Value = serde_json::from_str(&answer(&request.to_string())).unwrap();
        let html = reply["html"].as_str().unwrap();
        assert_eq!(html, ordinary);
        let at = |value: &Value, i: usize| value[i].as_u64().unwrap() as usize;
        let mut found = Vec::new();
        for piece in reply["emissions"].as_array().unwrap() {
            if piece["origin"] != "literal" {
                continue;
            }
            let (text, range) = (piece["text"].as_str().unwrap(), &piece["range"]);
            let source = texts[piece["file"].as_str().unwrap()].as_str().unwrap();
            assert_eq!(&source[at(range, 0)..at(range, 1)], text);
            let shown = &html[at(&piece["html"], 0)..at(&piece["html"], 1)];
            assert_eq!(shown, crate::page::escape(text));
            found.push(text.to_owned());
        }
        found
    }

    fn ordinary(source: &str) -> String {
        match crate::typst::compile_html(source, "a.typ", &|_: &Path| None, &[], None)
            .compiled
            .output
        {
            Some(RenderedDocument::Html(page)) => page,
            _ => panic!("no page"),
        }
    }

    #[test]
    fn prose_names_its_bytes_through_a_run_of_edits() {
        // The previous parse is reused, so each step also checks that nothing
        // of the last one is left in the page.
        for source in [
            "= Café\n\nHello *big* world.\n",
            "= Café noir\n\nHello *big* world.\n",
            "= Café noir\n\nHello *big* wide world.\n\nMore.\n",
            "Hello.\n",
        ] {
            let page = ordinary(source);
            let found = literals("a.typ", json!({ "a.typ": source }), &page);
            assert!(
                found.iter().any(|piece| piece.contains("Hello")),
                "{found:?}"
            );
        }
    }

    #[test]
    fn a_request_it_cannot_read_is_an_error() {
        assert!(answer("{").contains("error"));
        assert!(answer("{\"main\": \"a\", \"texts\": {}}").contains("error"));
    }
}
