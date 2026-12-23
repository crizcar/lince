#!/bin/bash
# Drives the real program on the runner and leaves screenshots in out/.
# Usage: run.sh <folder with the built binaries>
set -u
BIN=$1
OUT=$PWD/out
mkdir -p "$OUT" "$HOME/Applications"
APP=$HOME/Applications/lince.app
LINCE=$APP/Contents/MacOS/lince
shot() { screencapture -x "$OUT/$1.png"; }
mouse() { # a real click, not an accessibility one
  limit 10 osascript -l JavaScript -e "ObjC.import('CoreGraphics');
    for (const kind of [5, 1, 2]) {
      \$.CGEventPost(0, \$.CGEventCreateMouseEvent(\$(), kind, {x: $1, y: $2}, 0)); delay(0.1);
    }"
}
say() { echo "== $*"; }
front() { lsappinfo info -only name "$(lsappinfo front)"; }
limit() { perl -e 'alarm shift; exec @ARGV' "$@"; }
keys() { limit 10 osascript -e "tell application \"System Events\" to $1" 2>&1; }
mem() {
  local pid; pid=$(pgrep -x "${2:-lince}" | head -1)
  say "memory $1: $(footprint "$pid" 2>/dev/null | grep -m1 -i 'footprint:')"
  footprint "$pid" 2>/dev/null | sed -n '/Dirty/,$p' | head -24 >> "$OUT/memory.txt"
  echo "^^^ $1" >> "$OUT/memory.txt"
}

mkdir -p "$APP/Contents/MacOS"
sed 's/@VERSION@/0/; s/@MINIMUM@/13.0/' packaging/macos/Info.plist > "$APP/Contents/Info.plist"
cp "$BIN/lince" "$LINCE"
codesign -s - --force "$APP"

for theme in dark light; do
  "$BIN/examples/demo" --theme $theme --type a --down 1 --exit-after 5 & sleep 3.5; shot "demo-$theme"; wait
done
"$BIN/examples/demo" --theme light --exit-after 3 & sleep 2; shot demo-light-empty; wait
"$BIN/examples/demo" --theme dark --type zzz --status "Aún indexando archivos" --exit-after 4 & sleep 3; shot demo-dark-none; wait
"$BIN/examples/demo" --cycles 30 --exit-after 24 & sleep 5; mem "demo, few cycles" demo; sleep 16; mem "demo, 30 cycles" demo; wait

open -a TextEdit README.md; sleep 3
say "front before: $(front)"
open "$APP"; sleep 4
shot app-start
say "front after start: $(front)"
keys 'key code 53'; sleep 1; mem "started"
say "Option+Space"; keys 'key code 49 using option down'; sleep 1.5
shot app-open
say "front with the window open: $(front)"
keys 'keystroke "calc"'; sleep 2; shot app-calc
mem "window open"
say "Cmd+A, then dead key + a, Option+n + n"
keys 'keystroke "a" using command down'
keys 'key code 14 using option down'; sleep 0.5; shot app-composing
keys 'keystroke "a"'; keys 'key code 45 using option down'; keys 'keystroke "n"'; sleep 1; shot app-accents
say "Esc twice"; keys 'key code 53'; keys 'key code 53'; sleep 1; shot app-hidden
say "front after hiding: $(front)"
"$LINCE" --toggle; echo "exit $?"; sleep 1; shot app-toggle
say "click elsewhere: the window must close"; open -a Finder; sleep 1.5; shot app-lost-focus
open -a TextEdit; sleep 1
say "Enter opens the app"; "$LINCE" --toggle; sleep 1; keys 'keystroke "calculator"'; sleep 2; shot app-icons
keys 'key code 36'; sleep 2.5; say "front: $(front)"
say "a click on the first row opens it"; "$LINCE" --toggle; sleep 1; keys 'keystroke "calendar"'; sleep 2
at=$(limit 10 osascript -e 'tell application "System Events" to get position of window 1 of process "lince"')
echo "window at $at"; mouse $((${at%%,*} + 300)) $((${at##*, } + 94)); sleep 3; say "front: $(front)"
say "Cmd+C copies the path"; "$LINCE" --toggle; sleep 1; keys 'keystroke "calculator"'; sleep 1.5
keys 'keystroke "c" using command down'; sleep 1; say "clipboard: $(pbpaste)"
open -a TextEdit; sleep 1
say "screen search without the permission"; "$LINCE" --screen; sleep 4; shot app-permission
osascript -e 'quit app "System Settings"'; sleep 13
mem "idle after use"
say "SIGTERM"; pkill -TERM -x lince; sleep 1.5; pgrep -x lince && echo "STILL RUNNING" || echo "gone"

say "login item"
"$LINCE" --install-autostart; echo "exit $?"
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/io.github.crizcar.lince.plist; sleep 2
pgrep -lx lince || echo "NOT STARTED"
pkill -TERM -x lince
"$LINCE" --uninstall-autostart; echo "exit $?"
ls ~/Library/LaunchAgents
sleep 1

say "screen search, started from this shell"
"$LINCE" 2>"$OUT/lince.log" & sleep 2
mem "second start, quiet"
open "$APP"; sleep 1; say "menu"
limit 10 osascript -e 'tell application "System Events" to tell process "lince" to click menu bar item 1 of menu bar 1' & sleep 2
shot app-menu; keys 'key code 53'; sleep 0.5; wait %2 2>/dev/null
label() {
  say "Ctrl+M on $(front)"
  keys 'key code 46 using control down'; sleep "${2:-1.5}"
  shot "screen-$1"
}
open -a TextEdit; sleep 1; label TextEdit; keys 'key code 53'
open -a "System Settings"; sleep 4; label Settings; keys 'keystroke "as"'; sleep 1.5; shot screen-Settings-picked
open "$OUT"; sleep 2; label Finder; keys 'keystroke "s" using shift down'; sleep 1.5; shot screen-Finder-right; keys 'key code 53'
echo '<title>Page</title><h1>Page</h1><p><a href="#a">First link</a> <a href="#b">Second link</a></p><button>Button</button> <input value="Text"> <select><option>Choice</select><p style="margin-top:3000px"><a href="#c">Far below</a>' > "$OUT/page.html"
limit 20 open -a Safari "$OUT/page.html"; sleep 5; label Safari 2.5; keys 'key code 53'; sleep 1; label Safari-again; keys 'key code 53'
"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" --no-first-run --no-default-browser-check "file://$OUT/page.html" >/dev/null 2>&1 &
CHROME=$!; sleep 8
keys 'set frontmost of process "Google Chrome" to true'; sleep 1; label Chrome 3; keys 'key code 53'; kill $CHROME
sleep 11
mem "after screen search"
pkill -TERM -x lince; sleep 1
cat "$OUT/lince.log"
