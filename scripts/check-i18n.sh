#!/usr/bin/env bash
# verify i18n consistency: locales, frozen ids, code<->catalog bindings, keymap.
#
# Part of the i18n hardening work (#572/#573/#578, per-app layout #1172).
# Run from anywhere.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

if [ -n "${NLTC:-}" ]; then
    BIN="$NLTC"
else
    # Always build so the binary matches the working tree (fresh modes).
    (cd tools/nltc && cargo build --quiet)
    BIN=tools/nltc/target/debug/nltc
fi

fail=0

# 1. every locale defines the same keys/ids as the base.
"$BIN" --check-coverage --repo . en-US || fail=1

# 2. shipping catalogs must freeze their entry ids.
shopt -s nullglob
en_catalogs=(userbin/*/locale/en-US.toml tools/*/locale/en-US.toml)
if [ "${#en_catalogs[@]}" -eq 0 ]; then
    echo "check-i18n: no per-app en-US catalogs found (userbin/*/locale/en-US.toml)" >&2
    exit 1
fi
for f in "${en_catalogs[@]}"; do
    "$BIN" --require-ids "$f" >/dev/null || fail=1
done

# 3. code constants must match the catalog (name and id).
#    neocfg keeps its ids in the logic crate; other apps put them in src/
#    (userbin/<app>/src or tools/<app>/src).
#    Warnings (unused translations) are hidden unless the check fails.
verify_bindings() {
    local out
    if ! out="$("$BIN" --verify-bindings "$1" "$2" 2>&1)"; then
        echo "$out" >&2
        fail=1
    fi
}
for f in "${en_catalogs[@]}"; do
    app_dir="$(dirname "$(dirname "$f")")"
    app="$(basename "$app_dir")"
    if [ "$app" = "neocfg" ] && [ -f libneocfg/src/i18n_keys.rs ]; then
        verify_bindings libneocfg/src/i18n_keys.rs "$f"
    elif [ -d "$app_dir/src" ]; then
        # Constants may live in any module (e.g. neoshell/src/shell.rs), not
        # only main.rs. Concatenate the crate sources and verify once so the
        # unused-key warnings are not repeated per file.
        src_tmp="$(mktemp)"
        find "$app_dir/src" -name '*.rs' -exec cat {} + > "$src_tmp"
        verify_bindings "$src_tmp" "$f"
        rm -f "$src_tmp"
    else
        echo "check-i18n: source directory not found for app '$app' ($app_dir/src)" >&2
        fail=1
    fi
done

# 4. the compile-time keymap (tr!) must be up to date.
if [ -f libneodos/src/i18n_keymap.rs ]; then
    tmp="$(mktemp)"
    "$BIN" --generate-keymap --repo . "$tmp" >/dev/null
    if ! diff -q "$tmp" libneodos/src/i18n_keymap.rs >/dev/null; then
        echo "check-i18n: keymap drift — regenerate with:" >&2
        echo "  nltc --generate-keymap --repo . libneodos/src/i18n_keymap.rs" >&2
        fail=1
    fi
    rm -f "$tmp"
fi

if [ "$fail" -ne 0 ]; then
    echo "check-i18n: FAILED" >&2
    exit 1
fi
echo "check-i18n: OK"
