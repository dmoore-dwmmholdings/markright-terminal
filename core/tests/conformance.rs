//! Pinned CommonMark 0.31.2 and GFM 0.29 conformance for the production
//! parser (Comrak =0.59.0), category coverage for MRK-R1.AC1, and the
//! production safety and text-preservation checks over the whole corpus.
//!
//! The normative comparisons render raw HTML as strings only, to compare
//! with the spec. They are never shown. The production export is checked
//! separately below.
use comrak::nodes::NodeValue;
use markright_core::{Document, DocumentKind, baseline_options, export_html, export_source};
use std::collections::BTreeMap;

fn corpus(name: &str) -> Vec<serde_json::Value> {
    let text = match name {
        "commonmark" => include_str!("../../fixtures/commonmark-0.31.2.json"),
        _ => include_str!("../../fixtures/gfm-0.29.json"),
    };
    serde_json::from_str::<serde_json::Value>(text)
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

/// The spec's own rendering settings: raw HTML and every URL kept as strings.
fn normative(gfm: bool) -> comrak::Options<'static> {
    let mut o = if gfm {
        baseline_options()
    } else {
        comrak::Options::default()
    };
    o.render.r#unsafe = true;
    o.render.escape = false;
    o.render.full_info_string = false;
    o
}

fn failures(cases: &[serde_json::Value], options: &comrak::Options) -> Vec<u64> {
    cases
        .iter()
        .filter(|c| {
            comrak::markdown_to_html(c["markdown"].as_str().unwrap(), options)
                != c["html"].as_str().unwrap()
        })
        .map(|c| c["example"].as_u64().unwrap())
        .collect()
}

#[test]
fn versions_are_pinned() {
    assert_eq!(markright_core::COMMONMARK_VERSION, "0.31.2");
    assert_eq!(markright_core::GFM_VERSION, "0.29");
    assert_eq!(comrak::version(), "0.59.0");
    assert_eq!(corpus("commonmark").len(), 652);
    assert_eq!(corpus("gfm").len(), 24);
}

#[test]
fn commonmark_0_31_2_passes_in_full() {
    assert_eq!(
        failures(&corpus("commonmark"), &normative(false)),
        Vec::<u64>::new()
    );
}

#[test]
fn baseline_gfm_extensions_change_only_classified_commonmark_examples() {
    // With GFM on, these four CommonMark "not an autolink" examples become
    // GFM extended autolinks by design (bare URL / email text inside them).
    // .md and .mrk both parse as CommonMark plus GFM, so this is the baseline.
    let got = failures(&corpus("commonmark"), &normative(true));
    assert_eq!(
        got,
        vec![602, 608, 611, 612],
        "GFM-on CommonMark drift needs review"
    );
}

#[test]
fn gfm_0_29_differences_are_classified() {
    // 279, 280: task list checkbox attribute order (`disabled="" checked=""`),
    //           harmless per format 0.1 ("checkbox attribute ordering").
    // 652:      GFM tag filter. Markright never passes raw HTML through, so the
    //           production export escapes it instead (see production tests).
    assert_eq!(
        failures(&corpus("gfm"), &normative(true)),
        vec![279, 280, 652]
    );
}

/// MRK-R1.AC1: every named construct has pinned examples, and every pinned
/// example of it passes (GFM differences above are the only exceptions).
#[test]
fn corpus_covers_every_mrk_r1_category() {
    let required: &[(&str, &[(&str, &str)])] = &[
        (
            "headings",
            &[
                ("commonmark", "ATX headings"),
                ("commonmark", "Setext headings"),
            ],
        ),
        ("paragraphs", &[("commonmark", "Paragraphs")]),
        (
            "emphasis and strong",
            &[("commonmark", "Emphasis and strong emphasis")],
        ),
        ("blockquotes", &[("commonmark", "Block quotes")]),
        (
            "ordered and unordered lists",
            &[("commonmark", "List items"), ("commonmark", "Lists")],
        ),
        ("task lists", &[("gfm", "Task list items (extension)")]),
        (
            "links",
            &[
                ("commonmark", "Links"),
                ("commonmark", "Link reference definitions"),
            ],
        ),
        ("images", &[("commonmark", "Images")]),
        ("thematic breaks", &[("commonmark", "Thematic breaks")]),
        ("escapes", &[("commonmark", "Backslash escapes")]),
        (
            "autolinks",
            &[
                ("commonmark", "Autolinks"),
                ("gfm", "Autolinks (extension)"),
            ],
        ),
        ("strikethrough", &[("gfm", "Strikethrough (extension)")]),
        ("fenced code", &[("commonmark", "Fenced code blocks")]),
        ("indented code", &[("commonmark", "Indented code blocks")]),
        ("GFM tables", &[("gfm", "Tables (extension)")]),
    ];
    let classified = [279u64, 280, 652];
    let mut counts = BTreeMap::new();
    for (category, sections) in required {
        let mut n = 0;
        for (which, section) in *sections {
            let options = normative(*which == "gfm");
            for c in corpus(which).iter().filter(|c| c["section"] == *section) {
                n += 1;
                let ex = c["example"].as_u64().unwrap();
                let out = comrak::markdown_to_html(c["markdown"].as_str().unwrap(), &options);
                assert!(
                    out == c["html"].as_str().unwrap() || classified.contains(&ex),
                    "{category}: {which} example {ex} failed"
                );
            }
        }
        assert!(n > 0, "{category} has no pinned examples");
        counts.insert(*category, n);
    }
    println!("MRK-R1.AC1 coverage: {counts:?}");
}

fn escape_like_comrak(s: &str) -> String {
    s.replace('\0', "\u{FFFD}")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Every text-bearing node's literal must reach the HTML export, escaped.
fn assert_text_preserved(source: &str, html: &str, label: &str) {
    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, source, &baseline_options());
    for node in root.descendants() {
        let literal = match &node.data.borrow().value {
            NodeValue::Text(t) => t.to_string(),
            NodeValue::Code(c) => c.literal.clone(),
            NodeValue::CodeBlock(c) => {
                if let Some((_, meta)) = c.info.split_once([' ', '\t']) {
                    let meta = escape_like_comrak(meta.trim());
                    assert!(
                        meta.is_empty() || html.contains(&meta),
                        "{label}: info {meta:?} dropped"
                    );
                }
                c.literal.clone()
            }
            NodeValue::HtmlBlock(h) => h.literal.clone(),
            NodeValue::HtmlInline(h) => h.clone(),
            _ => continue,
        };
        let escaped = escape_like_comrak(&literal);
        assert!(
            html.contains(&escaped),
            "{label}: text {literal:?} was dropped from the export"
        );
    }
}

/// The export may only contain the tags Comrak's safe renderer emits, with
/// no event-handler attributes and no dangerous link targets.
fn assert_inert(html: &str, label: &str) {
    const TAGS: &[&str] = &[
        "p",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "em",
        "strong",
        "del",
        "blockquote",
        "ul",
        "ol",
        "li",
        "a",
        "img",
        "hr",
        "br",
        "code",
        "pre",
        "table",
        "thead",
        "tbody",
        "tr",
        "th",
        "td",
        "input",
    ];
    let mut rest = html;
    while let Some(p) = rest.find('<') {
        let tag = &rest[p + 1..];
        let end = tag.find('>').expect("closed tag");
        let inner = tag[..end].trim_start_matches('/');
        let name: String = inner
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        assert!(
            TAGS.contains(&name.as_str()),
            "{label}: unexpected tag <{inner}>"
        );
        let lower = inner.to_ascii_lowercase();
        assert!(
            !lower.split_whitespace().any(|a| a.starts_with("on")),
            "{label}: handler attribute in <{inner}>"
        );
        for attr in ["href=\"", "src=\""] {
            if let Some(v) = lower.find(attr) {
                let url = &lower[v + attr.len()..];
                for scheme in ["javascript:", "vbscript:", "file:", "data:text"] {
                    assert!(
                        !url.starts_with(scheme),
                        "{label}: dangerous URL in <{inner}>"
                    );
                }
            }
        }
        if name == "input" {
            assert!(
                lower.contains("disabled"),
                "{label}: task checkbox must be disabled"
            );
        }
        rest = &tag[end + 1..];
    }
}

#[test]
fn production_export_is_inert_and_drops_no_text_across_the_corpus() {
    let mut checked = 0;
    for which in ["commonmark", "gfm"] {
        for c in corpus(which) {
            let source = c["markdown"].as_str().unwrap();
            for kind in [DocumentKind::Markdown, DocumentKind::Markright] {
                let label = format!("{which} example {} as {kind:?}", c["example"]);
                let doc = Document::parse(source, kind).unwrap();
                assert_eq!(
                    export_source(&doc),
                    source.as_bytes(),
                    "{label}: source changed"
                );
                let out = export_html(&doc);
                assert_inert(&out.html, &label);
                assert_text_preserved(source, &out.html, &label);
                if kind == DocumentKind::Markdown {
                    assert!(
                        doc.extensions().is_empty() && doc.diagnostics().is_empty(),
                        "{label}: .md reinterpreted"
                    );
                }
                checked += 1;
            }
        }
    }
    assert_eq!(checked, (652 + 24) * 2);
}
