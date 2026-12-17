#!/usr/bin/env bash
# Compiles Rust `qlink-mobile-ffi` into a unified Apple XCFramework covering:
#   - iOS device (aarch64-apple-ios)
#   - iOS simulator (x86_64-apple-ios and/or aarch64-apple-ios-sim)
#   - macOS native (x86_64-apple-darwin and/or aarch64-apple-darwin)
# Usage:
#   bash mobile/ios/build-rust-ios.sh              # release (default, prod)
#   bash mobile/ios/build-rust-ios.sh debug        # faster local debug build
#   bash mobile/ios/build-rust-ios.sh release dev  # release with dev-telemetry feature
# Env overrides:
#   IOS_SIM_TARGETS="x86_64-apple-ios aarch64-apple-ios-sim"
#   MACOS_TARGETS="x86_64-apple-darwin aarch64-apple-darwin"
#   SKIP_MACOS=1
set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
IOS_DIR="$ROOT/mobile/ios"
HDR_DIR="$IOS_DIR/QlinkCore"
LIBS_DIR="$IOS_DIR/libs"
OUT_XC="$IOS_DIR/QlinkCore.xcframework"

PROFILE="${1:-release}"
CHANNEL="${2:-prod}"

CARGO_FLAGS=(-p qlink-mobile-ffi)
if [ "$PROFILE" = "release" ]; then
  CARGO_FLAGS+=(--release)
elif [ "$PROFILE" != "debug" ]; then
  echo "Usage: $0 [release|debug] [prod|dev]" >&2
  exit 1
fi

if [ "$CHANNEL" = "dev" ]; then
  CARGO_FLAGS+=(--features dev-telemetry)
fi

mkdir -p "$HDR_DIR" "$LIBS_DIR"
cp "$ROOT/crates/qlink-mobile-ffi/include/qlink_mobile.h" "$HDR_DIR/qlink_mobile.h"
cp "$ROOT/crates/qlink-mobile-ffi/include/qlink_mobile_host.h" "$HDR_DIR/qlink_mobile_host.h"

export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-16.0}"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-13.0}"

cd "$ROOT"

echo "==> Building qlink-mobile-ffi ($PROFILE, $CHANNEL) for iOS device (aarch64-apple-ios)..."
cargo build "${CARGO_FLAGS[@]}" --target aarch64-apple-ios

INSTALLED_TARGETS="$(rustup target list --installed)"

# --- iOS Simulator ---
SIM_TARGETS=()
if [ -n "${IOS_SIM_TARGETS:-}" ]; then
  REQ_SIM_TARGETS="$IOS_SIM_TARGETS"
else
  REQ_SIM_TARGETS="x86_64-apple-ios aarch64-apple-ios-sim"
fi
for t in $REQ_SIM_TARGETS; do
  if echo "$INSTALLED_TARGETS" | grep -qx "$t"; then
    echo "==> Building qlink-mobile-ffi ($PROFILE, $CHANNEL) for iOS simulator ($t)..."
    cargo build "${CARGO_FLAGS[@]}" --target "$t"
    SIM_TARGETS+=("$t")
  fi
done

if [ "${#SIM_TARGETS[@]}" -eq 0 ]; then
  echo "ERROR: No iOS simulator Rust target installed." >&2
  exit 1
fi

DEV_LIB="$ROOT/target/aarch64-apple-ios/$PROFILE/libqlink_mobile_ffi.a"
cp "$DEV_LIB" "$LIBS_DIR/libqlink_mobile_ffi.a"

SIM_FAT_DIR="$ROOT/target/ios-sim-universal/$PROFILE"
mkdir -p "$SIM_FAT_DIR"
SIM_FAT_LIB="$SIM_FAT_DIR/libqlink_mobile_ffi.a"

if [ "${#SIM_TARGETS[@]}" -eq 1 ]; then
  cp "$ROOT/target/${SIM_TARGETS[0]}/$PROFILE/libqlink_mobile_ffi.a" "$SIM_FAT_LIB"
else
  lipo -create \
    "$ROOT/target/x86_64-apple-ios/$PROFILE/libqlink_mobile_ffi.a" \
    "$ROOT/target/aarch64-apple-ios-sim/$PROFILE/libqlink_mobile_ffi.a" \
    -output "$SIM_FAT_LIB"
fi

XC_ARGS=(
  -library "$DEV_LIB" -headers "$HDR_DIR"
  -library "$SIM_FAT_LIB" -headers "$HDR_DIR"
)

# --- macOS Native ---
MAC_TARGETS=()
if [ "${SKIP_MACOS:-0}" != "1" ]; then
  if [ -n "${MACOS_TARGETS:-}" ]; then
    REQ_MAC_TARGETS="$MACOS_TARGETS"
  else
    REQ_MAC_TARGETS="x86_64-apple-darwin aarch64-apple-darwin"
  fi
  for t in $REQ_MAC_TARGETS; do
    if echo "$INSTALLED_TARGETS" | grep -qx "$t"; then
      echo "==> Building qlink-mobile-ffi ($PROFILE, $CHANNEL) for macOS ($t)..."
      cargo build "${CARGO_FLAGS[@]}" --target "$t"
      MAC_TARGETS+=("$t")
    fi
  done

  if [ "${#MAC_TARGETS[@]}" -gt 0 ]; then
    MAC_FAT_DIR="$ROOT/target/macos-universal/$PROFILE"
    mkdir -p "$MAC_FAT_DIR"
    MAC_FAT_LIB="$MAC_FAT_DIR/libqlink_mobile_ffi.a"
    if [ "${#MAC_TARGETS[@]}" -eq 1 ]; then
      cp "$ROOT/target/${MAC_TARGETS[0]}/$PROFILE/libqlink_mobile_ffi.a" "$MAC_FAT_LIB"
    else
      lipo -create \
        "$ROOT/target/x86_64-apple-darwin/$PROFILE/libqlink_mobile_ffi.a" \
        "$ROOT/target/aarch64-apple-darwin/$PROFILE/libqlink_mobile_ffi.a" \
        -output "$MAC_FAT_LIB"
    fi
    XC_ARGS+=(-library "$MAC_FAT_LIB" -headers "$HDR_DIR")
  fi
fi

rm -rf "$OUT_XC"
xcodebuild -create-xcframework "${XC_ARGS[@]}" -output "$OUT_XC"

echo "Created $OUT_XC (iOS device: arm64, iOS sim: ${SIM_TARGETS[*]}, macOS: ${MAC_TARGETS[*]:-none})"
