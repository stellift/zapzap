#!/bin/sh
here=$(dirname "$(readlink -f "$0")")
root=$(cd "$here/.." && pwd)
ui="$root/target/x86_64-unknown-none/release/zapzap-ui"
if [ "$1" = "--demo" ]; then
    core="$root/target/x86_64-unknown-linux-musl/release/zapzap-core"
    [ -x "$core" ] || core="$root/target/release/zapzap-core"
else
    core="$root/target/zapzap-lite"
    [ -x "$core" ] || core="$root/target/release/zapzap-lite"
    [ "$1" = "--live" ] && shift
    [ "$1" = "--lite" ] && shift
    if [ "$1" = "--full" ]; then
        core="$root/target/zapzap-engine"
        [ -x "$core" ] || core="$root/target/release/zapzap-engine"
        shift
    fi
fi

if [ -x "$here/zapzap-ui" ]; then
    ui="$here/zapzap-ui"
    case "$core" in
        *zapzap-engine) core="$here/zapzap-engine" ;;
        *zapzap-lite) core="$here/zapzap-lite" ;;
        *) core="$here/zapzap-core" ;;
    esac
fi

dir=$(mktemp -d) && mkfifo "$dir/to-ui" "$dir/to-core" && trap 'rm -rf "$dir"' EXIT
"$core" "$@" >"$dir/to-ui" <"$dir/to-core" &
core_pid=$!
"$ui" <"$dir/to-ui" >"$dir/to-core"
kill "$core_pid" 2>/dev/null
