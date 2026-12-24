#!/bin/sh
# Runs the core and the ui joined by two pipes: conversations flow core -> ui, what you type
# flows ui -> core. Closing the window stops the core.
#   scripts/run-linux.sh          connect to WhatsApp (zapzap-engine: pairing QR, messages, call rings)
#   scripts/run-linux.sh --demo   play stand-in conversations, no connection (zapzap-core)
here=$(dirname "$(readlink -f "$0")")
root=$(cd "$here/.." && pwd)
ui="$root/target/x86_64-unknown-none/release/zapzap-ui"
if [ "$1" = "--demo" ]; then
    core="$root/target/x86_64-unknown-linux-musl/release/zapzap-core"
    [ -x "$core" ] || core="$root/target/release/zapzap-core"
else
    core="$root/target/zapzap-engine"
    [ -x "$core" ] || core="$root/target/release/zapzap-engine"
    [ "$1" = "--live" ] && shift
    if [ "$1" = "--lite" ]; then
        core="$root/target/zapzap-lite"
        shift
    fi
fi

# Installed or unpacked from a release: the binaries sit next to this script.
if [ -x "$here/zapzap-ui" ]; then
    ui="$here/zapzap-ui"
    case "$core" in
        *zapzap-engine) core="$here/zapzap-engine" ;;
        *zapzap-lite) core="$here/zapzap-lite" ;;
        *) core="$here/zapzap-core" ;;
    esac
fi

dir=$(mktemp -d) && mkfifo "$dir/to-ui" "$dir/to-core" && trap 'rm -rf "$dir"' EXIT
# Both sides open the pipes in the same order, so neither waits on the other forever.
"$core" "$@" >"$dir/to-ui" <"$dir/to-core" &
core_pid=$!
"$ui" <"$dir/to-ui" >"$dir/to-core"
kill "$core_pid" 2>/dev/null
