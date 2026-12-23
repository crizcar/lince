#!/bin/bash
# Builds lince.app for Apple silicon and Intel, and packs it.
#
#   packaging/macos/build.sh [output folder, default: dist]
#
# Leaves lince.app, lince-v<version>-universal-macos.tar.gz (what install.sh
# downloads) and lince-v<version>-universal-macos.dmg in the output folder.
# Needs macOS with the Xcode command line tools, and rustup.
#
# The signature is ad-hoc: it has no developer behind it, but without one Apple
# silicon runs nothing at all.
set -euo pipefail

cd "$(dirname "$0")/../.."
here=packaging/macos
out=${1:-dist}
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
name=lince-v$version-universal-macos
targets=(aarch64-apple-darwin x86_64-apple-darwin)

# The oldest macOS lince starts on. Info.plist gets the same number.
export MACOSX_DEPLOYMENT_TARGET=13.0
# No `._file` companions in the archive.
export COPYFILE_DISABLE=1

rustup target add "${targets[@]}"
cargo build --release --locked -p lince "${targets[@]/#/--target=}"

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
mkdir -p "$out"
rm -rf "${out:?}/lince.app" "${out:?}/${name:?}.tar.gz" "${out:?}/${name:?}.dmg"

app=$work/$name/lince.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create -output "$app/Contents/MacOS/lince" \
    target/aarch64-apple-darwin/release/lince target/x86_64-apple-darwin/release/lince
sed -e "s/@VERSION@/$version/" -e "s/@MINIMUM@/$MACOSX_DEPLOYMENT_TARGET/" \
    $here/Info.plist >"$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"
cp -R $here/en.lproj $here/es.lproj "$app/Contents/Resources/"
cp LICENSE "$app/Contents/Resources/"
python3 packaging/licenses.py aarch64-apple-darwin >"$app/Contents/Resources/THIRD-PARTY-LICENSES.txt"

iconset=$work/lince.iconset
mkdir "$iconset"
for side in 16 32 128 256 512; do
    sips -z $side $side $here/icon.png --out "$iconset/icon_${side}x$side.png" >/dev/null
    sips -z $((side * 2)) $((side * 2)) $here/icon.png --out "$iconset/icon_${side}x$side@2x.png" >/dev/null
done
iconutil -c icns -o "$app/Contents/Resources/lince.icns" "$iconset"

# The hardened runtime keeps other programs from loading code into lince and
# so using the permissions the user gave it.
xattr -cr "$app"
codesign --force --sign - --options runtime "$app"
codesign --verify --strict "$app"

tar -czf "$out/$name.tar.gz" -C "$work" "$name"

ln -s /Applications "$work/$name/Applications"
cp $here/read-me.txt "$work/$name/Read me - Léeme.txt"
hdiutil create -quiet -fs HFS+ -volname lince -srcfolder "$work/$name" -format UDZO "$out/$name.dmg"
codesign --force --sign - "$out/$name.dmg"

ditto "$app" "$out/lince.app"
ls -l "$out"
