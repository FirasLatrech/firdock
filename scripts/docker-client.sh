#!/bin/sh
# Fetches the docker command that comes with the app for people who have none: docker, Compose and Buildx, as Docker
# publishes them for macOS. About 107 MB the first time. scripts/build-app.sh then puts them into the app.
#
#   ./scripts/docker-client.sh
#
# Which versions, and what they have to be to the last bit, is in scripts/docker-client/files. A file that's anything
# else is refused. DOCKER_CLIENT_FILES names another list, and DOCKER_CLIENT another folder than target/docker-client.
set -e
cd "$(dirname "$0")/.."
LIST="${DOCKER_CLIENT_FILES:-scripts/docker-client/files}"
TO="${DOCKER_CLIENT:-target/docker-client}"
mkdir -p "$TO"
trap 'rm -f "$TO"/*.part' EXIT

grep -v '^ *\(#\|$\)' "$LIST" | while read -r name version sum url; do
    if [ -x "$TO/$name" ] && [ "$(cat "$TO/$name.from" 2>/dev/null)" = "$sum" ]; then
        echo "$name $version is there"
        continue
    fi
    echo "fetching $name $version from $url"
    rm -f "$TO/$name" "$TO/$name.from"
    curl -fL --progress-bar --retry 2 -o "$TO/$name.part" "$url"
    got=$(shasum -a 256 "$TO/$name.part" | cut -d' ' -f1)
    if [ "$got" != "$sum" ]; then
        echo "$url isn't the file that was chosen, so it isn't used. Its SHA-256 is $got, and it has to be $sum." >&2
        exit 1
    fi
    case "$url" in
        # Docker's own archive holds just the command.
        *.tgz) tar -xzOf "$TO/$name.part" docker/docker > "$TO/$name" ;;
        *) mv "$TO/$name.part" "$TO/$name" ;;
    esac
    chmod 755 "$TO/$name"
    file -b "$TO/$name" | grep -q '^Mach-O 64-bit executable arm64' || { rm "$TO/$name"; echo "$url has no program for Apple Silicon in it." >&2; exit 1; }
    echo "$sum" > "$TO/$name.from"
done
ls -lh "$TO" | awk 'NR > 1 && $NF !~ /(from|part)$/ { print $5, $NF }'
