#!/usr/bin/env bash
# Compiles Rust `qlink-mobile-ffi` as STATIC libraries (`arm64-v8a` & `x86_64`)
# so CMake links everything into a single self-contained `libqlink_jni.so` with
# ZERO external DT_NEEDED build paths and full 16KB page-size alignment.
#
# Prerequisites:
#   rustup target add aarch64-linux-android x86_64-linux-android
#   cargo install cargo-ndk
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
CPP_LIBS="$ROOT/mobile/android/app/src/main/cpp/libs"

# Purge any stale shared jniLibs from v1.0 so no stray libqlink_mobile_ffi.so ships in the APK
rm -rf "$ROOT/mobile/android/app/src/main/jniLibs"
mkdir -p "$CPP_LIBS/arm64-v8a" "$CPP_LIBS/x86_64"

cd "$ROOT"
CARGO_EXTRA_ARGS=()
if [ "${QLINK_CHANNEL:-prod}" = "dev" ]; then
  CARGO_EXTRA_ARGS+=(--features dev-telemetry)
  echo "Building Android Rust core with Dev Telemetry enabled..."
fi
cargo ndk --platform 26 -t arm64-v8a -t x86_64 build --release -p qlink-mobile-ffi "${CARGO_EXTRA_ARGS[@]}"

cp "$ROOT/target/aarch64-linux-android/release/libqlink_mobile_ffi.a" "$CPP_LIBS/arm64-v8a/libqlink_mobile_ffi.a"
cp "$ROOT/target/x86_64-linux-android/release/libqlink_mobile_ffi.a" "$CPP_LIBS/x86_64/libqlink_mobile_ffi.a"
cp "$ROOT/crates/qlink-mobile-ffi/include/qlink_mobile.h" "$ROOT/mobile/android/app/src/main/cpp/qlink_mobile.h"
cp "$ROOT/crates/qlink-mobile-ffi/include/qlink_mobile_host.h" "$ROOT/mobile/android/app/src/main/cpp/qlink_mobile_host.h"

ls -lh "$CPP_LIBS/arm64-v8a/libqlink_mobile_ffi.a" "$CPP_LIBS/x86_64/libqlink_mobile_ffi.a"
echo "Built Android static libqlink_mobile_ffi.a into $CPP_LIBS"
