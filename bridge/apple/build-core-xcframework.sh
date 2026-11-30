#!/bin/sh
# Build the Markright core static library for macOS (arm64, x86_64), iOS and
# the iOS Simulator, and wrap it with the C header in an XCFramework that
# Package.swift links as a binary target (ADR 0006 decision 3).
#
# Usage (from any directory): bridge/apple/build-core-xcframework.sh [--host-only]
#   --host-only  build only the macOS slice for this Mac's architecture.
# Set CARGO_TARGET_DIR to a temporary directory to keep build output off the
# repository volume. Set CARGO to a cargo whose toolchain has the four Apple
# targets (for example CARGO="rustup run stable cargo" when another cargo is
# first on PATH; also set RUSTC to that toolchain's rustc). No tools or targets are installed by this script.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
out="$here/build"
target_dir=${CARGO_TARGET_DIR:-"$root/core/target"}
export CARGO_TARGET_DIR="$target_dir"
export MACOSX_DEPLOYMENT_TARGET=14.0
export IPHONEOS_DEPLOYMENT_TARGET=26.0

host_only=0
[ "${1:-}" = "--host-only" ] && host_only=1

build() {
    ${CARGO:-cargo} build --locked --release --manifest-path "$root/core/Cargo.toml" --target "$1" --lib
}

lib() { echo "$target_dir/$1/release/libmarkright_core.a"; }

rm -rf "$out"
mkdir -p "$out/macos"
if [ "$host_only" = 1 ]; then
    host=$(uname -m | sed 's/arm64/aarch64/')-apple-darwin
    build "$host"
    cp "$(lib "$host")" "$out/macos/libmarkright_core.a"
    set -- -library "$out/macos/libmarkright_core.a" -headers "$here/include"
else
    for t in aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim; do
        build "$t"
    done
    lipo -create "$(lib aarch64-apple-darwin)" "$(lib x86_64-apple-darwin)" -output "$out/macos/libmarkright_core.a"
    set -- -library "$out/macos/libmarkright_core.a" -headers "$here/include" \
        -library "$(lib aarch64-apple-ios)" -headers "$here/include" \
        -library "$(lib aarch64-apple-ios-sim)" -headers "$here/include"
fi
xcodebuild -create-xcframework "$@" -output "$out/MarkrightCoreFFI.xcframework" >/dev/null
echo "Built $out/MarkrightCoreFFI.xcframework"
