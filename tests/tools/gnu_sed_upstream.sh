#!/usr/bin/env bash
set -Eeuo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)"
GNU_SED_SRC="${GNU_SED_SRC:-$ROOT/../tmp/sed}"
TEST="$GNU_SED_SRC/testsuite/misc.pl"

if [[ ! -f "$TEST" ]]; then
    printf 'error: GNU sed checkout not found; set GNU_SED_SRC (current: %s)\n' "$GNU_SED_SRC" >&2
    exit 2
fi
for command_name in perl python3; do
    if ! command -v "$command_name" >/dev/null 2>&1; then
        printf 'error: %s is required\n' "$command_name" >&2
        exit 2
    fi
done

SCRATCH="$(mktemp -d)"
trap 'rm -rf -- "$SCRATCH"' EXIT
mkdir -p "$SCRATCH/bin" "$SCRATCH/home"
ln -s "$ROOT/tests/tools/gnu_sed_compat.py" "$SCRATCH/bin/sed"
cargo build --locked --manifest-path "$ROOT/Cargo.toml"
SEDX_BIN="$(cd -- "${CARGO_TARGET_DIR:-$ROOT/target}" && pwd -P)/debug/sedx"

run_misc() {
    local -r label="$1"
    local -r path="$2"
    set +e
    env \
        LC_ALL=C \
        LANGUAGE= \
        PATH="$path" \
        SEDX="$SEDX_BIN" \
        SEDX_HOME="$SCRATCH/home" \
        srcdir="$GNU_SED_SRC" \
        perl -w -I"$GNU_SED_SRC/testsuite" \
        -MCuSkip -MCoreutils -M"CuTmpdir qw($SCRATCH/$label)" \
        "$TEST" 2>&1 | tee "$SCRATCH/$label.log"
    local -r status=${PIPESTATUS[0]}
    set -e
    return "$status"
}

if run_misc gnu "$PATH"; then
    GNU_STATUS=0
else
    GNU_STATUS=$?
fi
if run_misc sedx "$SCRATCH/bin:$PATH"; then
    SEDX_STATUS=0
else
    SEDX_STATUS=$?
fi

printf 'GNU sed misc.pl status: %s\nSedX misc.pl status: %s\n' "$GNU_STATUS" "$SEDX_STATUS"
if [[ "$GNU_STATUS" -ne 0 ]]; then
    exit 2
fi
exit "$SEDX_STATUS"
