#!/usr/bin/env python3
"""Build and run the separate, invisible AppKit collection checks on macOS."""

from pathlib import Path
import argparse
import os
import platform
import plistlib
import shutil
import subprocess
import sys
import uuid


DIRECTORY = Path(__file__).resolve().parent
ROOT = DIRECTORY.parent.parent
BUILD = ROOT / "spikes" / ".build" / "macos-native-collection-checks"
BRIDGE = ROOT / "bridge" / "apple"
MINIMUM_FREE = 20 * 1024**3
TIMEOUT_SECONDS = 90


def require_headroom():
    if shutil.disk_usage(ROOT).free < MINIMUM_FREE:
        raise RuntimeError("Below 20 GiB free; no further compile or probe process started.")


def core_library():
    """The macOS slice of the Rust core built by bridge/apple/build-core-xcframework.sh."""
    framework = BRIDGE / "build" / "MarkrightCoreFFI.xcframework"
    candidates = sorted(framework.glob("macos-*/libmarkright_core.a"))
    if not candidates:
        raise RuntimeError("Missing the core XCFramework. Run bridge/apple/build-core-xcframework.sh --host-only first "
                           "(see docs/live-preview-validation.md for the toolchain note).")
    return candidates[0]


def build_bridge(target, cache, modules):
    """Compile the Swift bridge (MRK-20) as two static modules, like its SwiftPM package."""
    modules.mkdir(parents=True, exist_ok=True)
    for name in ("MarkrightCore", "MarkrightLivePreview"):
        require_headroom()
        sources = sorted((BRIDGE / "Sources" / name).glob("*.swift"))
        subprocess.run([
            "/usr/bin/xcrun", "swiftc", "-j", "2", "-swift-version", "6", "-warnings-as-errors",
            "-parse-as-library", "-target", target, "-module-cache-path", str(cache),
            "-I", str(BRIDGE / "include"), "-I", str(modules),
            "-module-name", name, "-emit-module", "-emit-module-path", str(modules / (name + ".swiftmodule")),
            "-emit-library", "-static", "-o", str(modules / ("lib" + name + ".a")), *map(str, sources),
        ], cwd=ROOT, check=True, timeout=TIMEOUT_SECONDS)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--preview-snapshots", action="store_true",
                        help="Capture only synthetic offscreen preview views into a fresh owned diagnostic directory.")
    parser.add_argument("--require-rendered-observation", action="store_true",
                        help="Fail when hidden-host semantic AX cannot observe the rendered preview (open gate).")
    arguments = parser.parse_args()
    if sys.platform != "darwin":
        raise RuntimeError("The native collection checks require macOS and the Xcode command line tools.")
    require_headroom()
    contents = BUILD / "NativeCollectionChecks.app" / "Contents"
    executable = contents / "MacOS" / "NativeCollectionChecks"
    cache = BUILD / "ModuleCache"
    executable.parent.mkdir(parents=True, exist_ok=True)
    cache.mkdir(parents=True, exist_ok=True)
    with (contents / "Info.plist").open("wb") as stream:
        plistlib.dump({
            "CFBundleIdentifier": "com.dwmm.markright.spike.native-collection-checks",
            "CFBundleExecutable": "NativeCollectionChecks",
            "CFBundlePackageType": "APPL",
            "LSUIElement": True,
            "UTImportedTypeDeclarations": [{
                "UTTypeIdentifier": "net.daringfireball.markdown",
                "UTTypeDescription": "Markdown source",
                "UTTypeConformsTo": ["public.utf8-plain-text"],
                "UTTypeTagSpecification": {"public.filename-extension": ["md"]},
            }],
            "UTExportedTypeDeclarations": [{
                "UTTypeIdentifier": "com.dwmm.markright.spike.source",
                "UTTypeDescription": "Markright source",
                "UTTypeConformsTo": ["public.plain-text"],
                "UTTypeTagSpecification": {"public.filename-extension": ["mrk"]},
            }],
        }, stream)
    target = f"{platform.machine()}-apple-macos14.0"
    modules = BUILD / "BridgeModules"
    core = core_library()
    build_bridge(target, cache, modules)
    shared = DIRECTORY.parent / "ios-editor" / "Sources"
    sources = [shared / name for name in (
        "CollectionStore.swift", "RecoveryDraft.swift", "DocumentSession.swift",
        "SourceSelection.swift", "EditorModel.swift",
        "CollectionSearch.swift", "CollectionSearchModel.swift", "CollectionSearchPanel.swift",
        "SourceCopyExport.swift", "SourceCopyTransfer.swift", "SourceCopyExporter.swift",
        "MarkdownInsertion.swift", "MarkdownTableInsertion.swift", "TaskMarkerEdit.swift", "SourceLineSelection.swift", "SourceOutline.swift",
        "SourcePreviewProjection.swift", "SourcePreviewPanel.swift", "ConflictResolutionModel.swift",
    )] + [
        DIRECTORY / "Sources" / "MacSourceEditor.swift",
        DIRECTORY / "Sources" / "MacCollectionWorkspace.swift",
        DIRECTORY / "Sources" / "ConflictCompareView.swift",
        DIRECTORY / "NativeCollectionChecks" / "main.swift",
        DIRECTORY / "NativeCollectionChecks" / "SearchChecks.swift",
        DIRECTORY / "NativeCollectionChecks" / "ExportChecks.swift",
        DIRECTORY / "NativeCollectionChecks" / "MarkdownChecks.swift",
        DIRECTORY / "NativeCollectionChecks" / "StructureChecks.swift",
        DIRECTORY / "NativeCollectionChecks" / "ListChecks.swift",
        DIRECTORY / "NativeCollectionChecks" / "TableChecks.swift",
        DIRECTORY / "NativeCollectionChecks" / "TaskMarkerChecks.swift",
        DIRECTORY / "NativeCollectionChecks" / "SourceLineSelectionChecks.swift",
        DIRECTORY / "NativeCollectionChecks" / "OutlineChecks.swift",
        DIRECTORY / "NativeCollectionChecks" / "PreviewChecks.swift",
        DIRECTORY / "NativeCollectionChecks" / "LivePreviewChecks.swift",
        DIRECTORY / "NativeCollectionChecks" / "ConflictChecks.swift",
    ]
    require_headroom()
    subprocess.run([
        "/usr/bin/xcrun", "swiftc", "-j", "2", "-swift-version", "6", "-warnings-as-errors",
        "-parse-as-library", "-target", target, "-module-cache-path", str(cache),
        "-I", str(BRIDGE / "include"), "-I", str(modules), "-L", str(modules),
        "-lMarkrightCore", "-lMarkrightLivePreview", str(core),
        *map(str, sources), "-o", str(executable),
    ], cwd=ROOT, check=True, timeout=TIMEOUT_SECONDS)
    if executable.stat().st_size > 20 * 1024**2:
        raise RuntimeError("Unexpectedly large probe executable; not launched.")
    require_headroom()
    # Run this private executable directly; never open/activate the research app.
    environment = dict(os.environ)
    environment["NSUnbufferedIO"] = "YES"
    environment.pop("MARKRIGHT_PREVIEW_SNAPSHOTS", None)
    environment.pop("MARKRIGHT_PREVIEW_REQUIRE_RENDERED", None)
    if arguments.require_rendered_observation:
        environment["MARKRIGHT_PREVIEW_REQUIRE_RENDERED"] = "1"
    if arguments.preview_snapshots:
        snapshots = BUILD / ("preview-snapshots-" + str(uuid.uuid4()))
        snapshots.mkdir(exist_ok=False)
        environment["MARKRIGHT_PREVIEW_SNAPSHOTS"] = str(snapshots)
        print("Synthetic preview snapshots: " + str(snapshots), flush=True)
    subprocess.run([str(executable)], cwd=ROOT, env=environment, check=True, timeout=TIMEOUT_SECONDS)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        sys.exit(1)
