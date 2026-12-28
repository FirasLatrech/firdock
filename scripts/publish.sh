#!/bin/sh
# Puts the release that scripts/release.sh has left in dist/ on GitHub. It's a draft until --publish: only people who
# can write to the repository see it, and no installed app hears of it.
#
#   ./scripts/publish.sh OWNER/REPO            makes the draft, or brings it up to date
#   ./scripts/publish.sh OWNER/REPO --publish  shows it to everyone, and installed apps offer the update
set -e
cd "$(dirname "$0")/.."
DIST="${FIRDOCK_DIST:-dist}"
repo="$1"
case "$repo" in */*) ;; *) echo "usage: ./scripts/publish.sh OWNER/REPO [--publish]" >&2; exit 1 ;; esac
[ -f "$DIST/stable.json" ] || { echo "No release in $DIST. Run scripts/release.sh first." >&2; exit 1; }
field() { sed -n "s/.*\"$1\": \"\(.*\)\".*/\1/p" "$DIST/stable.json"; }
version="$(field version)" zip="$DIST/$(field file)" dmg="$DIST/$(field dmg)"
source="$(ls -t "$DIST"/linux-*-firdock-*.tar 2>/dev/null | head -1)"
for f in "$zip" "$dmg" "$dmg.sha256" "$source"; do [ -f "$f" ] || { echo "$DIST isn't complete: ${f:-the source of the kernel} is missing." >&2; exit 1; }; done
[ "$(shasum -a 256 "$zip" | cut -d' ' -f1)" = "$(field sha256)" ] || { echo "$zip doesn't match $DIST/stable.json." >&2; exit 1; }

# An app that looks for updates elsewhere would never get another one.
feed="https://github.com/$repo/releases/latest/download"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
ditto -x -k "$zip" "$tmp"
grep -qF "$feed" "$tmp/Firdock.app/Contents/MacOS/Firdock" || { echo "This build doesn't look for updates in $repo. Build it with: ./scripts/release.sh ... --github $repo" >&2; exit 1; }

if [ "$2" = "--publish" ]; then
    [ "$(gh repo view "$repo" --json visibility --jq .visibility)" = PUBLIC ] || { echo "$repo isn't public, so nobody could download it." >&2; exit 1; }
    gh release edit "v$version" --repo "$repo" --draft=false --latest
    echo "Firdock $version is out: https://github.com/$repo/releases/tag/v$version"
    exit
fi
python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["notes"])' "$DIST/stable.json" > "$tmp/notes.md"
if ! gh release view "v$version" --repo "$repo" >/dev/null 2>&1; then
    gh release create "v$version" --repo "$repo" --draft --title "Firdock $version" --notes-file "$tmp/notes.md"
elif [ "$(gh release view "v$version" --repo "$repo" --json isDraft --jq .isDraft)" != true ]; then
    echo "Firdock $version is out already. A change needs a new version." >&2
    exit 1
fi
# The feed goes last, so an app never sees a release whose files aren't there yet.
gh release upload "v$version" --repo "$repo" --clobber "$dmg" "$dmg.sha256" "$zip" "$source"
gh release upload "v$version" --repo "$repo" --clobber "$DIST/stable.json"
echo "Firdock $version is a draft in $repo. Look at it, then: ./scripts/publish.sh $repo --publish"
