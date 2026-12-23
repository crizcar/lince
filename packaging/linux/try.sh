#!/bin/sh
# Tests install.sh and the packages inside a container, as root. The files of
# dist/ are in /dist and also served at http://127.0.0.1:8000.

set -eu

installer() { sh /dist/install.sh "$@"; }
fail() { echo "FAILED: $*" >&2 && exit 1; }
export LINCE_BASE_URL=http://127.0.0.1:8000

if ! command -v curl >/dev/null && ! command -v wget >/dev/null; then
    # Said clearly when there is nothing to download with.
    installer 2>&1 | grep "curl or wget" || fail "no message about curl"
    if grep -q "VERSION=.*buster" /etc/os-release; then
        # Its packages moved to the archive.
        sed -i 's/deb.debian.org/archive.debian.org/; s/security.debian.org/archive.debian.org/' /etc/apt/sources.list
    fi
    apt-get update -q >/dev/null && apt-get install -qy curl >/dev/null
fi
command -v tar >/dev/null || {
    dnf install -qy tar || zypper -q install -y tar gzip
} >/dev/null

echo "--- install, twice"
export HOME="/tmp/my home"
mkdir -p "$HOME"
bin="$HOME/.local/bin/lince"
cat /dist/install.sh | sh
"$bin" --version
grep "^Exec=\"$bin\" --toggle$" "$HOME/.local/share/applications/lince.desktop"
LC_ALL=es_CL.UTF-8 sh /dist/install.sh | grep "quedó instalado"
[ -z "$(find "$HOME" -name '*.new')" ] || fail "left something behind"

echo "--- replaces one that is running"
cp "$(command -v sleep)" /tmp/sleep
rm "$bin" && cp /tmp/sleep "$bin"
if "$bin" 0 2>/dev/null; then
    "$bin" 300 &
    running=$!
    installer
    if kill -0 $running 2>/dev/null && ! grep -q "State:.Z" /proc/$running/status; then
        fail "the old one is still running"
    fi
    "$bin" --version
fi

echo "--- a damaged download installs nothing"
mkdir /tmp/bad
sed 's/^[0-9a-f]\{8\}/00000000/' /dist/SHA256SUMS >/tmp/bad/SHA256SUMS
cp /dist/*.tar.gz /tmp/bad/
if command -v curl >/dev/null; then
    before=$(ls -l "$bin")
    if LINCE_BASE_URL=file:///tmp/bad sh /dist/install.sh; then fail "installed a damaged file"; fi
    [ "$before" = "$(ls -l "$bin")" ] || fail "changed the installed one"
fi

echo "--- uninstall"
mkdir -p "$HOME/.config/lince" "$HOME/.cache/lince"
installer --uninstall
[ -d "$HOME/.config/lince" ] || fail "removed the settings"
left=$(find "$HOME" -type f)
[ -z "$left" ] || fail "left files: $left"
installer --uninstall | grep "not installed"

echo "--- packages"
if command -v dpkg >/dev/null; then
    dpkg -i /dist/lince-*.deb
elif command -v dnf >/dev/null; then
    dnf install -qy /dist/lince-*.rpm
elif command -v rpm >/dev/null; then
    rpm -i --nodeps /dist/lince-*.rpm
else
    echo "none for this system" && exit 0
fi
lince --version
[ -f /usr/share/applications/lince.desktop ] || fail "no menu entry"
if installer; then fail "installed over the package"; fi
if command -v dpkg >/dev/null; then dpkg -r lince; else rpm -e lince; fi
[ ! -e /usr/bin/lince ] || fail "the package left the program"
echo "all good"
