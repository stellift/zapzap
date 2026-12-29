#!/bin/sh
set -eu
command -v gdb >/dev/null || { echo "gdb is needed to trace the functions" >&2; exit 1; }
cd "$(dirname "$0")/.."
work="$(realpath -m "${CARGO_TARGET_DIR:-target}")/order"
mkdir -p "$work/data" "$work/sync"
export ZAPZAP_PACKAGE=zapzap-lite

trace() {
    CARGO_TARGET_DIR="$work/$1" CARGO_PROFILE_RELEASE_STRIP=false scripts/build-engine.sh $2
}

trace plain ""
trace bench "--features bench"
: > "$work/raw"
: > "$work/import"
echo "Tracing the start and the connection, about a minute..."
sleep 60 | XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/data" TRACE_ORDER="$work/raw" \
    timeout 120 gdb -q -batch -x scripts/trace-order.py "$work/plain/zapzap-lite" >/dev/null 2>&1 || true
echo "Tracing the history import, a few minutes..."
"$work/bench/zapzap-lite" make "$work/sync"
TRACE_ORDER="$work/import" TRACE_ARGS="run $work/sync" \
    gdb -q -batch -x scripts/trace-order.py "$work/bench/zapzap-lite" >/dev/null 2>&1
echo "Tracing the messages, about a minute..."
TRACE_ORDER="$work/raw" TRACE_ARGS="use $work/sync" \
    gdb -q -batch -x scripts/trace-order.py "$work/bench/zapzap-lite" >/dev/null 2>&1
cat "$work/import" >>"$work/raw"
awk '!seen[$0]++' "$work/raw" > "$work/engine.order"
rm -f "$work/sync/lite.db" "$work/data/zapzap-lite/lite.db"
echo "$(wc -l < "$work/engine.order") functions traced"
ZAPZAP_ORDER="$work/engine.order" scripts/build-engine.sh
