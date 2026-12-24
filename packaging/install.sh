#!/bin/sh
# Installs lince for the current user on Linux and macOS. No sudo needed.
#
#   curl -fsSL https://github.com/crizcar/lince/releases/latest/download/install.sh | sh
#   curl -fsSL https://github.com/crizcar/lince/releases/latest/download/install.sh | sh -s -- --uninstall
#
# LINCE_VERSION=v0.2.0   install that version instead of the latest
# LINCE_BASE_URL=...     take the files from another address (used by the tests)

set -eu

REPO="https://github.com/crizcar/lince"

case "${LC_ALL:-${LC_MESSAGES:-${LANG:-}}}" in
    es*) spanish=1 ;;
    *) spanish= ;;
esac

# text <English> [Spanish]: the one for the user
text() {
    if [ -n "$spanish" ] && [ $# -gt 1 ]; then
        printf '%s\n' "$2"
    else
        printf '%s\n' "$1"
    fi
}
# Both take the message in English and, optionally, in Spanish.
say() { text "$@"; }
die() {
    printf 'lince: ' >&2
    text "$@" >&2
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
        die "curl or wget is needed to download lince." \
            "se necesita curl o wget para descargar lince."
    fi
}

# sha256 <file>: prints the hash
sha256() {
    if have sha256sum; then
        sha256sum "$1" | cut -d ' ' -f 1
    elif have shasum; then
        shasum -a 256 "$1" | cut -d ' ' -f 1
    else
        die "sha256sum or shasum is needed to check the download." \
            "se necesita sha256sum o shasum para comprobar la descarga."
    fi
}

# --- Linux ---

linux_paths() {
    [ -n "${HOME:-}" ] || die "HOME is not set." "HOME no está definida."
    # Under sudo the files would end up in the wrong place, or not be yours.
    if [ -n "${SUDO_USER:-}" ] && [ "$(id -u)" = 0 ]; then
        die "run this without sudo: lince is installed only for you." \
            "ejecuta esto sin sudo: lince se instala solo para ti."
    fi
    bin="$HOME/.local/bin/lince"
    data="${XDG_DATA_HOME:-$HOME/.local/share}"
    entry="$data/applications/lince.desktop"
    icons="$data/icons/hicolor"
    docs="$data/doc/lince"
}

# Ends the lince that was installed here, if it is running.
stop_linux() {
    pids=
    for exe in /proc/[0-9]*/exe; do
        case "$(readlink "$exe" 2>/dev/null)" in
            "$bin" | "$bin (deleted)")
                pid=${exe#/proc/}
                pids="$pids ${pid%/exe}"
                ;;
        esac
    done
    [ -n "$pids" ] || return 0
    # shellcheck disable=SC2086 # several numbers
    kill $pids 2>/dev/null || true
    tries=0
    # shellcheck disable=SC2086
    while kill -0 $pids 2>/dev/null && [ $tries -lt 5 ]; do
        sleep 1
        tries=$((tries + 1))
    done
}

update_menu_linux() {
    if have update-desktop-database; then
        update-desktop-database -q "$data/applications" 2>/dev/null || true
    fi
}

# install_linux <folder with the extracted files>
install_linux() {
    linux_paths
    if [ -x /usr/bin/lince ]; then
        die "lince is already installed on this system by a package. Update it with your package manager, or remove that package first." \
            "lince ya está instalado en este sistema con un paquete. Actualízalo con tu gestor de paquetes, o quita antes ese paquete."
    fi
    "$1/lince" --version >/dev/null 2>&1 ||
        die "this lince does not run on your system. Nothing was installed." \
            "este lince no funciona en tu sistema. No se instaló nada."
    stop_linux
    mkdir -p "$HOME/.local/bin" "$data/applications" "$docs"
    # Copied next to it and then renamed: never half written.
    cp "$1/lince" "$bin.new"
    chmod 755 "$bin.new"
    mv -f "$bin.new" "$bin"
    for size in 48 128 256; do
        mkdir -p "$icons/${size}x$size/apps"
        cp "$1/lince-$size.png" "$icons/${size}x$size/apps/lince.png"
    done
    cp "$1/LICENSE" "$1/THIRD-PARTY-LICENSES.txt" "$docs/"
    # The full path, as ~/.local/bin may not be in the PATH of the desktop.
    while IFS= read -r line; do
        case "$line" in
            Exec=lince*) printf 'Exec="%s"%s\n' "$bin" "${line#Exec=lince}" ;;
            *) printf '%s\n' "$line" ;;
        esac
    done <"$1/lince.desktop" >"$entry"
    update_menu_linux
    say "lince is installed in $bin" "lince quedó instalado en $bin"

    if [ -n "${LINCE_NO_START:-}" ]; then
        return 0
    fi
    if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
        # On its own, so that it goes on when this terminal is closed.
        if have setsid; then
            setsid "$bin" </dev/null >/dev/null 2>&1 &
        else
            nohup "$bin" </dev/null >/dev/null 2>&1 &
        fi
    fi
    say "Open it from the applications menu." "Ábrelo desde el menú de aplicaciones."
    if "$bin" --install-autostart >/dev/null 2>&1; then
        say "It will also start when you log in." "También partirá al iniciar sesión."
    fi
}

uninstall_linux() {
    linux_paths
    if [ ! -e "$bin" ] && [ ! -e "$entry" ]; then
        if [ -x /usr/bin/lince ]; then
            die "lince was installed by a package. Remove it with your package manager." \
                "lince se instaló con un paquete. Quítalo con tu gestor de paquetes."
        fi
        say "lince is not installed." "lince no está instalado."
        return 0
    fi
    stop_linux
    if [ -x "$bin" ]; then
        "$bin" --uninstall-autostart >/dev/null 2>&1 || true
    fi
    # The autostart file by hand too: a damaged lince cannot remove it.
    rm -f "$bin" "$bin.new" "$entry" "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/lince.desktop"
    for size in 48 128 256; do
        rm -f "$icons/${size}x$size/apps/lince.png"
    done
    rm -f "$docs/LICENSE" "$docs/THIRD-PARTY-LICENSES.txt"
    rmdir "$docs" 2>/dev/null || true
    # Only what lince can make again.
    rm -rf "${XDG_CACHE_HOME:-$HOME/.cache}/lince"
    update_menu_linux
    say "lince was removed." "lince se quitó."
    for left in "${XDG_CONFIG_HOME:-$HOME/.config}/lince" "${XDG_STATE_HOME:-$HOME/.local/state}/lince"; do
        [ -d "$left" ] || continue
        say "Your settings or history are still in $left. Delete that folder if you do not want them." \
            "Tu configuración o tu historial siguen en $left. Borra esa carpeta si no los quieres."
    done
}

# --- end Linux ---

# --- macOS ---

if [ "$(uname -s)" = Darwin ]; then
    # Terminals there set LANG after the region, or not at all.
    case "$(defaults read -g AppleLanguages 2>/dev/null | sed -n 2p)" in
        *[!a-z]es[!a-z]*) spanish=1 ;;
        *[a-z]*) spanish= ;;
    esac
fi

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
        die "lince needs macOS 13 or later, and this is $system_version." \
            "lince necesita macOS 13 o posterior, y este es $system_version."
    codesign --verify --strict "$1/lince.app" 2>/dev/null ||
        die "the downloaded app is damaged. Nothing was installed. Try again." \
            "la app descargada está dañada. No se instaló nada. Inténtalo de nuevo."

    # /Applications needs no password for administrators; others get their own.
    apps=/Applications
    if [ ! -w "$apps" ] || { [ -e "$apps/lince.app" ] && ! is_our_app "$apps/lince.app"; }; then
        apps=${HOME:?}/Applications
        mkdir -p "$apps"
    fi
    app=$apps/lince.app
    if [ -e "$app" ] && ! is_our_app "$app"; then
        die "$app is something else. Move it away and try again." \
            "$app es otra cosa. Muévela a otro lugar e inténtalo de nuevo."
    fi

    # Copied next to it first, so a full disk leaves the old one working.
    new=$apps/.lince-new.app
    rm -rf "${new:?}"
    if ! ditto "$1/lince.app" "$new"; then
        rm -rf "${new:?}"
        die "could not copy lince to $apps." "no se pudo copiar lince a $apps."
    fi
    stop_macos
    if ! rm -rf "${app:?}" || ! mv "$new" "$app"; then
        rm -rf "${new:?}"
        die "could not replace $app. Move it to the Trash and try again." \
            "no se pudo reemplazar $app. Muévela a la Papelera e inténtalo de nuevo."
    fi
    # A copy left by an earlier install would start instead of this one.
    other=${HOME:?}/Applications/lince.app
    if [ "$app" != "$other" ] && [ -e "$other" ] && is_our_app "$other"; then
        rm -rf "${other:?}"
    fi

    say "lince is installed in $apps." "lince quedó instalado en $apps."
    if open "$app"; then
        say "It is running: press Option+Space to search." \
            "Ya está abierto: presiona Opción+Espacio para buscar."
        say "macOS may ask for access to your Desktop, Documents and Downloads: lince only lists file names. If you refuse, the rest works all the same." \
            "macOS puede pedirte acceso a Escritorio, Documentos y Descargas: lince solo anota los nombres de los archivos. Si no lo das, el resto funciona igual."
    else
        say "Open it from there to start it." "Ábrelo desde ahí."
    fi
}

uninstall_macos() {
    stop_macos
    removed=
    for app in /Applications/lince.app "${HOME:?}/Applications/lince.app"; do
        [ -e "$app" ] || continue
        is_our_app "$app" ||
            die "cannot remove $app. Move it to the Trash yourself." \
                "no se puede quitar $app. Muévela tú a la Papelera."
        "$app/Contents/MacOS/lince" --uninstall-autostart >/dev/null 2>&1 || true
        rm -rf "${app:?}" ||
            die "could not remove $app. Move it to the Trash yourself." \
                "no se pudo quitar $app. Muévela tú a la Papelera."
        removed=1
    done
    rm -rf "${HOME:?}/Library/Caches/lince"
    if [ -n "$removed" ]; then
        say "lince was removed." "lince se desinstaló."
    else
        say "lince is not installed." "lince no está instalado."
    fi
    settings="$HOME/Library/Application Support/lince"
    if [ -d "$settings" ]; then
        say "Your settings and history are still in $settings. Delete that folder if you do not want them." \
            "Tu configuración e historial siguen en $settings. Borra esa carpeta si no los quieres."
    fi
}

# --- end macOS ---

# Sets `system` (linux, macos) and `suffix`, how the name of our file ends.
detect() {
    case "$(uname -s)" in
        Linux) system=linux ;;
        Darwin) system=macos ;;
        *) die "this script is for Linux and macOS. For Windows see $REPO" \
            "esto es para Linux y macOS. Para Windows, mira $REPO" ;;
    esac
    case "$(uname -m)" in
        x86_64 | amd64) arch=x86_64 ;;
        aarch64 | arm64) arch=aarch64 ;;
        *) die "there is no lince for this processor ($(uname -m)), only for x86_64 and ARM64." \
            "no hay lince para este procesador ($(uname -m)), solo para x86_64 y ARM64." ;;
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

    say "Downloading lince..." \
            "Descargando lince..."
    fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS" ||
        die "could not download the list of files from $base. Check your connection and try again." \
            "no se pudo descargar la lista de archivos desde $base. Revisa tu conexión e inténtalo de nuevo."
    # Lines are "<hash>  <file name>"; the name carries the version.
    line=$(grep -E "^[0-9a-f]{64} [ *]lince-v[0-9A-Za-z.+-]*$suffix\$" "$tmp/SHA256SUMS" | head -n 1) || true
    [ -n "$line" ] || die "this version has no file for your system (lince-*$suffix)." \
            "esta versión no tiene un archivo para tu sistema (lince-*$suffix)."
    expected=${line%% *}
    file=${line##*[ *]}
    fetch "$base/$file" "$tmp/$file" || die "could not download $file. Try again." \
            "no se pudo descargar $file. Inténtalo de nuevo."
    [ "$(sha256 "$tmp/$file")" = "$expected" ] ||
        die "the download is damaged (its SHA-256 does not match). Nothing was installed. Try again." \
            "la descarga está dañada (su SHA-256 no coincide). No se instaló nada. Inténtalo de nuevo."

    mkdir "$tmp/files"
    tar -xzf "$tmp/$file" -C "$tmp/files" || die "could not extract $file." \
            "no se pudo extraer $file."
    # Everything is inside one folder named like the file.
    "install_$system" "$tmp/files/${file%.tar.gz}"
}

# Called on the last line, so a download cut short runs nothing.
main() {
    detect
    case "${1:-}" in
        "") download_and_install ;;
        --uninstall) "uninstall_$system" ;;
        *) die "unknown option $1. Use --uninstall or nothing." \
            "opción desconocida: $1. Usa --uninstall o nada." ;;
    esac
}

main "$@"
