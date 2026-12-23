#!/bin/bash
# Installs the packages build.sh made, the way users do, and checks the result.
#
#   packaging/macos/test.sh [folder with the packages, default: dist]
#
# For test machines only: it installs, runs and removes lince.
set -uo pipefail

cd "$(dirname "$0")/../.."
dist=$(cd "${1:-dist}" && pwd)
failed=0
check() { # check <what> <command...>
    if "${@:2}" >/dev/null 2>&1; then echo "ok    $1"; else echo "FAIL  $1"; failed=1; fi
}
no() { ! "$@"; }
install() { sh packaging/install.sh "$@"; }
running() { pgrep -x lince; }
app=/Applications/lince.app
[ -d "$dist/lince.app" ] || tar -xzf "$dist"/*.tar.gz -C "$dist" --strip-components 1

release=$(mktemp -d)
cp "$dist"/*.tar.gz "$dist"/*.dmg "$release"
(cd "$release" && shasum -a 256 * >SHA256SUMS)
export LINCE_BASE_URL=file://$release

echo "--- package"
check "both processors" lipo "$dist/lince.app/Contents/MacOS/lince" -verify_arch arm64 x86_64
check "signature" codesign --verify --strict "$dist/lince.app"
check "nothing but system libraries" no sh -c \
    "otool -L '$dist/lince.app/Contents/MacOS/lince' | grep -v ':\$' | grep -v '^	/System/\|^	/usr/lib/'"
du -sh "$dist/lince.app"; ls -l "$dist"

echo "--- install"
install || failed=1
check "app is there" test -d "$app"
check "no quarantine mark" no xattr -p com.apple.quarantine "$app"
check "it runs" "$app/Contents/MacOS/lince" --version
sleep 6
check "it is open" running
first=$(running)
memory() { echo "memory, $1: $(footprint "$(running)" | grep -o 'Footprint: [0-9]* [KM]B')"; }
# The first run opens the window by itself, with the welcome.
memory "first run, window open"
screencapture -x installed.png
sleep 20
memory "same, files indexed"
screencapture -x settled.png
toggle() { "$app/Contents/MacOS/lince" --toggle; sleep 4; }
toggle
memory "window closed"
toggle
memory "window open again"
screencapture -x window.png
toggle
memory "window closed again"
echo "what macOS decided about its folders:"
log show --last 2m --style compact --predicate 'subsystem == "com.apple.TCC"' 2>/dev/null |
    grep -i "lince" | grep -i "SystemPolicy\|AUTHREQ_RESULT\|prompt" | cut -c 1-300 | tail -n 12
check "starts at login on request" "$app/Contents/MacOS/lince" --install-autostart
check "the request is there" ls "$HOME"/Library/LaunchAgents/io.github.crizcar.lince.plist

echo "--- install over it"
install || failed=1
sleep 3
check "it is open" running
check "it is a new one" test "$(running)" != "$first"
check "nothing left over" no ls -d /Applications/.lince-new.app

echo "--- damaged download"
sed -i '' 's/^[0-9a-f]\{8\}/00000000/' "$release/SHA256SUMS"
check "refused" no install
check "the installed one stays" test -d "$app"

echo "--- uninstall"
install --uninstall || failed=1
check "app is gone" no test -e "$app"
check "it is closed" no running
check "no start at login" no ls "$HOME"/Library/LaunchAgents/*lince*
install --uninstall || failed=1

rm -rf "${release:?}"
exit $failed
