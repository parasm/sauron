#!/bin/bash
# Installs Sauron for macOS (the counterpart of install.ps1): builds it, copies Sauron.app to
# /Applications (or ~/Applications when that isn't writable) and starts it in the background.
#
#   scripts/install.sh               build, install and start
#   scripts/install.sh --no-build    install the existing target/release/sauron
#   scripts/install.sh --no-launch   don't start it
#   scripts/install.sh --uninstall   remove the app and its login item
#
# Settings stay in ~/Library/Application Support/Sauron and are never touched.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
id=io.github.parasm.sauron
agents="${HOME:?}/Library/LaunchAgents"
launch=1 uninstall=0 package=(--no-zip)
for arg in "$@"; do
    case "$arg" in
        --no-build) package+=(--no-build) ;;
        --no-launch) launch=0 ;;
        --uninstall) uninstall=1 ;;
        *) echo "unknown option: $arg" >&2; exit 2 ;;
    esac
done

if [ -w /Applications ]; then folder=/Applications; else folder="${HOME:?}/Applications"; fi
dest="$folder/Sauron.app"

# Only ever ours: another app that happens to be called Sauron is left alone.
is_ours() { [ "$(/usr/bin/plutil -extract CFBundleIdentifier raw "$1/Contents/Info.plist" 2>/dev/null)" = "$id" ]; }
if [ -e "$dest" ] && ! is_ours "$dest"; then
    echo "$dest is a different app; not touching it." >&2
    exit 1
fi

stop_sauron() {
    pkill -f "^$dest/Contents/MacOS/sauron" || return 0
    for _ in $(seq 50); do
        pgrep -f "^$dest/Contents/MacOS/sauron" >/dev/null || return 0
        sleep 0.1
    done
    echo "Sauron is still running; quit it from its menu bar icon and try again." >&2
    exit 1
}

if [ $uninstall = 1 ]; then
    stop_sauron
    rm -f "${agents:?}/${id:?}.plist"
    rm -rf "${folder:?}/Sauron.app"
    echo "Sauron uninstalled. Settings remain in ~/Library/Application Support/Sauron, and the keys"
    echo "for AI and the clipboard history in your Keychain (search it for \"sauron\")."
    exit 0
fi

"$repo/scripts/package.sh" "${package[@]}"
new="$repo/dist/Sauron.app"
mkdir -p "$folder"
# Copied completely before the old one goes, so that there is always a Sauron that works.
rm -rf "${folder:?}/.Sauron.app.new"
trap 'rm -rf "${folder:?}/.Sauron.app.new"' EXIT
/usr/bin/ditto "$new" "$folder/.Sauron.app.new"

# macOS gives permissions to whatever meets the "designated requirement" of the app that asked.
# For an ad-hoc signed app that is one exact build.
keeps_permissions=1
if [ -e "$dest" ]; then
    wanted="$(/usr/bin/codesign -d -r- "$dest" 2>/dev/null | sed -n 's/^.*designated => //p')" || true
    if [ -z "$wanted" ] || ! /usr/bin/codesign --verify -R="$wanted" "$new" 2>/dev/null; then keeps_permissions=0; fi
fi
stop_sauron
rm -rf "${folder:?}/Sauron.app"
mv "$folder/.Sauron.app.new" "$dest"
if [ $keeps_permissions = 0 ]; then
    # The old entries would still look switched on in System Settings but no longer work.
    for service in Accessibility AppleEvents ListenEvent ScreenCapture; do
        /usr/bin/tccutil reset "$service" "$id" >/dev/null 2>&1 || true
    done
    echo "This build needs its permissions again: System Settings → Privacy & Security → Accessibility."
fi
# Registers the sauron:// links.
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$dest"
echo "Installed to $dest"
if [ $launch = 1 ]; then
    /usr/bin/open -g "$dest" --args --hidden
    echo "Sauron is running in the menu bar. Press Option+Space to summon the Eye."
fi
