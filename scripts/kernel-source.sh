#!/bin/sh
# Packs the complete source of the guest kernel: Linux itself, our patches, the settings and the build script.
# And that of crun, which starts the containers. The GPL asks for them wherever the programs are handed out, so
# scripts/release.sh puts this next to the app. Our changes to Docker and containerd come along: their license
# (Apache-2.0) only asks to say that there are some.
# Usage: kernel-source.sh <folder>. Prints the file's name, which changes only when the kernel does.
set -e
cd "$(dirname "$0")/.."
. image/kernel/version
mkdir -p "$1"
out="$(cd "$1" && pwd)"
id="$(cat image/kernel/version image/kernel/build.sh image/kernel/*.config image/kernel/patches/*.patch image/Dockerfile image/crun-*.patch image/moby/*/*.patch | shasum -a 256 | cut -c1-8)"
crun="$(sed -n 's/^ADD --checksum=sha256:\([0-9a-f]*\) \(.*crun-.*\) .*/\1 \2/p' image/Dockerfile)"
name="linux-$KERNEL_VERSION-firdock-$id"
if [ ! -f "$out/$name.tar" ]; then
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    mkdir "$tmp/$name"
    curl -fL --no-progress-meter -o "$tmp/$name/linux-$KERNEL_VERSION.tar.xz" \
        "https://cdn.kernel.org/pub/linux/kernel/v${KERNEL_VERSION%%.*}.x/linux-$KERNEL_VERSION.tar.xz"
    echo "$KERNEL_SHA256  $tmp/$name/linux-$KERNEL_VERSION.tar.xz" | shasum -a 256 -c - >/dev/null
    cp -R image/kernel/README.md image/kernel/version image/kernel/build.sh image/kernel/*.config image/kernel/patches "$tmp/$name/"
    mkdir "$tmp/$name/crun"
    curl -fL --no-progress-meter -o "$tmp/$name/crun/$(basename "${crun#* }")" "${crun#* }"
    echo "${crun% *}  $tmp/$name/crun/$(basename "${crun#* }")" | shasum -a 256 -c - >/dev/null
    cp image/Dockerfile image/crun-*.patch "$tmp/$name/crun/"
    cp -R image/moby "$tmp/$name/"
    tar -C "$tmp" -cf "$tmp/$name.tar" "$name"
    mv "$tmp/$name.tar" "$out/$name.tar"
fi
echo "$name.tar"
