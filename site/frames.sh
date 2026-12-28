#!/bin/sh
# The opening of the launch film as single pictures, which the page plays while you scroll.
# Usage: frames.sh VIDEO FOLDER. Needs ffmpeg and cwebp.
set -e
mkdir -p "$2/l" "$2/s"; tmp="$(mktemp -d)"
ffmpeg -y -loglevel error -ss 0.45 -t 9.6 -i "$1" -vf "fps=12.5,scale=1600:-2:flags=lanczos" "$tmp/%03d.png" </dev/null
for f in "$tmp"/*.png; do n="$(basename "$f" .png)"
  cwebp -quiet -q 74 "$f" -o "$2/l/$n.webp"; cwebp -quiet -q 66 -resize 960 0 "$f" -o "$2/s/$n.webp"; done
ls "$2/l" | wc -l; rm -r "$tmp"
