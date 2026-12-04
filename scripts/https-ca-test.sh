#!/usr/bin/env bash
# End-to-end HTTPS probe with a private CA and an unprivileged guest identity (#786).
#
# Generates an ephemeral PKI (nothing is committed), serves it with
# `openssl s_server`, injects the CA as the image trust bundle
# (NEODOS_TRUST_BUNDLE) and runs the QEMU test suite. NeoInit spawns
# `cmdtest HTTPS-CA` with the unprivileged account; it performs a TLS 1.3
# handshake against the host and fetches `GET /`.
#
# Requires: openssl, neodev (../neodev/target/release/neodev or NEODEV=...).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
NEODEV="${NEODEV:-$ROOT/../neodev/target/release/neodev}"
WORK="$(mktemp -d /tmp/neodos-https-ca.XXXXXX)"
PORT="${HTTPS_CA_PORT:-4443}"
BACKEND="${HTTPS_CA_BACKEND:-qemu}"
LOG="$WORK/test.log"
SERVER_PID=""

cleanup() {
    if [ -n "$SERVER_PID" ] && kill -0 "$SERVER_PID" 2>/dev/null; then
        kill "$SERVER_PID" 2>/dev/null || true
        wait "$SERVER_PID" 2>/dev/null || true
    fi
}
trap cleanup EXIT

if [ ! -x "$NEODEV" ]; then
    echo "neodev not found at $NEODEV (set NEODEV=...)" >&2
    exit 1
fi

echo "==> generating test PKI in $WORK"
openssl req -x509 -newkey rsa:2048 -nodes -sha256 -days 3650 \
    -keyout "$WORK/ca.key" -out "$WORK/ca.crt" \
    -subj "/CN=NeoDOS Test CA" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null 2>&1

openssl req -newkey rsa:2048 -nodes -sha256 \
    -keyout "$WORK/server.key" -out "$WORK/server.csr" \
    -subj "/CN=10.0.1.1" >/dev/null 2>&1
cat >"$WORK/server.ext" <<'EOF'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=IP:10.0.1.1,IP:10.0.2.2,DNS:neodos.test
EOF
openssl x509 -req -in "$WORK/server.csr" -CA "$WORK/ca.crt" -CAkey "$WORK/ca.key" \
    -CAcreateserial -days 825 -sha256 -extfile "$WORK/server.ext" \
    -out "$WORK/server.crt" >/dev/null 2>&1
openssl x509 -in "$WORK/ca.crt" -outform DER -out "$WORK/ca.der"

echo "==> starting HTTPS fixture on 0.0.0.0:$PORT"
openssl s_server -accept "$PORT" -cert "$WORK/server.crt" -key "$WORK/server.key" \
    -www -naccept 8 >"$WORK/server.log" 2>&1 &
SERVER_PID=$!
sleep 1

if ! kill -0 "$SERVER_PID" 2>/dev/null; then
    echo "openssl s_server failed to start:" >&2
    cat "$WORK/server.log" >&2
    exit 1
fi

echo "==> building image (trust bundle = test CA only)"
NEODOS_TRUST_BUNDLE="$WORK/ca.crt" "$NEODEV" build >"$WORK/build.log" 2>&1 || {
    tail -40 "$WORK/build.log" >&2
    exit 1
}

if [ "$BACKEND" = "virtualbox" ]; then
    VBoxManage controlvm NeoDOS poweroff >/dev/null 2>&1 || true
    sleep 2
fi

echo "==> running test suite (backend: $BACKEND)"
NEODOS_TRUST_BUNDLE="$WORK/ca.crt" NEODEV_STALL_SECS=60 \
    "$NEODEV" test --backend "$BACKEND" --timeout 700 2>&1 | tee "$LOG" | tail -20

if ! grep -q "\[HTTPS\] PASS" "$LOG" /tmp/neodos_serial.log 2>/dev/null; then
    echo "==> FAIL: guest did not report an HTTPS success" >&2
    grep -a "\[HTTPS\]" "$LOG" /tmp/neodos_serial.log 2>/dev/null | tail -5 >&2 || true
    echo "    fixture/server log: $WORK/server.log" >&2
    exit 1
fi

grep -a "\[HTTPS\]" "$LOG" /tmp/neodos_serial.log 2>/dev/null | tail -2

if ! grep -q "\[ACL\] PASS" /tmp/neodos_serial.log 2>/dev/null; then
    echo "==> FAIL: VFS DACL probe did not pass" >&2
    grep -a "\[ACL\]" /tmp/neodos_serial.log 2>/dev/null | tail -5 >&2 || true
    exit 1
fi
grep -a "\[ACL\]" /tmp/neodos_serial.log | tail -1

echo "==> PASS: private CA trusted and HTTPS fetched as an unprivileged user; VFS DACL enforced"
