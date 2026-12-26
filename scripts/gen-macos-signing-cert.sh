#!/usr/bin/env bash
set -euo pipefail

# Generate a long-lived self-signed macOS Code Signing certificate (.p12)
# so GitHub Actions (and optional local builds) always sign Computer Entangle
# with the exact same certificate identity. This keeps macOS Accessibility and
# Screen Recording TCC permissions valid across app upgrades.

OUT_DIR="${1:-/tmp/entangle-signing-cert}"
CERT_CN="${CERT_CN:-Computer Entangle Self-Signed}"
CERT_DAYS="${CERT_DAYS:-3650}"

# Prefer Apple's built-in /usr/bin/openssl (LibreSSL) so the exported .p12 uses
# PKCS#12 ciphers natively accepted by macOS `security import` (Homebrew OpenSSL 3/4
# defaults to PBES2/AES-256-CBC which `security import` rejects as "wrong passphrase").
if [[ -x "/usr/bin/openssl" ]]; then
  OPENSSL_BIN="/usr/bin/openssl"
else
  OPENSSL_BIN="openssl"
fi

CERT_PASSWORD="${CERT_PASSWORD:-$("$OPENSSL_BIN" rand -base64 24 | tr -d '/+=')}"

mkdir -p "$OUT_DIR"
chmod 700 "$OUT_DIR"

CONF_FILE="$OUT_DIR/codesign.cnf"
KEY_FILE="$OUT_DIR/codesign.key"
CRT_FILE="$OUT_DIR/codesign.crt"
P12_FILE="$OUT_DIR/entangle-codesign.p12"
B64_FILE="$OUT_DIR/MACOS_CERT_P12_BASE64.txt"

cat > "$CONF_FILE" <<EOF
[req]
distinguished_name = dn
x509_extensions = v3_codesign
prompt = no

[dn]
CN = ${CERT_CN}

[v3_codesign]
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
basicConstraints = critical, CA:false
subjectKeyIdentifier = hash
EOF

echo "==> Generating 10-year self-signed code-signing certificate (${CERT_CN})..."
"$OPENSSL_BIN" req -x509 -newkey rsa:2048 -nodes \
  -keyout "$KEY_FILE" \
  -out "$CRT_FILE" \
  -days "$CERT_DAYS" \
  -config "$CONF_FILE"

"$OPENSSL_BIN" pkcs12 -export \
  -inkey "$KEY_FILE" \
  -in "$CRT_FILE" \
  -out "$P12_FILE" \
  -name "$CERT_CN" \
  -passout "pass:${CERT_PASSWORD}"

base64 -i "$P12_FILE" | tr -d '\r\n' > "$B64_FILE"
rm -f "$KEY_FILE" "$CONF_FILE"
chmod 600 "$P12_FILE" "$B64_FILE"

SHA1_FP="$("$OPENSSL_BIN" x509 -in "$CRT_FILE" -noout -fingerprint -sha1 | sed 's/^.*=//; s/://g')"

echo ""
echo "==> Done! Files generated in: ${OUT_DIR}"
echo "    Certificate CN      : ${CERT_CN}"
echo "    SHA-1 Fingerprint   : ${SHA1_FP}"
echo "    PKCS#12 (.p12)      : ${P12_FILE}"
echo "    Base64 Secret File  : ${B64_FILE}"
echo ""
echo "==> Add these 2 GitHub Actions Secrets (Settings -> Secrets and variables -> Actions):"
echo "    1. MACOS_CERT_P12_BASE64  = content of ${B64_FILE}"
echo "       (Quick copy on macOS: pbcopy < \"${B64_FILE}\")"
echo "    2. MACOS_CERT_PASSWORD    = ${CERT_PASSWORD}"
echo ""
echo "==> IMPORTANT: Back up ${P12_FILE} & password safely (NEVER commit them to git)."
echo "    Optional local build with the same cert:"
echo "      security import \"${P12_FILE}\" -k ~/Library/Keychains/login.keychain-db -P \"${CERT_PASSWORD}\" -T /usr/bin/codesign"
echo "      CODESIGN_IDENTITY=\"${SHA1_FP}\" ./scripts/package-macos.sh"
