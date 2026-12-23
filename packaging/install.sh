#!/bin/sh
# Installs lince for the current user on Linux and macOS. No sudo needed.
#
#   curl -fsSL https://raw.githubusercontent.com/crizcar/lince/main/packaging/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/crizcar/lince/main/packaging/install.sh | sh -s -- --uninstall
#
# LINCE_VERSION=v0.2.0   install that version instead of the latest
# LINCE_BASE_URL=...     take the files from another address (used by the tests)

set -eu

REPO="https://github.com/crizcar/lince"

say() { printf '%s\n' "$*"; }
die() {
    printf 'lince: %s\n' "$*" >&2
    exit 1
}
have() { command -v "$1" >/dev/null 2>&1; }

# fetch <url> <file>
fetch() {
    if have curl; then
        curl -fsSL --retry 3 -o "$2" "$1"
    elif have wget; then
        wget -q -O "$2" "$1"
    else
        die "curl or wget is needed to download lince."
    fi
}

# sha256 <file>: prints the hash
sha256() {
    if have sha256sum; then
        sha256sum "$1" | cut -d ' ' -f 1
    elif have shasum; then
        shasum -a 256 "$1" | cut -d ' ' -f 1
    else
        die "sha256sum or shasum is needed to check the download."
    fi
}

# --- Linux ---

# install_linux <folder with the extracted files>
install_linux() {
    die "not implemented yet."
}

uninstall_linux() {
    die "not implemented yet."
}

# --- end Linux ---

# --- macOS ---

# Closes the running lince and waits until it has saved its data.
stop_macos() {
    pkill -TERM -U "$(id -u)" -x lince || return 0
    tries=0
    while pgrep -U "$(id -u)" -x lince >/dev/null; do
        tries=$((tries + 1))
        if [ "$tries" -gt 50 ]; then
            pkill -KILL -U "$(id -u)" -x lince || true
            break
        fi
        sleep 0.2
    done
}

# is_our_app <app>: true if it is lince and we may replace it.
is_our_app() {
    [ -w "$1" ] && [ -w "$(dirname "$1")" ] &&
        grep -q 'io\.github\.crizcar\.lince' "$1/Contents/Info.plist" 2>/dev/null
}

# install_macos <folder with the extracted files>
install_macos() {
    system_version=$(sw_vers -productVersion)
    [ "${system_version%%.*}" -ge 13 ] ||
        die "lince needs macOS 13 or later, and this is $system_version."
    codesign --verify --strict "$1/lince.app" 2>/dev/null ||
        die "the downloaded app is damaged. Nothing was installed. Try again."

    # /Applications needs no password for administrators; others get their own.
    apps=/Applications
    if [ ! -w "$apps" ] || { [ -e "$apps/lince.app" ] && ! is_our_app "$apps/lince.app"; }; then
        apps=$HOME/Applications
        mkdir -p "$apps"
    fi
    app=$apps/lince.app
    if [ -e "$app" ] && ! is_our_app "$app"; then
        die "$app is something else. Move it away and try again."
    fi

    # Copied next to it first, so a full disk leaves the old one working.
    new=$apps/.lince-new.app
    rm -rf "${new:?}"
    if ! ditto "$1/lince.app" "$new"; then
        rm -rf "${new:?}"
        die "could not copy lince to $apps."
    fi
    stop_macos
    if ! rm -rf "${app:?}" || ! mv "$new" "$app"; then
        rm -rf "${new:?}"
        die "could not replace $app. Move it to the Trash and try again."
    fi
    # A copy left by an earlier install would start instead of this one.
    other=$HOME/Applications/lince.app
    if [ "$app" != "$other" ] && [ -e "$other" ] && is_our_app "$other"; then
        rm -rf "${other:?}"
    fi

    say "lince is installed in $apps."
    if open "$app"; then
        say "It is running: press Option+Space to search."
        say "macOS may ask for access to your Desktop, Documents and Downloads: lince"
        say "only lists file names. If you refuse, the rest works all the same."
    else
        say "Open it from there to start it."
    fi
}

uninstall_macos() {
    stop_macos
    removed=
    for app in /Applications/lince.app "$HOME/Applications/lince.app"; do
        [ -e "$app" ] || continue
        is_our_app "$app" || die "cannot remove $app. Move it to the Trash yourself."
        "$app/Contents/MacOS/lince" --uninstall-autostart >/dev/null 2>&1 || true
        rm -rf "${app:?}" || die "could not remove $app. Move it to the Trash yourself."
        removed=1
    done
    rm -rf "${HOME:?}/Library/Caches/lince"
    if [ -n "$removed" ]; then
        say "lince was removed."
    else
        say "lince is not installed."
    fi
    settings=$HOME/Library/Application\ Support/lince
    if [ -d "$settings" ]; then
        say "Your settings and history are still in $settings. Delete that folder if you do not want them."
    fi
}

# --- end macOS ---

# Sets `system` (linux, macos) and `suffix`, how the name of our file ends.
detect() {
    case "$(uname -s)" in
        Linux) system=linux ;;
        Darwin) system=macos ;;
        *) die "this script is for Linux and macOS. For Windows see $REPO" ;;
    esac
    case "$(uname -m)" in
        x86_64 | amd64) arch=x86_64 ;;
        aarch64 | arm64) arch=aarch64 ;;
        *) die "there is no lince for this processor ($(uname -m)), only for x86_64 and ARM64." ;;
    esac
    [ "$system" = macos ] && arch=universal
    suffix="-$arch-$system.tar.gz"
}

download_and_install() {
    if [ -n "${LINCE_BASE_URL:-}" ]; then
        base=$LINCE_BASE_URL
    elif [ -n "${LINCE_VERSION:-}" ]; then
        base="$REPO/releases/download/$LINCE_VERSION"
    else
        base="$REPO/releases/latest/download"
    fi

    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM

    say "Downloading lince..."
    fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS" ||
        die "could not download the list of files from $base. Check your connection and try again."
    # Lines are "<hash>  <file name>"; the name carries the version.
    line=$(grep -E "^[0-9a-f]{64} [ *]lince-v[0-9A-Za-z.+-]*$suffix\$" "$tmp/SHA256SUMS" | head -n 1) || true
    [ -n "$line" ] || die "this version has no file for your system (lince-*$suffix)."
    expected=${line%% *}
    file=${line##*[ *]}
    fetch "$base/$file" "$tmp/$file" || die "could not download $file. Try again."
    [ "$(sha256 "$tmp/$file")" = "$expected" ] ||
        die "the download is damaged (its SHA-256 does not match). Nothing was installed. Try again."

    mkdir "$tmp/files"
    tar -xzf "$tmp/$file" -C "$tmp/files" || die "could not extract $file."
    # Everything is inside one folder named like the file.
    "install_$system" "$tmp/files/${file%.tar.gz}"
}

# Called on the last line, so a download cut short runs nothing.
main() {
    detect
    case "${1:-}" in
        "") download_and_install ;;
        --uninstall) "uninstall_$system" ;;
        *) die "unknown option $1. Use --uninstall or nothing." ;;
    esac
}

main "$@"
