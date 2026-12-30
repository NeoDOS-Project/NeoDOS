#!/usr/bin/env bash
# Guard against docs drifting from the kernel version (#820).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
ver="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/neodos-kernel/Cargo.toml" | head -n1)"
if [[ -z "$ver" ]]; then
    echo "check-version: cannot read neodos-kernel version" >&2
    exit 1
fi
short="${ver%.*}"

fail=0
grep -q "version-v${ver}-" "$root/README.md" || {
    echo "check-version: README badge is not v${ver}" >&2
    fail=1
}
grep -q "v${ver}" "$root/README.md" || {
    echo "check-version: README status table is not v${ver}" >&2
    fail=1
}
grep -q "Version:\*\* v${short}" "$root/docs/README.md" || {
    echo "check-version: docs/README header is not ${short}" >&2
    fail=1
}
grep -q "Version:\*\* v${ver}" "$root/AGENTS.md" || {
    echo "check-version: AGENTS.md header is not v${ver}" >&2
    fail=1
}

# Kernel and bootloader package versions ship together (boot ABI compatibility
# is versioned separately in libboot-abi, not through these product versions).
blver="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/neodos-bootloader/Cargo.toml" | head -n1)"
if [[ "$blver" != "$ver" ]]; then
    echo "check-version: bootloader Cargo.toml (${blver:-missing}) != kernel (${ver})" >&2
    fail=1
fi

# Product release codes are informational; keep both sides in sync.
kcode="$(sed -n 's/.*KERNEL_VERSION_CODE: u32 = (\([0-9]*\)) << 8 | \([0-9]*\);.*/\1 \2/p' "$root/neodos-kernel/src/main.rs" | head -n1)"
bcode="$(sed -n 's/.*RELEASE_VERSION_CODE: u32 = (\([0-9]*\)) << 8 | \([0-9]*\);.*/\1 \2/p' "$root/neodos-bootloader/src/main.rs" | head -n1)"
if [[ -z "$kcode" || "$kcode" != "$bcode" ]]; then
    echo "check-version: bootloader RELEASE_VERSION_CODE (${bcode:-missing}) != kernel KERNEL_VERSION_CODE (${kcode:-missing})" >&2
    fail=1
fi
if [[ "${ver%%.*}" == "0" ]]; then
    minor_part="${ver#0.}"
    expected="${minor_part%%.*} ${ver##*.}"
    if [[ "$kcode" != "$expected" ]]; then
        echo "check-version: release version code (${kcode:-missing}) does not match v${ver} (expected ${expected})" >&2
        fail=1
    fi
fi

if [[ "$fail" -ne 0 ]]; then
    exit 1
fi
echo "check-version: OK (${ver})"
