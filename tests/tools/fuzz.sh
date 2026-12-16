#!/usr/bin/env bash
set -Eeuo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)"
MODE="${1:-all}"

usage() {
    cat <<'EOF'
Usage:
  bash tests/tools/fuzz.sh [all|parser|execution] [SECONDS]
  bash tests/tools/fuzz.sh replay <parser|execution> ARTIFACT
  bash tests/tools/fuzz.sh differential [CORPUS_FILE_OR_DIRECTORY ...]
  bash tests/tools/fuzz.sh test

The default run fuzzes both targets for 60 seconds each. Differential mode
uses the seed corpus and the generated execution corpus when no paths are given.
Set SEDX_GNU_SED and SEDX_FUZZ_LOCALE to override sed and the C locale.
Set SEDX_FUZZ_SANITIZER=none for functional fuzzing without AddressSanitizer.
EOF
}

require_fuzzer() {
    if ! command -v cargo >/dev/null 2>&1 || ! cargo fuzz --version >/dev/null 2>&1; then
        printf 'error: cargo-fuzz is required (cargo install cargo-fuzz --locked)\n' >&2
        exit 1
    fi
    if ! rustup toolchain list 2>/dev/null | grep -q '^nightly-'; then
        printf 'error: a nightly Rust toolchain is required (rustup toolchain install nightly)\n' >&2
        exit 1
    fi
}

run_target() {
    local -r target="$1"
    local -r seconds="$2"
    local -r corpus="$ROOT/fuzz/corpus/$target"
    local -r sanitizer="${SEDX_FUZZ_SANITIZER:-address}"
    local max_len=513
    if [[ "$target" == execution ]]; then
        max_len=642
    fi

    mkdir -p "$corpus"
    local seed
    for seed in "$ROOT/fuzz/seeds/$target"/*; do
        [[ -f "$seed" ]] || continue
        cp "$seed" "$corpus/"
    done
    cargo +nightly fuzz run --sanitizer "$sanitizer" "$target" -- \
        "-max_total_time=$seconds" \
        -timeout=5 \
        -verbosity=0 \
        -print_final_stats=1 \
        "-max_len=$max_len" \
        "-dict=$ROOT/fuzz/dictionaries/sed.dict"
}

case "$MODE" in
    all|parser|execution)
        DURATION="${2:-60}"
        if [[ $# -gt 2 || ! "$DURATION" =~ ^[1-9][0-9]*$ ]]; then
            usage >&2
            exit 2
        fi
        require_fuzzer
        cd "$ROOT"
        if [[ "$MODE" == all ]]; then
            run_target parser "$DURATION"
            run_target execution "$DURATION"
        else
            run_target "$MODE" "$DURATION"
        fi
        ;;
    replay)
        if [[ $# -ne 3 || ( "$2" != parser && "$2" != execution ) || ! -f "$3" ]]; then
            usage >&2
            exit 2
        fi
        require_fuzzer
        cd "$ROOT"
        cargo +nightly fuzz run "$2" "$3"
        ;;
    differential)
        shift
        cd "$ROOT"
        cargo build --locked
        INPUTS=("$ROOT/fuzz/seeds/execution")
        if [[ $# -gt 0 ]]; then
            INPUTS=("$@")
        elif [[ -d "$ROOT/fuzz/corpus/execution" ]]; then
            INPUTS+=("$ROOT/fuzz/corpus/execution")
        fi
        cargo run --manifest-path "$ROOT/fuzz/Cargo.toml" --locked \
            --bin gnu_sed_diff -- "$ROOT/target/debug/sedx" "${INPUTS[@]}"
        ;;
    test)
        if [[ $# -ne 1 ]]; then
            usage >&2
            exit 2
        fi
        cd "$ROOT"
        cargo test --manifest-path fuzz/Cargo.toml --locked --lib
        cargo check --manifest-path fuzz/Cargo.toml --locked --bin gnu_sed_diff
        ;;
    -h|--help|help)
        usage
        ;;
    *)
        usage >&2
        exit 2
        ;;
esac
