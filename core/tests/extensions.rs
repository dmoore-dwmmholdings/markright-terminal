//! MRK-R1.AC2 and the format 0.1 source rules: unknown or invalid
//! extensions keep their source and get a readable diagnostic, `.md` is
//! never reinterpreted, and import/export never silently drops text.
use markright_core::*;

fn mrk(s: &str) -> Document {
    Document::parse(s, DocumentKind::Markright).unwrap()
}
fn codes(d: &Document) -> Vec<&'static str> {
    d.diagnostics().iter().map(|d| d.code).collect()
}

#[test]
fn unknown_extensions_keep_source_and_explain_themselves() {
    let s = "Intro\n\n::chart{src=\"x.csv\"}\n\nA :badge[New]{c=\"r\"} b\n\n```markright-sql\nselect 1\n```\n";
    let doc = mrk(s);
    assert_eq!(codes(&doc), ["unknown-extension"; 3]);
    let lines: Vec<_> = doc.diagnostics().iter().map(|d| d.span.line).collect();
    assert_eq!(lines, [3, 5, 7]);
    let d = &doc.diagnostics()[0];
    assert_eq!(&s[d.span.start..d.span.end], "::chart{src=\"x.csv\"}");
    assert_eq!(
        d.to_string(),
        "line 3: warning [unknown-extension]: `::chart` is not a Markright 0.1 directive. The line is kept \
         as ordinary text. Markright 0.1 defines `::include` and `:::snippet`."
    );
    assert_eq!(
        &s[doc.diagnostics()[1].span.start..doc.diagnostics()[1].span.end],
        ":badge[New]{c=\"r\"}"
    );
    let html = export_html(&doc).html;
    for text in [
        "::chart{src=&quot;x.csv&quot;}",
        ":badge[New]{c=&quot;r&quot;}",
        "select 1",
    ] {
        assert!(html.contains(text), "{text} missing from export");
    }
    assert_eq!(doc.source(), s);
}

#[test]
fn markdown_files_are_never_reinterpreted() {
    let s = "<!-- markright: 0.1 -->\n::include{src=\"a\"}\n:file[B]{src=\"b\"}\n::nope\n\n```markright-js id=\"x\"\n1\n```\n";
    let md = Document::parse(s, DocumentKind::Markdown).unwrap();
    assert!(md.extensions().is_empty());
    assert!(md.diagnostics().is_empty());
    assert!(!md.profile().extensions_enabled);
    let as_mrk = mrk(s);
    assert_eq!(as_mrk.extensions().len(), 3);
    // Same CommonMark/GFM tree, so the same HTML: extensions are not rendered yet.
    assert_eq!(export_html(&md).html, export_html(&as_mrk).html);
}

#[test]
fn recognized_extensions_keep_exact_source_values() {
    let s = "\u{FEFF}::include{src=\"./a*b*.mrk\" headingOffset=\"2\"}\r\nSee :file[Board]{src=\"./a}b.pdf\"} now.\r\n";
    let doc = mrk(s);
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());
    let e = doc.extensions();
    assert_eq!(
        e[0].kind,
        ExtensionKind::Include {
            src: "./a*b*.mrk".into(),
            heading_offset: 2
        }
    );
    assert_eq!(
        e[0].span.start, 3,
        "BOM is excluded from the directive span"
    );
    assert_eq!(e[0].span.utf16_start, 1);
    assert_eq!(
        e[1].kind,
        ExtensionKind::FileCard {
            label: "Board".into(),
            src: "./a}b.pdf".into(),
            display: None
        }
    );
    assert_eq!(
        &s[e[1].span.start..e[1].span.end],
        ":file[Board]{src=\"./a}b.pdf\"}"
    );
    assert_eq!(e[1].span.line, 2);
}

#[test]
fn file_card_label_is_not_stolen_by_a_reference_definition() {
    let doc = mrk(":file[Board]{src=\"b.pdf\"}\n\n[Board]: https://example.com\n");
    assert_eq!(doc.extensions().len(), 1, "{:?}", doc.diagnostics());
    // ...but a card inside a link, code span or raw HTML is ordinary source.
    let doc = mrk(
        "[x :file[B]{src=\"b\"}](u) `:file[C]{src=\"c\"}` <span title=':file[D]{src=\"d\"}'>\n",
    );
    assert!(doc.extensions().is_empty());
    let doc = mrk("\\:file[B]{src=\"b\"} \\\\:file[C]{src=\"c\"}\n");
    assert_eq!(
        doc.extensions().len(),
        1,
        "odd backslashes escape, even do not"
    );
}

#[test]
fn directives_only_at_column_zero_outside_code_and_containers() {
    let s = "  ::include{src=\"a\"}\n\n- ::include{src=\"b\"}\n\n> ::include{src=\"c\"}\n\n```\n::include{src=\"d\"}\n```\n\n`x\n::include{src=\"e\"}` y\n";
    let doc = mrk(s);
    assert!(doc.extensions().is_empty(), "{:?}", doc.extensions());
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());
}

#[test]
fn invalid_and_unterminated_constructs_stay_inert() {
    let cases = [
        (
            "::include{src=\"a\" headingOffset=\"6\"}\n",
            "invalid-include",
        ),
        (
            "::include{headingOffset=\"1\" src=\"a\"}\n",
            "invalid-include",
        ),
        ("::include{src=\"\"}\n", "invalid-include"),
        (":file[]{src=\"a\"}\n", "invalid-file-card"),
        (":file[A]{src=\"a\" display=\"big\"}\n", "invalid-file-card"),
        (":file[A]{src=\"a\"\n", "invalid-file-card"),
        (":::snippet{id=\"1a\"}\nbody\n", "invalid-snippet"),
        (":::snippet{id=\"a\"}\nbody\n", "unclosed-snippet"),
        (":::\n", "stray-snippet-close"),
        (
            "```markright-data id=\"a\" inputs=\"b\"\n{}\n```\n",
            "invalid-fence-attributes",
        ),
        (
            "```markright-js id=\"a\" inputs=\"b, c\"\n1\n```\n",
            "invalid-fence-attributes",
        ),
        (
            "```markright-js id=\"a\"\nnever closed\n",
            "unclosed-extension-fence",
        ),
        (
            "- x\n\n  ```markright-data id=\"a\"\n  {}\n  ```\n",
            "extension-in-container",
        ),
    ];
    for (s, code) in cases {
        let doc = mrk(s);
        assert_eq!(codes(&doc), [code], "{s:?}");
        assert!(doc.extensions().is_empty(), "{s:?}");
        let html = export_html(&doc).html;
        let first = s.lines().next().unwrap().replace('"', "&quot;");
        for token in first.trim_start_matches(['`', ' ', '-']).split(' ') {
            assert!(html.contains(token), "{s:?}: {token} missing from {html}");
        }
    }
}

#[test]
fn duplicate_and_nested_definitions_never_shadow() {
    let doc = mrk("```markright-data id=\"a\"\n1\n```\n\n:::snippet{id=\"a\"}\nx\n:::\n");
    assert_eq!(codes(&doc), ["duplicate-id"]);
    assert_eq!(doc.extensions().len(), 2);
    assert!(doc.definition("a").is_none());
    let doc = mrk(":::snippet{id=\"outer\"}\n\n:::snippet{id=\"inner\"}\n\n:::\n");
    assert_eq!(codes(&doc), ["nested-snippet"]);
    assert!(doc.definition("outer").is_none() && doc.extensions().is_empty());
    let doc = mrk(":::snippet{id=\"s\"}\nA\n\n```\n:::\n```\nB\n:::\n");
    let Some(Extension {
        kind: ExtensionKind::Snippet { content, .. },
        ..
    }) = doc.definition("s")
    else {
        panic!("{:?}", doc.diagnostics())
    };
    assert_eq!(
        &doc.source()[content.0..content.1],
        "A\n\n```\n:::\n```\nB\n",
        "fenced ::: does not close"
    );
}

#[test]
fn bad_marker_disables_extensions_but_keeps_everything() {
    let s = "<!-- markright: 0.2 -->\n::include{src=\"x\"}\n";
    let doc = mrk(s);
    assert_eq!(codes(&doc), ["unsupported-format-version"]);
    assert!(doc.extensions().is_empty());
    assert_eq!(export_source(&doc), s.as_bytes());
}

#[test]
fn import_and_export_are_lossless() {
    for s in [
        "\u{FEFF}a\r\nb\rc\n",
        "no newline",
        "",
        "mixed\n\r\n\r",
        "nul\0byte",
        "  \t\n",
    ] {
        for kind in [DocumentKind::Markdown, DocumentKind::Markright] {
            let doc = import_bytes(s.as_bytes(), kind, ParseOptions::default()).unwrap();
            assert_eq!(export_source(&doc), s.as_bytes());
        }
    }
    let bad = b"ok \xFF\xFE text";
    assert_eq!(
        import_bytes(bad, DocumentKind::Markdown, ParseOptions::default()).unwrap_err(),
        ImportError::InvalidUtf8 { offset: 3 }
    );
    let limit = ParseOptions {
        max_bytes: 4,
        ..ParseOptions::default()
    };
    let err = import_bytes(b"12345", DocumentKind::Markright, limit).unwrap_err();
    assert_eq!(
        err,
        ImportError::Parse(ParseError::TooLarge { bytes: 5, limit: 4 })
    );
    assert!(err.to_string().contains("nothing was changed or cut"));
}

#[test]
fn html_export_reports_every_change_it_makes() {
    let doc = Document::parse(
        "[a](javascript:x()) <b>t</b> n\0l\n\n<script>x</script>\n",
        DocumentKind::Markdown,
    )
    .unwrap();
    let out = export_html(&doc);
    assert!(
        !out.html.contains("<script")
            && !out.html.contains("<b>")
            && !out.html.contains("javascript:")
    );
    assert!(
        out.html.contains("&lt;script&gt;x&lt;/script&gt;")
            && out.html.contains("&lt;b&gt;t&lt;/b&gt;")
    );
    let codes: Vec<_> = out.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(
        codes,
        [
            "unsafe-url-removed",
            "raw-html-escaped",
            "raw-html-escaped",
            "nul-replaced",
            "raw-html-escaped"
        ]
    );
}

#[test]
fn parsing_can_be_cancelled_without_partial_results() {
    let r = Document::parse_cancellable(
        "# a\n\nb\n",
        DocumentKind::Markright,
        ParseOptions::default(),
        &|| true,
    );
    assert_eq!(r.unwrap_err(), ParseError::Cancelled);
}
