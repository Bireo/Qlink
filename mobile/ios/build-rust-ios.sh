#!/usr/bin/env bash
# Compiles Rust `qlink-mobile-ffi` into an Apple XCFramework for iOS device + simulator
# Prerequisites (on macOS with Xcode):
#   rustup target add aarch64-apple-ios aarch64-apple-ios-sim
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
HDR_DIR="$ROOT/mobile/ios/QlinkCore"
OUT_XC="$ROOT/mobile/ios/QlinkCore.xcframework"
mkdir -p "$HDR_DIR"
cp "$ROOT/crates/qlink-mobile-ffi/include/qlink_mobile.h" "$HDR_DIR/qlink_mobile.h"

cd "$ROOT"
cargo build --release -p qlink-mobile-ffi --target aarch64-apple-ios
cargo build --release -p qlink-mobile-ffi --target aarch64-apple-ios-sim

rm -rf "$OUT_XC"
xcodebuild -create-xcframework \
  -library "$ROOT/target/aarch64-apple-ios/release/libqlink_mobile_ffi.a" -headers "$HDR_DIR" \
  -library "$ROOT/target/aarch64-apple-ios-sim/release/libqlink_mobile_ffi.a" -headers "$HDR_DIR" \
  -output "$OUT_XC"

echo "Created $OUT_XC — drag into Xcode project to link!"
