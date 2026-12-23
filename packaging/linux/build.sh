#!/bin/sh
# Builds lince for the processor this runs on and makes its Linux packages:
#
#   packaging/linux/build.sh [folder]     (default: dist)
#
# lince-v<version>-<arch>-linux.tar.gz, .deb and .rpm. The program is linked
# statically with musl, so one file runs on every distribution.
# Needs cargo, python3, dpkg-deb and rpmbuild.

set -eu

cd "$(dirname "$0")/../.."
out=${1:-dist}
mkdir -p "$out"
out=$(cd "$out" && pwd)

arch=$(uname -m)
case "$arch" in
    x86_64) deb_arch=amd64 ;;
    aarch64) deb_arch=arm64 ;;
    *) echo "build.sh: $arch is not supported" >&2 && exit 1 ;;
esac
target="$arch-unknown-linux-musl"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
name="lince-v$version-$arch-linux"

rustup target add "$target"
cargo build --release --locked -p lince --target "$target"
bin="target/$target/release/lince"
"$bin" --version

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
python3 packaging/licenses.py "$target" >"$work/THIRD-PARTY-LICENSES.txt"

# --- tar.gz, which install.sh uses ---
files="$work/$name"
mkdir "$files"
install -m 755 "$bin" "$files/lince"
install -m 644 packaging/linux/lince.desktop packaging/linux/lince-*.png \
    README.md README.es.md LICENSE "$work/THIRD-PARTY-LICENSES.txt" "$files/"
tar -C "$work" --owner=0 --group=0 --numeric-owner -czf "$out/$name.tar.gz" "$name"

# --- What both packages install ---
root="$work/root"
install -D -m 755 "$bin" "$root/usr/bin/lince"
install -D -m 644 packaging/linux/lince.desktop "$root/usr/share/applications/lince.desktop"
for size in 48 128 256; do
    install -D -m 644 "packaging/linux/lince-$size.png" \
        "$root/usr/share/icons/hicolor/${size}x$size/apps/lince.png"
done
doc="$root/usr/share/doc/lince"
install -D -m 644 README.md "$doc/README.md"
install -m 644 README.es.md "$work/THIRD-PARTY-LICENSES.txt" "$doc/"
install -m 644 LICENSE "$doc/copyright"

# --- deb ---
deb="$work/deb"
cp -a "$root" "$deb"
mkdir "$deb/DEBIAN"
cat >"$deb/DEBIAN/control" <<END
Package: lince
Version: $version
Architecture: $deb_arch
Maintainer: lince contributors <crizcar@users.noreply.github.com>
Installed-Size: $(du -sk "$root" | cut -f 1)
Recommends: xdg-utils
Section: utils
Priority: optional
Homepage: https://github.com/crizcar/lince
Description: fast, low-memory app and file launcher
 Press a shortcut, type a few letters and open any app or file.
 No network access and no telemetry.
END
dpkg-deb --root-owner-group -Zxz --build "$deb" "$out/$name.deb" >/dev/null

# --- rpm ---
cat >"$work/lince.spec" <<END
Name: lince
Version: $version
Release: 1
Summary: Fast, low-memory app and file launcher
License: GPL-3.0-only
URL: https://github.com/crizcar/lince
Recommends: xdg-utils
AutoReqProv: no

%description
Press a shortcut, type a few letters and open any app or file.
No network access and no telemetry.

%install
cp -a $root/. %{buildroot}/

%files
/usr/bin/lince
/usr/share/applications/lince.desktop
/usr/share/icons/hicolor/*/apps/lince.png
/usr/share/doc/lince
END
rpmbuild -bb --quiet --target "$arch" \
    --define "_topdir $work/rpm" --define "_rpmdir $work/rpms" \
    --define "_build_id_links none" --define "__os_install_post %{nil}" \
    --define "debug_package %{nil}" --define "_binary_payload w9.gzdio" \
    "$work/lince.spec"
mv "$work/rpms/$arch"/lince-*.rpm "$out/$name.rpm"

ls -l "$out"
