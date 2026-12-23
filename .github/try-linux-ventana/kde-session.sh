#!/bin/bash
# Run a command inside KWin without a screen: kde-session.sh <command...>
set -u
export OUT=${OUT:-$PWD/out}; mkdir -p "$OUT"
XDG_RUNTIME_DIR=$(mktemp -d); export XDG_RUNTIME_DIR
export XDG_CURRENT_DESKTOP=KDE XDG_SESSION_TYPE=wayland KDE_FULL_SESSION=true KDE_SESSION_VERSION=6
export QT_FORCE_STDERR_LOGGING=1 QT_LOGGING_RULES="kwin*.debug=true;qt.qpa.*=true"
export KWIN_COMPOSE=Q KWIN_SCREENSHOT_NO_PERMISSION_CHECKS=1 QT_QUICK_BACKEND=software LIBGL_ALWAYS_SOFTWARE=1
exec dbus-run-session -- bash -c '
kwin_wayland --virtual --width 1280 --height 800 --xwayland --socket wayland-kde > "$OUT/kwin.log" 2>&1 &
kwin=$!
for i in $(seq 60); do [ -S "$XDG_RUNTIME_DIR/wayland-kde" ] && break; sleep 0.5; done
sleep 2
kill -0 $kwin 2>/dev/null || { wait $kwin; echo "kwin ended early with $?"; tail -5 "$OUT/kwin.log"; exit 1; }
export WAYLAND_DISPLAY=wayland-kde
# KWin only tells its children where XWayland is.
xpid=$(pgrep -P $kwin -x Xwayland || pgrep -x Xwayland | head -1)
export DISPLAY=$(tr "\0" "\n" < /proc/$xpid/cmdline | grep -m1 "^:")
export XAUTHORITY=$(tr "\0" "\n" < /proc/$xpid/cmdline | grep -A1 "^-auth" | tail -1)
echo "display $DISPLAY"
dbus-update-activation-environment WAYLAND_DISPLAY DISPLAY XAUTHORITY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE KDE_SESSION_VERSION QT_QUICK_BACKEND
timeout ${LIMIT:-150} "$@"; code=$?
kill $kwin; exit $code' _ "$@"
