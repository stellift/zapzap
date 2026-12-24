#!/bin/sh
# Installs ZapZap for the current user, from a build of this repository or from an unpacked release.
#   scripts/install-linux.sh            install under ~/.local
#   PREFIX=/somewhere scripts/install-linux.sh
set -eu
here=$(dirname "$(readlink -f "$0")")
prefix="${PREFIX:-$HOME/.local}"
name=zapzap-engine
flag=
if [ "${1:-}" = "--lite" ]; then
    name=zapzap-lite
    flag=--lite
fi
if [ -x "$here/zapzap-ui" ]; then
    ui="$here/zapzap-ui"
    engine="$here/$name"
    call="$here/zapzap-call"
else
    ui="$here/../target/x86_64-unknown-none/release/zapzap-ui"
    engine="$here/../target/$name"
    call="$here/../target/zapzap-call"
fi
[ -n "$flag" ] || call=
for file in "$ui" "$engine" ${call:+"$call"}; do
    [ -x "$file" ] || { echo "missing $file: build first (see README)" >&2; exit 1; }
done
lib="$prefix/lib/zapzap"
mkdir -p "$lib" "$prefix/bin" "$prefix/share/applications"
install -m 755 "$ui" "$engine" ${call:+"$call"} "$here/run-linux.sh" "$lib/"
cat >"$prefix/bin/zapzap" <<LAUNCHER
#!/bin/sh
log="\${XDG_STATE_HOME:-\$HOME/.local/state}"
mkdir -p "\$log"
umask 077
exec "$lib/run-linux.sh" $flag "\$@" 2>"\$log/zapzap.log"
LAUNCHER
chmod 755 "$prefix/bin/zapzap"
cat >"$prefix/share/applications/zapzap.desktop" <<ENTRY
[Desktop Entry]
Type=Application
Name=ZapZap
Comment=Cliente leve de WhatsApp
Exec="$prefix/bin/zapzap"
Terminal=false
Categories=Network;InstantMessaging;
ENTRY
echo "installed: $prefix/bin/zapzap"
