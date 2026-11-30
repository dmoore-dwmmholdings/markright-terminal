//! MRK-16 / MRK-R4: structured document data. Named JSON and typed table
//! blocks, typed validation errors with source locations, the read-only
//! document API, limits, and prose independence.
//!
//! The shared corpus is `fixtures/data-blocks-0.1.json`. Regenerate its
//! expectations only after review: `MRK_BLESS=1 cargo test --test data`.
use markright_core::{
    Cell, ColumnType, DataErrorKind, DataLimits, DataLookupError, DataValue, Document,
    DocumentKind, ExtensionKind, JsonValue, MAX_SAFE_INTEGER, ParseOptions, export_html,
    export_source,
};
use serde_json::{Value, json};

const PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fixtures/data-blocks-0.1.json"
);

fn mrk(s: &str) -> Document {
    Document::parse(s, DocumentKind::Markright).unwrap()
}

fn with_limits(s: &str, data: DataLimits) -> Document {
    let options = ParseOptions {
        data,
        ..ParseOptions::default()
    };
    Document::parse_cancellable(s, DocumentKind::Markright, options, &|| false).unwrap()
}

fn json_value(v: &JsonValue) -> Value {
    match v {
        JsonValue::Null => Value::Null,
        JsonValue::Bool(b) => json!(b),
        JsonValue::Number(n) => serde_json::from_str(n.as_str()).unwrap(),
        JsonValue::String(s) => json!(s),
        JsonValue::Array(a) => Value::Array(a.iter().map(json_value).collect()),
        JsonValue::Object(m) => {
            Value::Object(m.iter().map(|(k, v)| (k.clone(), json_value(v))).collect())
        }
    }
}

fn cell_value(c: &Cell) -> Value {
    match c {
        Cell::String(s) => json!(s),
        Cell::Integer(n) => json!(n),
        Cell::Decimal(d) => json!({ "decimal": d }),
        Cell::Boolean(b) => json!(b),
    }
}

#[test]
fn shared_corpus_matches() {
    let bless = std::env::var_os("MRK_BLESS").is_some();
    let mut cases: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(PATH).unwrap()).unwrap();
    assert!(cases.len() >= 30);
    for c in cases.iter_mut() {
        let name = c["name"].as_str().unwrap().to_owned();
        let source = c["markdown"].as_str().unwrap().to_owned();
        let kind = DocumentKind::from_extension(c["extension"].as_str().unwrap());
        let doc = Document::parse(&source, kind).unwrap();
        assert_eq!(
            export_source(&doc),
            source.as_bytes(),
            "{name}: source kept"
        );
        let mut data = vec![];
        for b in doc.data_blocks() {
            let v = match &b.value {
                DataValue::Json(v) => json!({ "id": b.id, "json": json_value(v) }),
                DataValue::Table(t) => json!({
                    "id": b.id,
                    "columns": t.columns().iter().map(|c| format!("{}:{}", c.name, c.ty.name())).collect::<Vec<_>>(),
                    "rows": t.rows().iter().map(|r| r.iter().map(cell_value).collect::<Vec<_>>()).collect::<Vec<_>>(),
                }),
            };
            assert!(
                b.span.start < b.content.start && b.content.end < b.span.end,
                "{name}: body inside the fence"
            );
            data.push(v);
        }
        let errors: Vec<Value> = doc
            .data_errors()
            .iter()
            .map(|e| {
                json!({
                    "code": e.code(),
                    "block": e.block_id,
                    "line": e.span.line,
                    "text": &source[e.span.start..e.span.end],
                })
            })
            .collect();
        let got = json!({
            "data": data,
            "errors": errors,
            "diagnostics": doc.diagnostics().iter().map(|d| d.code).collect::<Vec<_>>(),
        });
        for d in doc.diagnostics() {
            assert!(
                d.message.len() > 30 && d.message.ends_with('.'),
                "{name}: unreadable diagnostic {d}"
            );
        }
        if kind == DocumentKind::Markdown {
            assert!(
                doc.data_blocks().is_empty() && doc.data_errors().is_empty(),
                "{name}"
            );
        }
        for key in ["data", "errors", "diagnostics"] {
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
}

const SAMPLE: &str = "# Report\n\nSee the numbers below.\n\n\
```markright-data id=\"config\"\n{\"width\": 64, \"ratio\": 1.50, \"tags\": [\"a\"]}\n```\n\n\
```markright-table id=\"sales\" columns=\"region:string,units:integer,total:decimal,final:boolean\"\n\
| region | units | total | final |\n|---|---:|---:|:-:|\n| North | 12 | 1200.00 | true |\n| South | 3 | 45.10 | false |\n```\n\n\
```markright-js id=\"chart\" inputs=\"config,sales\"\nreturn 1;\n```\n";

#[test]
fn api_returns_named_json_and_typed_table() {
    let doc = mrk(SAMPLE);
    assert!(doc.data_errors().is_empty(), "{:?}", doc.data_errors());
    let config = doc.json("config").unwrap();
    assert_eq!(config.get("width").and_then(JsonValue::as_i64), Some(64));
    let JsonValue::Number(ratio) = config.get("ratio").unwrap() else {
        panic!("number")
    };
    assert_eq!(ratio.as_str(), "1.50", "exact token kept");
    assert_eq!(ratio.as_i64(), None);
    assert_eq!(ratio.as_f64(), 1.5);
    assert_eq!(
        config
            .get("tags")
            .and_then(|t| t.index(0))
            .and_then(JsonValue::as_str),
        Some("a")
    );

    let sales = doc.table("sales").unwrap();
    let types: Vec<_> = sales.columns().iter().map(|c| c.ty).collect();
    assert_eq!(
        types,
        [
            ColumnType::String,
            ColumnType::Integer,
            ColumnType::Decimal,
            ColumnType::Boolean
        ]
    );
    assert_eq!(sales.rows().len(), 2);
    assert_eq!(sales.cell(0, "region"), Some(&Cell::String("North".into())));
    assert_eq!(sales.cell(1, "units"), Some(&Cell::Integer(3)));
    assert_eq!(
        sales.cell(0, "total"),
        Some(&Cell::Decimal("1200.00".into()))
    );
    assert_eq!(sales.cell(1, "final"), Some(&Cell::Boolean(false)));
    assert_eq!(sales.cell(2, "region"), None);
    assert_eq!(sales.cell(0, "nope"), None);

    // The script's declared inputs resolve through the same API.
    let script = doc
        .extensions()
        .iter()
        .find_map(|e| match &e.kind {
            ExtensionKind::Script { inputs, .. } => Some(inputs.clone()),
            _ => None,
        })
        .unwrap();
    for input in &script {
        assert!(doc.data(input).is_ok(), "{input}");
    }
}

#[test]
fn api_lookup_errors_are_typed() {
    let doc = mrk(SAMPLE);
    assert_eq!(
        doc.json("missing"),
        Err(DataLookupError::NotFound {
            id: "missing".into()
        })
    );
    assert_eq!(
        doc.json("chart"),
        Err(DataLookupError::NotData { id: "chart".into() })
    );
    assert!(matches!(
        doc.table("config"),
        Err(DataLookupError::WrongType {
            expected: "typed table",
            ..
        })
    ));
    assert!(matches!(
        doc.json("sales"),
        Err(DataLookupError::WrongType {
            expected: "JSON block",
            ..
        })
    ));

    let md = Document::parse(SAMPLE, DocumentKind::Markdown).unwrap();
    assert_eq!(md.json("config"), Err(DataLookupError::ExtensionsOff));
    assert!(md.data_blocks().is_empty());

    let bad = mrk("```markright-data id=\"a\"\n{\"k\": 1,}\n```\n");
    let Err(DataLookupError::Invalid { id, errors }) = bad.json("a") else {
        panic!("invalid")
    };
    assert_eq!(id, "a");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].code(), "data-invalid-json");
    assert_eq!(errors[0].span.line, 2);

    let dup = mrk("```markright-data id=\"a\"\n1\n```\n\n```markright-data id=\"a\"\n1\n```\n");
    let Err(DataLookupError::Duplicate { spans, .. }) = dup.json("a") else {
        panic!("duplicate")
    };
    assert_eq!(spans.iter().map(|s| s.line).collect::<Vec<_>>(), [1, 5]);
    // Both copies are valid JSON, but the duplicate id is never resolved.
    assert_eq!(dup.data_blocks().len(), 2);
    assert!(dup.diagnostics().iter().any(|d| d.code == "duplicate-id"));
}

#[test]
fn ids_are_stable_when_prose_changes() {
    let a = mrk(SAMPLE);
    let edited = SAMPLE.replace(
        "See the numbers below.",
        "Some **new** prose\n\nwith an extra paragraph, \u{1F600}.",
    );
    let b = mrk(&edited);
    let ids = |d: &Document| {
        d.data_blocks()
            .iter()
            .map(|b| b.id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&a), ["config", "sales"]);
    assert_eq!(ids(&a), ids(&b));
    assert_eq!(a.json("config"), b.json("config"));
    assert_eq!(a.table("sales"), b.table("sales"));
    assert_ne!(
        a.data("config").unwrap().span,
        b.data("config").unwrap().span
    );
}

/// Remove `<pre>...</pre>` blocks (data blocks render as code blocks).
fn prose(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(i) = rest.find("<pre>") {
        out.push_str(&rest[..i]);
        let j = rest[i..].find("</pre>\n").unwrap() + i + 7;
        rest = &rest[j..];
    }
    out + rest
}

#[test]
fn prose_renders_independently_of_data() {
    let valid = mrk(SAMPLE);
    let broken_src = SAMPLE
        .replace("\"width\": 64", "\"width\": 64,,")
        .replace("| South | 3 |", "| South | three |");
    let broken = mrk(&broken_src);
    assert!(broken.data("config").is_err() && broken.data("sales").is_err());
    let (hv, hb) = (export_html(&valid).html, export_html(&broken).html);
    assert_eq!(
        prose(&hv),
        prose(&hb),
        "prose does not change with data validity"
    );
    assert!(hv.contains("<h1>Report</h1>") && hv.contains("<p>See the numbers below.</p>"));
    // Rendering a .mrk with data blocks is the same as rendering it as .md:
    // data blocks stay visible code, and validation adds no markup.
    let md = Document::parse(SAMPLE, DocumentKind::Markdown).unwrap();
    assert_eq!(hv, export_html(&md).html);
    let without = mrk("# Report\n\nSee the numbers below.\n");
    assert_eq!(prose(&hv), export_html(&without).html);
    // The data API never reads the HTML: it works without any export.
    assert!(mrk(SAMPLE).json("config").is_ok());
}

#[test]
fn errors_have_source_locations_in_bytes_and_utf16() {
    let src = "\u{1F600}\n\n```markright-data id=\"e\"\n[\"\u{e9}\", nope]\n```\n";
    let doc = mrk(src);
    let e = &doc.data_errors()[0];
    assert_eq!(e.code(), "data-invalid-json");
    assert_eq!(e.block_id, "e");
    assert_eq!(e.span.line, 4);
    assert_eq!(&src[e.span.start..e.span.end], "n");
    let utf16: Vec<u16> = src.encode_utf16().collect();
    assert_eq!(
        String::from_utf16(&utf16[e.span.utf16_start..e.span.utf16_end]).unwrap(),
        "n"
    );
    let d = doc
        .diagnostics()
        .iter()
        .find(|d| d.code == "data-invalid-json")
        .unwrap();
    assert_eq!(d.span, e.span);
    assert!(
        d.to_string()
            .starts_with("line 4: error [data-invalid-json]")
    );
}

#[test]
fn default_limits_are_the_documented_ones() {
    let l = DataLimits::default();
    assert_eq!(l.max_block_bytes, 1_048_576);
    assert_eq!(l.max_document_bytes, 8_388_608);
    assert_eq!(l.max_blocks, 256);
    assert_eq!(l.max_json_depth, 64);
    assert_eq!(l.max_table_rows, 10_000);
    assert_eq!(l.max_table_columns, 64);
    assert_eq!(l.max_errors_per_block, 32);
    assert_eq!(MAX_SAFE_INTEGER, (1i64 << 53) - 1);
    let doc = include_str!("../../docs/markright-format-0.1.md");
    for n in ["1 MiB", "8 MiB", "256", "64", "10 000", "32", "2^53 - 1"] {
        assert!(doc.contains(n), "format doc states the limit {n}");
    }
}

fn nested(depth: usize) -> String {
    format!("{}1{}", "[".repeat(depth), "]".repeat(depth))
}

#[test]
fn oversized_data_is_rejected_not_truncated() {
    let block = |id: &str, body: &str| format!("```markright-data id=\"{id}\"\n{body}\n```\n\n");
    // Depth: the default limit is exact.
    let ok = mrk(&block("d", &nested(64)));
    assert!(ok.json("d").is_ok());
    let deep = mrk(&block("d", &nested(65)));
    assert_eq!(
        deep.data_errors()[0].kind,
        DataErrorKind::TooDeep { limit: 64 }
    );

    let small = DataLimits {
        max_block_bytes: 16,
        max_document_bytes: 24,
        max_blocks: 3,
        ..DataLimits::default()
    };
    let big = with_limits(&block("a", "\"0123456789abcdef\""), small);
    assert_eq!(
        big.data_errors()[0].kind,
        DataErrorKind::BlockTooLarge {
            bytes: 19,
            limit: 16
        }
    );
    assert_eq!(big.data_errors()[0].span.line, 1);
    assert!(big.source().contains("0123456789abcdef"), "source kept");

    let src = [
        block("a", "[1,2,3,4,5,6]"),
        block("b", "[1,2,3,4,5,6]"),
        block("c", "1"),
    ]
    .concat();
    let total = with_limits(&src, small);
    assert!(total.json("a").is_ok());
    assert_eq!(
        total
            .data_errors()
            .iter()
            .map(|e| (e.block_id.as_str(), e.code()))
            .collect::<Vec<_>>(),
        [
            ("b", "data-document-too-large"),
            ("c", "data-document-too-large")
        ]
    );

    let src = ["a", "b", "c", "d"].map(|id| block(id, "1")).concat();
    let many = with_limits(&src, small);
    assert_eq!(many.data_blocks().len(), 3);
    assert_eq!(
        many.data_errors()[0].kind,
        DataErrorKind::TooManyBlocks { limit: 3 }
    );
    assert_eq!(many.data_errors()[0].block_id, "d");

    let rows = with_limits(
        "```markright-table id=\"t\" columns=\"a:integer\"\n| a |\n|---|\n| 1 |\n| 2 |\n| 3 |\n```\n",
        DataLimits {
            max_table_rows: 2,
            ..DataLimits::default()
        },
    );
    assert_eq!(
        rows.data_errors()[0].kind,
        DataErrorKind::TooManyRows { limit: 2 }
    );
    assert_eq!(rows.data_errors()[0].span.line, 6);

    let cols = with_limits(
        "```markright-table id=\"t\" columns=\"a:integer,b:integer,c:integer\"\n| a | b | c |\n|---|---|---|\n```\n",
        DataLimits {
            max_table_columns: 2,
            ..DataLimits::default()
        },
    );
    assert_eq!(
        cols.data_errors()[0].kind,
        DataErrorKind::TooManyColumns {
            columns: 3,
            limit: 2
        }
    );

    // Error count per block is capped.
    let mut t = String::from("```markright-table id=\"t\" columns=\"a:integer\"\n| a |\n|---|\n");
    for _ in 0..100 {
        t.push_str("| x |\n");
    }
    t.push_str("```\n");
    assert_eq!(mrk(&t).data_errors().len(), 32);
}

#[test]
fn calculator_fixture_data_is_readable() {
    let src = include_str!("../../fixtures/calculator.mrk");
    let doc = mrk(src);
    let register = doc.json("register").unwrap();
    assert_eq!(register.get("width").and_then(JsonValue::as_i64), Some(64));
    let JsonValue::Array(fields) = register.get("fields").unwrap() else {
        panic!("array")
    };
    assert_eq!(fields.len(), 2);
}
