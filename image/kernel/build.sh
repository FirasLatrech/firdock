#!/bin/sh
# Builds the guest kernel. Runs in an Alpine container, see scripts/build-kernel.sh.
#   /src   this folder    /work  a volume that keeps the source tree, so rebuilds are quick
#   /out   gets vmlinux, modules.tar, config and the license
set -e
. /src/version
apk add --no-cache build-base bash bc bison flex perl findutils diffutils patch tar xz gzip openssl-dev elfutils-dev \
    linux-headers pahole python3 kmod gawk curl >/dev/null
tree="/work/linux-$KERNEL_VERSION"
archive="/work/linux-$KERNEL_VERSION.tar.xz"

if [ ! -f "$tree/.ready" ]; then
    [ -f "$archive" ] || curl -fL --no-progress-meter -o "$archive" "https://cdn.kernel.org/pub/linux/kernel/v${KERNEL_VERSION%%.*}.x/linux-$KERNEL_VERSION.tar.xz"
    echo "$KERNEL_SHA256  $archive" | sha256sum -c - || { rm -f "$archive"; exit 1; }
    rm -rf "$tree"
    tar -xJf "$archive" -C /work
    touch "$tree/.ready"
fi

# Patch fresh copies of the files, and replace only those that came out different, so nothing else is rebuilt.
fresh=/work/fresh
rm -rf "$fresh"; mkdir "$fresh"
sed -n 's|^+++ b/||p' /src/patches/*.patch | cat - "$tree/.patched" 2>/dev/null | sort -u > /work/files
sed "s|^|linux-$KERNEL_VERSION/|" /work/files > /work/members
tar -xJf "$archive" -C "$fresh" --strip-components=1 -T /work/members 2>/dev/null || true
for p in /src/patches/*.patch; do
    patch -d "$fresh" -p1 --no-backup-if-mismatch -s < "$p" || { echo "$(basename "$p") doesn't apply"; exit 1; }
done
while read -r f; do
    if [ ! -e "$fresh/$f" ]; then
        rm -f "$tree/$f"
    elif ! cmp -s "$fresh/$f" "$tree/$f"; then
        echo "changed: $f"
        mkdir -p "$(dirname "$tree/$f")"
        cat "$fresh/$f" > "$tree/$f"
    fi
done < /work/files
cp /work/files "$tree/.patched"
cd "$tree"

cp /src/alpine-virt.config .config
bash scripts/kconfig/merge_config.sh -m .config /src/firdock.config >/dev/null
make -s ARCH=arm64 olddefconfig
missing="$(grep -E '^(CONFIG_|# CONFIG_.* is not set)' /src/firdock.config | while read -r want; do
    case "$want" in
        '# '*) name="${want#\# }"; name="${name%% *}"; grep -q "^$name=" .config && echo "  still on: $name" ;;
        *) grep -qxF "$want" .config || echo "  not taken over: $want" ;;
    esac
done; true)"
[ -z "$missing" ] || { echo "The kernel didn't accept these settings from firdock.config:"; echo "$missing"; exit 1; }

# Nothing about this build ends up in the kernel, so the same source always gives the same file.
export KBUILD_BUILD_VERSION=1 KBUILD_BUILD_USER=firdock KBUILD_BUILD_HOST=firdock KBUILD_BUILD_TIMESTAMP="$(date -u -r /src/version '+%Y-%m-%d')"
make -s -j"$(nproc)" ARCH=arm64 Image modules
rm -rf /work/modules
make -s ARCH=arm64 INSTALL_MOD_PATH=/work/modules INSTALL_MOD_STRIP=1 modules_install
rm -f /work/modules/lib/modules/*/build /work/modules/lib/modules/*/source
cp arch/arm64/boot/Image /out/vmlinux
cp .config /out/config
cp LICENSES/preferred/GPL-2.0 /out/GPL-2.0.txt
tar -C /work/modules -cf /out/modules.tar lib
echo "kernel $(make -s ARCH=arm64 kernelrelease): $(du -h /out/vmlinux | cut -f1), $(find /work/modules -name '*.ko*' | wc -l) modules"
