#!/bin/zsh
set -euo pipefail

CERT_NAME="G9N9NBridge Local Dev"
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

if security find-identity -p codesigning -v "$KEYCHAIN" 2>/dev/null | grep -q "$CERT_NAME"; then
    echo "✅ Valid & trusted signing identity already installed: $CERT_NAME"
    security find-identity -p codesigning -v "$KEYCHAIN" | grep "$CERT_NAME" || true
    exit 0
fi

TMP_DIR="$(mktemp -d /tmp/airwand-cert.XXXXXX)"
trap 'rm -rf "$TMP_DIR"' EXIT

if security find-identity -p codesigning "$KEYCHAIN" 2>/dev/null | grep -q "$CERT_NAME"; then
    echo "Found existing '$CERT_NAME' identity (currently untrusted). Exporting & trusting for Code Signing..."
    security find-certificate -c "$CERT_NAME" -p "$KEYCHAIN" > "$TMP_DIR/existing.pem"
    security add-trusted-cert -r trustRoot -p codeSign -k "$KEYCHAIN" "$TMP_DIR/existing.pem"
    echo "Verifying installed code signing identity:"
    security find-identity -p codesigning -v "$KEYCHAIN"
    exit 0
fi

cat > "$TMP_DIR/cert.cnf" <<EOF
[req]
distinguished_name = req_distinguished_name
x509_extensions = v3_codesign
prompt = no

[req_distinguished_name]
CN = $CERT_NAME
O = AirWand Local Development

[v3_codesign]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
subjectKeyIdentifier = hash
EOF

echo "Generating 10-year self-signed code signing certificate: $CERT_NAME..."
openssl req -x509 -newkey rsa:2048 -nodes \
    -keyout "$TMP_DIR/key.pem" \
    -out "$TMP_DIR/cert.pem" \
    -days 3650 \
    -config "$TMP_DIR/cert.cnf" \
    2>/dev/null

# Export PKCS#12 using legacy PBE algorithms compatible with macOS Keychain import
P12_PASS="airwand-local-dev"
if openssl pkcs12 -help 2>&1 | grep -q -- "-legacy"; then
    openssl pkcs12 -export -legacy \
        -inkey "$TMP_DIR/key.pem" \
        -in "$TMP_DIR/cert.pem" \
        -out "$TMP_DIR/cert.p12" \
        -passout "pass:$P12_PASS"
else
    openssl pkcs12 -export \
        -inkey "$TMP_DIR/key.pem" \
        -in "$TMP_DIR/cert.pem" \
        -out "$TMP_DIR/cert.p12" \
        -passout "pass:$P12_PASS"
fi

echo "Importing certificate & private key into login keychain..."
security import "$TMP_DIR/cert.p12" \
    -k "$KEYCHAIN" \
    -P "$P12_PASS" \
    -T /usr/bin/codesign \
    -T /usr/bin/security

echo "Trusting certificate for code signing (macOS may prompt for your login password / Touch ID once)..."
security add-trusted-cert -r trustRoot -p codeSign -k "$KEYCHAIN" "$TMP_DIR/cert.pem"

echo "Verifying installed code signing identity:"
security find-identity -p codesigning -v "$KEYCHAIN"
