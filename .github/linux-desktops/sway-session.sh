#!/bin/bash
# Run a command inside Sway without a screen: sway-session.sh <command...>
set -u
export OUT=${OUT:-$PWD/out}; mkdir -p "$OUT"
XDG_RUNTIME_DIR=$(mktemp -d); export XDG_RUNTIME_DIR
export XDG_CURRENT_DESKTOP=sway XDG_SESSION_TYPE=wayland
export WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman
conf="$XDG_RUNTIME_DIR/config"
printf 'xwayland enable\noutput HEADLESS-1 resolution 1280x800\nexec "%s; echo $? > %s/code; swaymsg exit"\n' "$* > $OUT/test.log 2>&1" "$OUT" > "$conf"
timeout 150 dbus-run-session -- sway -c "$conf" > "$OUT/sway.log" 2>&1
cat "$OUT/test.log"
exit "$(cat "$OUT/code" 2>/dev/null || echo 9)"
