#!/bin/bash
# Performance Benchmark: SedX vs GNU sed

set -euo pipefail

SEDX="./target/release/sedx"
BENCHMARK_LINES=${BENCHMARK_LINES:-200000}
if [[ ! $BENCHMARK_LINES =~ ^[1-9][0-9]*$ ]]; then
    echo "BENCHMARK_LINES must be a positive integer" >&2
    exit 1
fi

TEMP_DIR=
child_pid=
signal_status=0
signal_count=0
defer_signal=0

interrupt() {
    signal_count=$((signal_count + 1))
    if (( signal_status == 0 )); then
        signal_status=$1
    fi
    if (( ! defer_signal )); then
        exit "$signal_status"
    fi
}

cleanup() {
    local status=$1 cleanup_status=0 signals_before_rm
    if [[ -n $child_pid ]]; then
        kill -TERM "$child_pid" 2>/dev/null || true
        # A further signal can interrupt wait before the child has exited.
        while kill -0 "$child_pid" 2>/dev/null; do
            wait "$child_pid" 2>/dev/null || true
        done
    fi
    # Finish removing owned files even when the signal targets the whole group.
    if [[ -n $TEMP_DIR ]]; then
        while :; do
            signals_before_rm=$signal_count
            cleanup_status=0
            (
                trap '' INT TERM HUP
                exec rm -rf -- "$TEMP_DIR"
            ) || cleanup_status=$?
            # A group signal can reach the subshell before it installs its traps.
            if (( signal_count == signals_before_rm || cleanup_status <= 128 )); then
                break
            fi
        done
        if (( cleanup_status != 0 )); then
            echo "Could not remove benchmark directory: $TEMP_DIR" >&2
        fi
    fi
    if (( status == 0 )); then
        status=$signal_status
        if (( status == 0 && cleanup_status != 0 )); then
            status=1
        fi
    fi
    if (( status == 0 )); then
        echo "✓ Benchmark completed"
    fi
    exit "$status"
}

# Bash can handle signals during wait even if a benchmark command is still running.
run() {
    # Record interruptions until the PID is available to the EXIT trap.
    defer_signal=1
    "$@" &
    child_pid=$!
    defer_signal=0
    (( signal_status == 0 )) || exit "$signal_status"
    local status=0
    wait "$child_pid" || status=$?
    child_pid=
    return "$status"
}

trap 'status=$? defer_signal=1; cleanup "$status"' EXIT
trap 'interrupt 130' INT
trap 'interrupt 143' TERM
trap 'interrupt 129' HUP
temp_root=${TMPDIR:-/tmp}
if [[ $temp_root != /* ]]; then
    temp_root=$PWD/$temp_root
fi
# Keep allocation alive until Bash has assigned the path and can run cleanup.
TEMP_DIR=$(
    trap '' INT TERM HUP
    exec mktemp -d -- "$temp_root/sedx-benchmark.XXXXXXXX"
)
export TMPDIR="$TEMP_DIR"
export SEDX_HOME="$TEMP_DIR/home"
mkdir -- "$SEDX_HOME"

echo "========================================"
echo "  Performance Benchmark: SedX vs GNU sed"
echo "========================================"
echo ""

# Test 1: Simple substitution on 10MB file
echo "Test 1: Simple substitution (s/foo/bar/) on 10MB file"
echo "-----------------------------------------------------------"
run python3 -c "
import sys
for i in range(int(sys.argv[1])):
    print(f'line {i} with foo text')
" "$BENCHMARK_LINES" > "$TEMP_DIR/test_10mb.txt"

file_size=$(du -h "$TEMP_DIR/test_10mb.txt" | cut -f1)
echo "File size: $file_size"
echo ""

echo "GNU sed:"
time run sed 's/foo/bar/' "$TEMP_DIR/test_10mb.txt" > /dev/null

echo ""
echo "SedX (streaming):"
time run "$SEDX" 's/foo/bar/' "$TEMP_DIR/test_10mb.txt" > /dev/null

# Test 2: Pattern deletion on 10MB file
echo ""
echo "Test 2: Pattern deletion (/pattern/d) on 10MB file"
echo "-----------------------------------------------------------"
run python3 -c "
import sys
for i in range(int(sys.argv[1])):
    if i % 100 == 0:
        print(f'delete this line {i}')
    else:
        print(f'keep this line {i}')
" "$BENCHMARK_LINES" > "$TEMP_DIR/test_10mb_2.txt"

file_size=$(du -h "$TEMP_DIR/test_10mb_2.txt" | cut -f1)
echo "File size: $file_size"
echo ""

echo "GNU sed:"
time run sed '/delete this line/d' "$TEMP_DIR/test_10mb_2.txt" > /dev/null

echo ""
echo "SedX (streaming):"
time run "$SEDX" '/delete this line/d' "$TEMP_DIR/test_10mb_2.txt" > /dev/null

# Test 3: Complex group operations
echo ""
echo "Test 3: Complex group ({s/foo/bar/; s/baz/qux/}) on 10MB"
echo "-----------------------------------------------------------"
run python3 -c "
import sys
for i in range(int(sys.argv[1])):
    print(f'line {i} foo baz qux')
" "$BENCHMARK_LINES" > "$TEMP_DIR/test_10mb_3.txt"

file_size=$(du -h "$TEMP_DIR/test_10mb_3.txt" | cut -f1)
echo "File size: $file_size"
echo ""

echo "GNU sed:"
time run sed '{s/foo/bar/; s/baz/qux/}' "$TEMP_DIR/test_10mb_3.txt" > /dev/null

echo ""
echo "SedX (streaming):"
time run "$SEDX" '{s/foo/bar/; s/baz/qux/}' "$TEMP_DIR/test_10mb_3.txt" > /dev/null

# Summary
echo ""
echo "========================================"
echo "  Summary"
echo "========================================"
echo ""
echo "Expected: SedX should be within 2x of GNU sed performance"
echo "Note: SedX creates backups and diffs, which adds overhead"
echo ""
