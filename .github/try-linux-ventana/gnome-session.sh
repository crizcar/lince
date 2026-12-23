#!/bin/bash
# Run a command inside a headless GNOME Shell session: gnome-session.sh <command...>
set -u
export OUT=${OUT:-$PWD/out}; mkdir -p "$OUT"
export XDG_RUNTIME_DIR=$(mktemp -d); chmod 700 "$XDG_RUNTIME_DIR"
export XDG_CURRENT_DESKTOP=GNOME XDG_SESSION_TYPE=wayland NO_AT_BRIDGE=${NO_AT_BRIDGE:-0}
exec dbus-run-session -- bash -c '
gnome-shell --headless --wayland --unsafe-mode --virtual-monitor 1280x800 ${SECOND:+--virtual-monitor $SECOND} > "$OUT/gnome-shell.log" 2>&1 &
shell=$!
timeout ${LIMIT:-240} "$@"; code=$?
kill $shell; exit $code' _ "$@"
