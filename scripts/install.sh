#!/bin/sh
# First install (or repair) of the daily Firdock: copies the latest release from the feed folder into
# /Applications. After that, Firdock updates itself: never run this to "update" it.
#
#   ./scripts/install.sh            install if Firdock isn't there yet
#   ./scripts/install.sh --repair   replace the installed app with the latest release
set -e
cd "$(dirname "$0")/.."
DIST="${FIRDOCK_DIST:-dist}"
DEST="${FIRDOCK_APPS:-/Applications}/Firdock.app"

[ -f "$DIST/stable.json" ] || { echo "No release in $DIST. Run scripts/release.sh first." >&2; exit 1; }
if [ -e "$DEST" ] && [ "$1" != "--repair" ]; then
    echo "$DEST is already installed and updates itself. Use --repair to reinstall it." >&2
    exit 1
fi
field() { sed -n "s/.*\"$1\": \"\(.*\)\".*/\1/p" "$DIST/stable.json"; }
zip="$DIST/$(field file)"
[ "$(shasum -a 256 "$zip" | cut -d' ' -f1)" = "$(field sha256)" ] || { echo "$zip doesn't match the feed." >&2; exit 1; }
field signature | base64 -D > "$DIST/.install.sig"
/usr/bin/openssl dgst -sha256 -verify release/update-key.pub.pem -signature "$DIST/.install.sig" "$zip" >/dev/null \
    || { rm -f "$DIST/.install.sig"; echo "$zip isn't signed with the release key." >&2; exit 1; }
rm -f "$DIST/.install.sig"

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
ditto -x -k "$zip" "$STAGE"
codesign --verify --deep --strict "$STAGE/Firdock.app"
if [ -e "$DEST" ]; then
    osascript -e 'quit app id "dev.firdock.app"' 2>/dev/null || true
    rm -rf "$DEST"
fi
ditto "$STAGE/Firdock.app" "$DEST"
echo "Installed Firdock $(field version) at $DEST"
