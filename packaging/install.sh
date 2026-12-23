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

# install_macos <folder with the extracted files>
install_macos() {
    die "not implemented yet."
}

uninstall_macos() {
    die "not implemented yet."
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
