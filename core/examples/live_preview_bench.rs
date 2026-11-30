//! Live-preview timing on a large generated fixture (MRK-69).
//!
//! Run: `cargo run --release --example live_preview_bench -- [kib]`
//! It prints the mean time of one projection request while typing in the
//! middle of the document, without and with a session, and how much of the
//! document the session asks the host to restyle.

use markright_core::{DocumentKind, EditHint, Mode, PreviewOptions, PreviewSession, live_preview};
use std::time::Instant;

/// One section mixes every construct the projection handles, plus
/// non-ASCII text so UTF-16 offsets differ from byte offsets.
fn section(i: usize) -> String {
    format!(
        "## Section {i} — café ☕\n\n\
         A paragraph with *emphasis*, **strong**, ~~struck~~, `code`, \
         [link](./notes-{i}.md) and ![alt](./fig-{i}.png). Ünïcödé 😀 text.\n\
         Second line with __more__ and a <span>tag</span>.\n\n\
         > Quoted **content** {i}.\n\n\
         - [x] Done\n- [ ] Pending *{i}*\n\n\
         | Register | Width |\n| :--- | ---: |\n| CONTROL{i} | 64 |\n\n\
         ```rust\nfn f{i}() {{ let x = \"**not bold**\"; }}\n```\n\n\
         ::include{{src=\"part-{i}.mrk\"}}\n\n---\n\n"
    )
}

pub fn fixture(kib: usize) -> String {
    let mut s = String::from("# Large fixture\n\n");
    let mut i = 0;
    while s.len() < kib * 1024 {
        s.push_str(&section(i));
        i += 1;
    }
    s
}

fn main() {
    let kib: usize = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(256);
    let mut source = fixture(kib);
    let options = PreviewOptions {
        mode: Mode::Live,
        ..PreviewOptions::default()
    };
    // Caret in the middle paragraph, then type ten characters there.
    let mid = source[..source.len() / 2]
        .rfind("A paragraph")
        .expect("paragraph")
        + 2;
    let runs = 10;
    let base = source.clone();
    let mut total = 0.0;
    let mut decorations = 0;
    for k in 0..runs {
        source.insert(mid + k, 'x');
        let caret = source[..mid + k + 1].encode_utf16().count();
        let t = Instant::now();
        let p = live_preview(
            &source,
            DocumentKind::Markright,
            (caret, caret),
            options,
            &|| false,
        )
        .expect("preview");
        total += t.elapsed().as_secs_f64();
        decorations = p.decorations.len();
    }
    println!(
        "stateless live_preview: {} KiB, {} decorations, mean {:.2} ms per request",
        source.len() / 1024,
        decorations,
        total / runs as f64 * 1000.0
    );

    let mut source = base;
    let mut session = PreviewSession::new();
    let first = source[..mid].encode_utf16().count();
    session
        .update(
            &source,
            DocumentKind::Markright,
            (first, first),
            options,
            None,
            &|| false,
        )
        .expect("first update");
    let (mut total, mut restyled, mut changed) = (0.0, 0, 0);
    let len16 = |s: &str| s.encode_utf16().count();
    for k in 0..runs {
        source.insert(mid + k, 'x');
        let caret = source[..mid + k + 1].encode_utf16().count();
        let hint = EditHint {
            start: caret - 1,
            end: caret,
        };
        let t = Instant::now();
        let (_, r) = session
            .update(
                &source,
                DocumentKind::Markright,
                (caret, caret),
                options,
                Some(hint),
                &|| false,
            )
            .expect("update");
        total += t.elapsed().as_secs_f64();
        restyled += r.ranges.iter().map(|r| r.1 - r.0).sum::<usize>();
        changed += r.changed.len();
    }
    println!(
        "session update: mean {:.2} ms per request; restyles {} of {} UTF-16 units and {} of {} decorations per key",
        total / runs as f64 * 1000.0,
        restyled / runs,
        len16(&source),
        changed / runs,
        decorations
    );
}
