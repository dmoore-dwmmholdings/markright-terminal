//! Authored Markright 0.1 production corpus: the sanitized HTML export,
//! recognized extensions and diagnostic codes for each MRK-R1 category.
//! Regenerate expectations only after review: `MRK_BLESS=1 cargo test --test baseline`.
use markright_core::{Document, DocumentKind, ExtensionKind, export_html, export_source};

const PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fixtures/markright-baseline-0.1.json"
);

fn kind_name(k: &ExtensionKind) -> &'static str {
    match k {
        ExtensionKind::FileCard { .. } => "file-card",
        ExtensionKind::Include { .. } => "include",
        ExtensionKind::Snippet { .. } => "snippet",
        ExtensionKind::Data { .. } => "data",
        ExtensionKind::Table { .. } => "table",
        ExtensionKind::Script { .. } => "script",
    }
}

#[test]
fn production_corpus_matches() {
    let bless = std::env::var_os("MRK_BLESS").is_some();
    let mut cases: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(PATH).unwrap()).unwrap();
    for c in cases.iter_mut() {
        let source = c["markdown"].as_str().unwrap().to_owned();
        let name = c["name"].as_str().unwrap().to_owned();
        let doc = Document::parse(
            &source,
            DocumentKind::from_extension(c["extension"].as_str().unwrap()),
        )
        .unwrap();
        assert_eq!(export_source(&doc), source.as_bytes(), "{name}");
        let out = export_html(&doc);
        let got = serde_json::json!({
            "html": out.html,
            "extensions": doc.extensions().iter().map(|e| kind_name(&e.kind)).collect::<Vec<_>>(),
            "diagnostics": out.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
        });
        for d in &out.diagnostics {
            assert!(
                d.message.len() > 30 && d.message.ends_with('.'),
                "{name}: unreadable diagnostic {d}"
            );
            assert!(
                source.get(d.span.start..d.span.end).is_some(),
                "{name}: bad span"
            );
        }
        for key in ["html", "extensions", "diagnostics"] {
            if bless {
                c[key] = got[key].clone();
            } else {
                assert_eq!(c[key], got[key], "{name}: {key}");
            }
        }
    }
    if bless {
        std::fs::write(PATH, serde_json::to_string_pretty(&cases).unwrap() + "\n").unwrap();
    }
    let categories: std::collections::BTreeSet<_> = cases
        .iter()
        .map(|c| c["category"].as_str().unwrap())
        .collect();
    for required in [
        "headings",
        "paragraphs",
        "emphasis and strong",
        "blockquotes",
        "ordered lists",
        "unordered lists",
        "task lists",
        "links",
        "images",
        "thematic breaks",
        "escapes",
        "autolinks",
        "strikethrough",
        "fenced code",
        "indented code",
        "GFM tables",
        "raw HTML",
        "no reinterpretation",
        "extensions",
        "unknown extensions",
    ] {
        assert!(categories.contains(required), "missing category {required}");
    }
}
