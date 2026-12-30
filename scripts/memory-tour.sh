#!/usr/bin/env bash
# Prints the memory footprint of AMuseic while it opens the main pages. macOS only.
# Compare two builds by running it on each. See docs/debugging.md.
set -euo pipefail

binary="${1:?usage: memory-tour.sh <AMuseic binary>}"
export AMUSEIC_DEBUG_PORT="${AMUSEIC_DEBUG_PORT:-4790}" AMUSEIC_HIDDEN_WINDOW=1 AMUSEIC_NO_KEYCHAIN=1
debug="$(cd "$(dirname "$0")" && pwd)/amuseic-debug"
log="$(mktemp -t amuseic-memory-tour)"

if curl -s -m 2 "http://127.0.0.1:$AMUSEIC_DEBUG_PORT/state" >/dev/null; then
    echo "port $AMUSEIC_DEBUG_PORT is taken, set AMUSEIC_DEBUG_PORT to a free one" >&2
    exit 1
fi

"$binary" >"$log" 2>&1 &
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT

for _ in $(seq 60); do
    "$debug" state >/dev/null 2>&1 && break
    sleep 1
done
"$debug" state >/dev/null || { echo "AMuseic did not start, see $log" >&2; exit 1; }

report() {
    printf '%-26s %s\n' "$1" "$(footprint "$pid" | grep -m1 -o 'Footprint: .*B ')"
}

sleep 12
report start
for page in /home /new /library/songs /library/albums /library/artists /library/recently-added /radio /home /library/albums /new; do
    "$debug" navigate "$page" >/dev/null
    sleep 5
    for y in 1500 3000 4500 6000; do
        # Wheel events do not move a hidden window's page.
        "$debug" eval "pageFlickable.contentY = Math.max(0, Math.min($y, pageFlickable.contentHeight - pageFlickable.height))" >/dev/null
        sleep 1
    done
    report "$page"
done
sleep 60
report "idle for a minute"
vmmap -summary "$pid" | grep -E '^(Physical footprint|IOSurface|Malloc Small|JS VM|owned unmapped \(g)'
