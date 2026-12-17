#!/usr/bin/env bash
set -euo pipefail

# Persistent local self-signed code signing + fixed /Applications/Qlink.app deployment.
# Keeps a stable certificate identity + Designated Requirement across rebuilds so macOS TCC
# permissions (Screen Recording, Accessibility, Microphone, Automation) persist cleanly.

CERT_NAME="${QLINK_SIGN_CERT_NAME:-Qlink Local Dev}"
SRC_APP="${1:-/Users/shier./Projects/Qlink/mobile/ios/build-mac/Build/Products/Release/Qlink.app}"
DEST_APP="${2:-/Applications/Qlink.app}"
LOGIN_KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

if [[ ! -d "$SRC_APP" ]]; then
  echo "[ERROR] Built app not found: $SRC_APP" >&2
  exit 1
fi

ensure_local_signing_cert() {
  if security find-identity -v -p codesigning "$LOGIN_KEYCHAIN" 2>/dev/null | grep -Fq "\"$CERT_NAME\""; then
    echo "[OK] Reusing existing local signing identity: $CERT_NAME"
    return 0
  fi

  echo "[INFO] Creating persistent self-signed code-signing certificate: $CERT_NAME"
  local tmpdir
  tmpdir="$(mktemp -d)"
  trap 'rm -rf "$tmpdir"' RETURN

  cat > "$tmpdir/cert.cnf" <<EOF
[req]
distinguished_name = req_dn
x509_extensions = v3_codesign
prompt = no

[req_dn]
CN = $CERT_NAME
O = Qlink Local Development

[v3_codesign]
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
basicConstraints = critical, CA:false
subjectKeyIdentifier = hash
EOF

  openssl req -x509 -newkey rsa:2048 -nodes \
    -keyout "$tmpdir/key.pem" \
    -out "$tmpdir/cert.pem" \
    -days 3650 \
    -config "$tmpdir/cert.cnf" >/dev/null 2>&1

  # Legacy macOS Keychain PKCS#12 compatibility (-legacy when OpenSSL 3 is installed)
  if openssl pkcs12 -help 2>&1 | grep -q -- "-legacy"; then
    openssl pkcs12 -export -legacy \
      -inkey "$tmpdir/key.pem" \
      -in "$tmpdir/cert.pem" \
      -out "$tmpdir/cert.p12" \
      -passout pass:qlinklocal >/dev/null 2>&1
  else
    openssl pkcs12 -export \
      -inkey "$tmpdir/key.pem" \
      -in "$tmpdir/cert.pem" \
      -out "$tmpdir/cert.p12" \
      -passout pass:qlinklocal >/dev/null 2>&1
  fi

  security import "$tmpdir/cert.p12" \
    -k "$LOGIN_KEYCHAIN" \
    -P "qlinklocal" \
    -T /usr/bin/codesign \
    -T /usr/bin/security >/dev/null

  # Trust this certificate for code signing in the current user's trust settings (no sudo needed)
  security add-trusted-cert -r trustRoot -p codeSign -k "$LOGIN_KEYCHAIN" "$tmpdir/cert.pem" >/dev/null 2>&1 || true

  if ! security find-identity -p codesigning "$LOGIN_KEYCHAIN" 2>/dev/null | grep -Fq "\"$CERT_NAME\""; then
    echo "[WARN] Certificate imported; checking untrusted identity list..."
    security find-identity -p codesigning "$LOGIN_KEYCHAIN" || true
  fi
}

ensure_local_signing_cert

echo "[INFO] Deploying $SRC_APP -> $DEST_APP"
pkill -x Qlink 2>/dev/null || true
sleep 0.4
rm -rf "$DEST_APP"
ditto "$SRC_APP" "$DEST_APP"
xattr -dr com.apple.quarantine "$DEST_APP" 2>/dev/null || true

# Sign embedded frameworks / dylibs first, then the main bundle with stable identifier
if [[ -d "$DEST_APP/Contents/Frameworks" ]]; then
  find "$DEST_APP/Contents/Frameworks" -maxdepth 2 \( -name "*.framework" -o -name "*.dylib" \) -print0 | \
    while IFS= read -r -d '' fw; do
      codesign --force --sign "$CERT_NAME" --timestamp=none "$fw"
    done
fi

codesign --force --deep --sign "$CERT_NAME" \
  --identifier "io.qlink.macos" \
  --timestamp=none \
  "$DEST_APP"

codesign --verify --deep --strict --verbose=2 "$DEST_APP"
codesign -dvv "$DEST_APP" 2>&1 | grep -E "Identifier=|Authority=|Signature=|CDHash=" || true
echo "[OK] Installed and signed: $DEST_APP"
