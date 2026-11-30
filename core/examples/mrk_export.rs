//! Command-line entry point for static export and bundles (MRK-17).
//!
//! ```text
//! cargo run --example mrk_export -- export <collection> <root.mrk> <out-dir> [--include-external]
//! cargo run --example mrk_export -- bundle <collection> <out.mrkbundle> <root.mrk>... [--include-external]
//! cargo run --example mrk_export -- verify <bundle>
//! cargo run --example mrk_export -- import <bundle> <new-folder>
//! ```
//!
//! `export` writes `<stem>.md` and `<stem>.html` into `out-dir` (which must
//! not exist yet). Scripts are not run, so computed output is labeled
//! `missing`; an app passes its runtime's frozen results through the API.

use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use markright_core::storage::{
    BundleLimits, BundleOptions, Collection, ExportOptions, ExternalGrants, FrozenResults, RealFs,
    import_bundle, read_bundle,
};

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  mrk_export export <collection> <root> <out-dir> [--include-external]\n  \
         mrk_export bundle <collection> <out-file> <root>... [--include-external]\n  \
         mrk_export verify <bundle>\n  mrk_export import <bundle> <new-folder>"
    );
    ExitCode::from(2)
}

fn options(include_external: bool) -> ExportOptions {
    ExportOptions {
        bundle: BundleOptions { include_external },
        ..ExportOptions::default()
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let include_external = args.iter().any(|a| a == "--include-external");
    let args: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| *a != "--include-external")
        .collect();
    let s = |e: &dyn std::fmt::Display| e.to_string();
    match args.as_slice() {
        ["export", collection, root, out] => {
            let c = Collection::open(Arc::new(RealFs), Path::new(collection))
                .map_err(|e| e.message())?;
            let grants = ExternalGrants::new();
            let index = c.reference_index(&grants).map_err(|e| e.message())?;
            let text = c.read_document(root).map_err(|e| e.message())?;
            let text = String::from_utf8(text).map_err(|_| format!("{root} is not UTF-8"))?;
            let e = c
                .export_static(
                    &index,
                    &grants,
                    root,
                    &text,
                    &FrozenResults::new(),
                    options(include_external),
                )
                .map_err(|e| format!("{e:?}"))?;
            std::fs::create_dir(out).map_err(|e| s(&e))?;
            let stem = root.rsplit('/').next().unwrap_or(root);
            let stem = stem.rsplit_once('.').map_or(stem, |(a, _)| a);
            std::fs::write(Path::new(out).join(format!("{stem}.md")), &e.markdown)
                .map_err(|e| s(&e))?;
            std::fs::write(Path::new(out).join(format!("{stem}.html")), &e.html)
                .map_err(|e| s(&e))?;
            println!(
                "exported {root}: {} inclusions, {} embedded images, {} scripts, {} notes",
                e.composition.inclusions.len().saturating_sub(1),
                e.embedded.len(),
                e.computed.len(),
                e.notes.len()
            );
            for n in &e.notes {
                println!("  note {}: {} ({})", n.code, n.target, n.message);
            }
            Ok(())
        }
        ["bundle", collection, out, roots @ ..] if !roots.is_empty() => {
            let c = Collection::open(Arc::new(RealFs), Path::new(collection))
                .map_err(|e| e.message())?;
            let grants = ExternalGrants::new();
            let index = c.reference_index(&grants).map_err(|e| e.message())?;
            let file = File::create_new(out).map_err(|e| s(&e))?;
            let mut w = BufWriter::new(file);
            let m = c
                .export_bundle(
                    &index,
                    &grants,
                    roots,
                    &FrozenResults::new(),
                    options(include_external),
                    BundleLimits::default(),
                    &mut w,
                )
                .map_err(|e| s(&e))?;
            w.flush().map_err(|e| s(&e))?;
            println!(
                "bundled {} files ({} external targets left out, {} broken references)",
                m.files.len(),
                m.excluded_external.len(),
                m.broken.len()
            );
            Ok(())
        }
        ["verify", bundle] => {
            let mut r = BufReader::new(File::open(bundle).map_err(|e| s(&e))?);
            let b = read_bundle(&mut r, BundleLimits::default()).map_err(|e| s(&e))?;
            println!(
                "ok: {} files, roots {:?}",
                b.manifest.files.len(),
                b.manifest.roots
            );
            Ok(())
        }
        ["import", bundle, dest] => {
            let mut r = BufReader::new(File::open(bundle).map_err(|e| s(&e))?);
            let b = import_bundle(&RealFs, &mut r, Path::new(dest), BundleLimits::default())
                .map_err(|e| s(&e))?;
            println!("imported {} files into {dest}", b.manifest.files.len());
            Ok(())
        }
        _ => Err(String::new()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.is_empty() => usage(),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
