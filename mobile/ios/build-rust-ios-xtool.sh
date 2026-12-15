#!/usr/bin/env bash
# Cross-compiles Rust `qlink-mobile-ffi` to `aarch64-apple-ios` on Linux/WSL using xtool's Darwin Swift SDK.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
IOS_DIR="$ROOT/mobile/ios"
HDR_DIR="$IOS_DIR/QlinkCore"
LIBS_DIR="$IOS_DIR/libs"

export PATH="$HOME/.cargo/bin:/opt/swift/swift-6.4.3-RELEASE-ubuntu24.04/usr/bin:$PATH"

IOS_SDK="${IOS_SDK:-$HOME/.swiftpm/swift-sdks/darwin.artifactbundle/Developer/Platforms/iPhoneOS.platform/Developer/SDKs/iPhoneOS.sdk}"
if [ ! -d "$IOS_SDK" ]; then
  echo "ERROR: iPhoneOS.sdk not found at: $IOS_SDK" >&2
  echo "Run 'xtool setup' first or set IOS_SDK explicitly." >&2
  exit 1
fi

CLANG_BIN="${CLANG_BIN:-$(command -v clang)}"
AR_BIN="${AR_BIN:-$(command -v llvm-ar)}"
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-16.0}"
export SDKROOT="$IOS_SDK"

# Lightweight xcrun shim at a stable path so cc-rs / ring keep incremental cache across runs.
SHIM_DIR="${XTOOL_SHIM_DIR:-$HOME/.cache/qlink-ios-shim}"
mkdir -p "$SHIM_DIR"
cat > "$SHIM_DIR/xcrun" <<EOF
#!/usr/bin/env bash
for arg in "\$@"; do
  case "\$arg" in
    --show-sdk-path) echo "$IOS_SDK"; exit 0 ;;
    --show-sdk-platform-path) echo "$(dirname "$(dirname "$IOS_SDK")")"; exit 0 ;;
    --show-sdk-version) echo "$IPHONEOS_DEPLOYMENT_TARGET"; exit 0 ;;
    clang) echo "$CLANG_BIN"; exit 0 ;;
    ar|libtool) echo "$AR_BIN"; exit 0 ;;
  esac
done
exec "$CLANG_BIN" "\$@"
EOF
chmod +x "$SHIM_DIR/xcrun"
export PATH="$SHIM_DIR:$PATH"

export CC_aarch64_apple_ios="$CLANG_BIN"
export CXX_aarch64_apple_ios="${CLANG_BIN}++"
export AR_aarch64_apple_ios="$AR_BIN"
export CFLAGS_aarch64_apple_ios="--target=arm64-apple-ios${IPHONEOS_DEPLOYMENT_TARGET} -isysroot $IOS_SDK"
export CXXFLAGS_aarch64_apple_ios="$CFLAGS_aarch64_apple_ios"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/qlink-ios-target}"

PROFILE="${1:-release}"
CARGO_FLAGS=(-p qlink-mobile-ffi --target aarch64-apple-ios)
if [ "${2:-}" = "dev" ]; then
  CARGO_FLAGS+=(--features dev-telemetry)
fi
if [ "$PROFILE" = "release" ]; then
  CARGO_FLAGS+=(--release)
fi

mkdir -p "$HDR_DIR" "$LIBS_DIR"
cp "$ROOT/crates/qlink-mobile-ffi/include/qlink_mobile.h" "$HDR_DIR/qlink_mobile.h"
cp "$ROOT/crates/qlink-mobile-ffi/include/qlink_mobile_host.h" "$HDR_DIR/qlink_mobile_host.h"

echo "[xtool-rust] Building qlink-mobile-ffi ($PROFILE, aarch64-apple-ios, staticlib)..."
(cd "$ROOT" && cargo rustc "${CARGO_FLAGS[@]}" --lib --crate-type staticlib)

SRC_LIB="$CARGO_TARGET_DIR/aarch64-apple-ios/$PROFILE/libqlink_mobile_ffi.a"
cp "$SRC_LIB" "$LIBS_DIR/libqlink_mobile_ffi.a"
ls -lh "$LIBS_DIR/libqlink_mobile_ffi.a"
echo "[xtool-rust] Ready: $LIBS_DIR/libqlink_mobile_ffi.a"
