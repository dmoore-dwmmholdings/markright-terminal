//! Shared format-marker vectors, also run by test/core-fixtures.test.mjs
//! against src/format.mjs.
use markright_core::{DocumentKind, detect_profile};

#[test]
fn format_marker_vectors_match_the_javascript_reference() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("../../fixtures/format-markers-0.1.json")).unwrap();
    for c in cases.as_array().unwrap() {
        let source = c["source"].as_str().unwrap();
        let kind = DocumentKind::from_extension(c["extension"].as_str().unwrap());
        let p = detect_profile(source, kind);
        let name = c["name"].as_str().unwrap();
        assert_eq!(
            p.extensions_enabled,
            c["enabled"].as_bool().unwrap(),
            "{name}"
        );
        assert_eq!(p.version, c["version"].as_str(), "{name}");
        assert_eq!(
            p.diagnostics.first().map(|d| d.code),
            c["code"].as_str(),
            "{name}"
        );
        for d in &p.diagnostics {
            assert_eq!(d.span.line, 1, "{name}");
            assert!(
                d.message.contains("Nothing was changed"),
                "{name}: {}",
                d.message
            );
        }
    }
}
