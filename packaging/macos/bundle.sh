#!/bin/sh
# Construit Tenet.app (tenet et tenet-mago universels arm64 + x86_64), puis le .dmg et le .zip.
# Sur un Mac (runner GitHub macos-14) :
#   packaging/macos/bundle.sh <version> <dossier des binaires arm64> <dossier des binaires x86_64>
# Demande rsvg-convert (brew install librsvg) pour l'icône, iconutil, lipo, hdiutil, codesign.
set -eu
version="$1"
arm="$2"
x86="$3"
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
out="$root/dist"
app="$out/Tenet.app"

rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
for bin in tenet tenet-mago; do
    lipo -create "$arm/$bin" "$x86/$bin" -output "$app/Contents/MacOS/$bin"
done
sed "s/@VERSION@/$version/g" "$here/Info.plist" > "$app/Contents/Info.plist"
printf 'APPL????' > "$app/Contents/PkgInfo"

# L'icône : toutes les tailles d'un .iconset, rendues depuis le SVG, puis iconutil.
iconset="$out/tenet.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    rsvg-convert -w "$size" -h "$size" "$root/packaging/tenet.svg" -o "$iconset/icon_${size}x${size}.png"
    double=$((size * 2))
    rsvg-convert -w "$double" -h "$double" "$root/packaging/tenet.svg" -o "$iconset/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/tenet.icns"
rm -rf "$iconset"

# Signature « ad hoc » : sans identité de développeur, mais l'application reste lançable sur
# Apple Silicon (Gatekeeper demande tout de même une confirmation, voir packaging/README.md).
codesign --force --deep --sign - "$app"

name="tenet-$version-macos-universal"
(cd "$out" && ditto -c -k --keepParent Tenet.app "$name.zip")
staging="$out/dmg"
mkdir -p "$staging"
cp -R "$app" "$staging/"
ln -s /Applications "$staging/Applications"
hdiutil create -volname "Tenet $version" -srcfolder "$staging" -ov -format UDZO "$out/$name.dmg"
rm -rf "$staging"
(cd "$out" && shasum -a 256 "$name.zip" > "$name.zip.sha256" && shasum -a 256 "$name.dmg" > "$name.dmg.sha256")
echo "$out/$name.dmg"
