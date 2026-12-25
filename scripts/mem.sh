#!/bin/sh
pid="${1:?pid}"
grep -E '^(VmRSS|RssAnon|RssFile)' "/proc/$pid/status"
awk '/^Pss:/ { s += $2 } END { print "Pss:", s, "kB" }' "/proc/$pid/smaps"
