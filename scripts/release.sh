#!/bin/sh
# Cut a Firdock release, the same way as Firkit: bump the version, build, sign, and publish it.
#
#   ./scripts/release.sh patch|minor|major|current --notes "What changed" [--critical] [--github OWNER/REPO]
#
#   patch     a fix (0.1.0 → 0.1.1)            current     release the version as it is (the first release)
#   minor     new features (0.1.1 → 0.2.0)     --critical  the app marks the update as important
#   major     big changes (0.2.0 → 1.0.0)
#   --github  the app looks for updates in this repository's releases. scripts/publish.sh then puts it there
#   --behind  goes on although a part has a newer version (scripts/versions.py)
#
# Writes to $FIRDOCK_DIST (default ./dist):
#   Firdock-<v>.dmg        for new users to download
#   Firdock-<v>.zip(.sig)  the update the app downloads
#   linux-<v>-firdock-….tar  the source of the VM's kernel and crun, which the GPL asks for. Publish it with the rest.
#   stable.json            the feed the app checks; publish it last, next to the zip
#
# This builds the daily Firdock (data in ~/.firdock, updates itself). Install it the first time with
# scripts/install.sh; after that it offers each release itself. Firdock Dev is scripts/build-app.sh.
#
# Installed apps read the feed baked in at build time: FIRDOCK_FEED=https://… (default: this repo's dist/).
# Upload the whole dist/ folder to that URL to ship. The zip is signed with $FIRDOCK_RELEASE_KEY
# (default ~/.firdock-release/update-key.pem) and the app only installs updates whose signature
# matches release/update-key.pub.pem. Never share or commit the private key.
#
# Optional Apple signing: SIGN_IDENTITY="Developer ID Application: …" NOTARY_PROFILE=<notarytool profile>.
set -e
cd "$(dirname "$0")/.."

KEY="${FIRDOCK_RELEASE_KEY:-$HOME/.firdock-release/update-key.pem}"
DIST="${FIRDOCK_DIST:-dist}"
SIGN_IDENTITY="${SIGN_IDENTITY:--}"
export SIGN_IDENTITY
bump="$1"
[ $# -gt 0 ] && shift
critical=false notes="" behind=false github=""
while [ $# -gt 0 ]; do
    case "$1" in
        --critical) critical=true ;;
        --notes) notes="$2"; shift ;;
        --github) github="$2"; shift ;;
        --behind) behind=true ;;
        *) echo "unknown option: $1" >&2; exit 1 ;;
    esac
    shift
done

usage="usage: ./scripts/release.sh patch|minor|major|current --notes \"What changed\" [--critical] [--github OWNER/REPO]"
old=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/firdock/Cargo.toml | head -1)
new=$(echo "$old" | awk -F. -v b="$bump" '
    b == "major" { print $1 + 1 ".0.0"; next }
    b == "minor" { print $1 "." $2 + 1 ".0"; next }
    b == "patch" { print $1 "." $2 "." $3 + 1; next }
    b == "current" { print $0; next }')
[ -n "$new" ] || { echo "$usage" >&2; exit 1; }
[ -n "$notes" ] || { echo "Write release notes for users with --notes." >&2; exit 1; }
[ -f "$KEY" ] || { echo "No release key at $KEY." >&2; exit 1; }
[ -x "${DOCKER_CLIENT:-target/docker-client}/docker-buildx" ] || { echo "Run scripts/docker-client.sh first: the app comes with the docker command." >&2; exit 1; }
[ -z "$NOTARY_PROFILE" ] || [ "$SIGN_IDENTITY" != "-" ] || { echo "NOTARY_PROFILE needs a Developer ID SIGN_IDENTITY." >&2; exit 1; }
case "$github" in
    "") ;;
    */*) FIRDOCK_FEED="https://github.com/$github/releases/latest/download"; export FIRDOCK_FEED ;;
    *) echo "--github needs OWNER/REPO." >&2; exit 1 ;;
esac
# Docker's and the kernel's security fixes only reach anyone in a release.
$behind || ./scripts/versions.py || { echo "Update what's behind first (image/moby/README.md, image/kernel/README.md), or go on with --behind." >&2; exit 1; }
# The app must trust the key this release is signed with.
openssl ec -in "$KEY" -pubout 2>/dev/null | cmp -s - release/update-key.pub.pem \
    || { echo "$KEY doesn't match release/update-key.pub.pem." >&2; exit 1; }
if [ -f "$DIST/stable.json" ]; then
    published=$(sed -n 's/.*"version": "\(.*\)".*/\1/p' "$DIST/stable.json")
    if [ "$published" = "$new" ] && [ "$bump" != "current" ]; then
        echo "$new is already published." >&2
        exit 1
    fi
fi

echo "Firdock $old → $new$($critical && echo ' (critical)')"
for f in crates/firdock/Cargo.toml ui/Cargo.toml; do
    sed -i '' "1,/^version = /s/^version = \".*\"/version = \"$new\"/" "$f"
done
VERSION="$new" FIRDOCK_CHANNEL=stable ./scripts/build-app.sh

APP=target/stable/Firdock.app
mkdir -p "$DIST"
notarize() {
    xcrun notarytool submit "$1" --keychain-profile "$NOTARY_PROFILE" --wait --timeout 60m
}
if [ -n "$NOTARY_PROFILE" ]; then
    ditto -c -k --keepParent "$APP" "$DIST/notarize.zip"
    notarize "$DIST/notarize.zip"
    rm "$DIST/notarize.zip"
    xcrun stapler staple "$APP"
fi

# The update. ditto keeps the bundle's code signature intact.
zip="Firdock-$new.zip"
rm -f "$DIST/$zip" "$DIST/$zip.sig"
ditto -c -k --keepParent "$APP" "$DIST/$zip"
sha=$(shasum -a 256 "$DIST/$zip" | cut -d' ' -f1)
/usr/bin/openssl dgst -sha256 -sign "$KEY" -out "$DIST/$zip.sig" "$DIST/$zip"
sig=$(base64 < "$DIST/$zip.sig" | tr -d '\n')

# The download for new users.
DMG="$DIST/Firdock-$new.dmg"
rm -f "$DMG"
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
ditto "$APP" "$STAGE/Firdock.app"
ln -s /Applications "$STAGE/Applications"
if [ -z "$NOTARY_PROFILE" ]; then
    cat > "$STAGE/If macOS blocks Firdock.txt" <<'TXT'
Firdock isn't signed by Apple yet, so macOS asks before opening it the first time.

1. Drag Firdock to Applications.
2. Open Firdock. When macOS says it can't be opened, click Done.
3. Open System Settings > Privacy & Security, scroll down, and click "Open Anyway"
   next to the Firdock message. Confirm with your password.

Or, in Terminal, once:

    xattr -dr com.apple.quarantine /Applications/Firdock.app

Updates install from inside Firdock and don't ask again.
TXT
fi
hdiutil create -volname "Firdock $new" -srcfolder "$STAGE" -fs APFS -format ULFO -ov "$DMG" >/dev/null
if [ "$SIGN_IDENTITY" != "-" ]; then
    codesign --force --timestamp --sign "$SIGN_IDENTITY" "$DMG"
fi
if [ -n "$NOTARY_PROFILE" ]; then
    notarize "$DMG"
    xcrun stapler staple "$DMG"
fi
shasum -a 256 "$DMG" | cut -d' ' -f1 > "$DMG.sha256"
echo "Kernel source: $DIST/$(./scripts/kernel-source.sh "$DIST")"

# The feed goes last, so an app never sees a release whose files aren't there yet.
VERSION="$new" CRITICAL="$critical" NOTES="$notes" FILE="$zip" SHA="$sha" SIG="$sig" DMG="$(basename "$DMG")" OUT="$DIST/stable.json" \
python3 - <<'PY'
import json, os, datetime
e = os.environ
feed = {
    "version": e["VERSION"],
    "channel": "stable",
    "critical": e["CRITICAL"] == "true",
    "notes": e["NOTES"],
    "file": e["FILE"],
    "sha256": e["SHA"],
    "signature": e["SIG"],
    "dmg": e["DMG"],
    "published": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
}
tmp = e["OUT"] + ".tmp"
with open(tmp, "w") as f:
    json.dump(feed, f, indent=2)
os.replace(tmp, e["OUT"])
PY

ls -lh "$DIST/$zip" "$DMG"
echo "Firdock $new is in $DIST"
if [ -n "$github" ]; then echo "Put it on GitHub with: ./scripts/publish.sh $github"
elif [ -z "$FIRDOCK_FEED" ]; then echo "It looks for updates in $DIST on this Mac only. For other people: --github OWNER/REPO, or FIRDOCK_FEED."; fi
[ -n "$NOTARY_PROFILE" ] || echo "Not notarized: new users allow it once in Privacy & Security (see the note in the DMG)."
