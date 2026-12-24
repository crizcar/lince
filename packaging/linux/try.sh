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
if ! command -v tar >/dev/null; then
    if command -v dnf >/dev/null; then
        dnf install -qy tar >/dev/null
    else
        # openSUSE. Not with zypper, which first downloads the catalogs of
        # every repository: hundreds of MB, more than 10 minutes at times.
        oss="http://download.opensuse.org/distribution/leap/15.6/repo/oss/$(uname -m)/"
        for tool in tar gzip; do
            command -v $tool >/dev/null && continue
            file=$(curl -fsSL --retry 3 "$oss?P=$tool-1*" | grep -o "$tool-1[^\"<> ]*\.rpm" | head -n 1)
            curl -fsSL --retry 3 -o "/tmp/$tool.rpm" "$oss$file"
            rpm -i --nodeps "/tmp/$tool.rpm"
        done
    fi
fi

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
# A shell in its place, as `sleep` does not work under another name everywhere.
rm "$bin" && cp "$(command -v sh)" "$bin"
if "$bin" -c : 2>/dev/null; then
    "$bin" -c 'sleep 300; :' &
    running=$!
    sleep 1
    installer
    if kill -0 $running 2>/dev/null && ! grep -q "State:.Z" /proc/$running/status; then
        fail "the old one is still running"
    fi
else
    echo "not tested: the shell of this system does not work under another name"
    installer
fi
"$bin" --version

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

echo "--- uninstall one that no longer runs"
installer
[ -f "$HOME/.config/autostart/lince.desktop" ] || fail "it does not start at login"
echo damaged >"$bin"
installer --uninstall
left=$(find "$HOME" -type f)
[ -z "$left" ] || fail "left files: $left"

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
