#!/bin/bash
# Builds a release and packs Sauron.app for macOS into dist/ (the counterpart of package.ps1).
#
#   scripts/package.sh              build and pack dist/Sauron.app and a zip of it
#   scripts/package.sh --no-build   pack the existing target/release/sauron
#   scripts/package.sh --no-zip     only dist/Sauron.app (what install.sh uses)
#
# Signing: set SAURON_SIGN_IDENTITY to the name of a code signing certificate in your
# keychain to sign with it. Without one the app is signed "ad hoc", which is enough to run it
# on the Mac it was built on, but macOS then treats every build as a new app: permissions
# (Accessibility, Automation) and saved AI keys have to be allowed again after each update.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
build=1 zip=1
for arg in "$@"; do
    case "$arg" in
        --no-build) build=0 ;;
        --no-zip) zip=0 ;;
        *) echo "unknown option: $arg" >&2; exit 2 ;;
    esac
done

version="$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' "$repo/Cargo.toml" | head -1)"
[ -n "$version" ] || { echo "could not read the version from Cargo.toml" >&2; exit 1; }
export MACOSX_DEPLOYMENT_TARGET=13.0
if [ $build = 1 ]; then
    command -v cargo >/dev/null || PATH="$HOME/.cargo/bin:$PATH"
    echo "Building Sauron $version (release)..."
    # Where the lines below look for it, even if CARGO_TARGET_DIR or a cargo config says otherwise.
    cargo build --release --manifest-path "$repo/Cargo.toml" --target-dir "$repo/target"
fi
exe="$repo/target/release/sauron"
[ -x "$exe" ] || { echo "missing $exe (build first, or drop --no-build)" >&2; exit 1; }

dist="$repo/dist"
app="$dist/Sauron.app"
mkdir -p "$dist"
rm -rf "${dist:?}/Sauron.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$exe" "$app/Contents/MacOS/sauron"
cp "$repo/LICENSE" "$app/Contents/Resources/"
cp "$repo/packaging/macos/Info.plist" "$app/Contents/Info.plist"
/usr/bin/plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
/usr/bin/plutil -replace CFBundleVersion -string "$version" "$app/Contents/Info.plist"
printf 'APPL????' > "$app/Contents/PkgInfo"
if [ -d "$repo/assets/eye" ]; then cp -R "$repo/assets/eye" "$app/Contents/Resources/eye"; fi

# iconutil wants a folder of PNGs; target/ is git-ignored and overwritten each time.
iconset="$repo/target/sauron.iconset"
"$exe" --write-icon "$iconset"
/usr/bin/iconutil -c icns "$iconset" -o "$app/Contents/Resources/sauron.icns"

identity="${SAURON_SIGN_IDENTITY:--}"
# The hardened runtime keeps other programs from loading their code into Sauron, which would give
# them its permissions and the keys it saved.
/usr/bin/codesign --force --sign "$identity" --identifier io.github.parasm.sauron \
    --options runtime --entitlements "$repo/packaging/macos/Sauron.entitlements" "$app"
/usr/bin/codesign --verify --strict "$app"
signature="$(/usr/bin/codesign -dvv "$app" 2>&1)"
[[ "$signature" =~ flags=[^$'\n']*runtime ]] || { echo "the hardened runtime is missing from the signature" >&2; exit 1; }

echo "Packaged Sauron $version"
echo "  app  $(du -sh "$app" | cut -f1)  $app"
if [ $zip = 1 ]; then
    name="Sauron-$version-macos-$(uname -m).zip"
    # ditto replaces an existing archive.
    /usr/bin/ditto -c -k --keepParent "$app" "$dist/$name"
    # One line per package, next to the Windows one if both were built here.
    touch "$dist/SHA256SUMS.txt"
    { grep -v " $name\$" "$dist/SHA256SUMS.txt" || true; (cd "$dist" && shasum -a 256 "$name"); } > "$dist/SHA256SUMS.new"
    mv "$dist/SHA256SUMS.new" "$dist/SHA256SUMS.txt"
    echo "  zip  $(du -sh "$dist/$name" | cut -f1)  $dist/$name"
fi
if [ "$identity" = "-" ]; then
    echo "Signed ad hoc: other Macs will refuse to open it without an extra confirmation."
fi
