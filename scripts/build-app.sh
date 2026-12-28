#!/bin/sh
# Builds a self-contained app: the UI, the CLI and the VM image. Run scripts/build-image.sh first.
#
#   ./scripts/build-app.sh                         Firdock Dev.app in the repo, for testing your changes
#   FIRDOCK_CHANNEL=stable ./scripts/build-app.sh  target/stable/Firdock.app (scripts/release.sh does this)
#
# With scripts/docker-client.sh run before, the docker command comes along. Firdock.app isn't made without it.
#
#   SIGN_IDENTITY  "Developer ID Application: Name (TEAMID)" for Apple signing, "-" (default) for ad-hoc
#   VERSION        version string (default: the firdock crate version)
set -e
cd "$(dirname "$0")/.."

SIGN_IDENTITY="${SIGN_IDENTITY:--}"
if [ "$FIRDOCK_CHANNEL" = "stable" ]; then
    NAME=Firdock BUNDLE_ID="${BUNDLE_ID:-dev.firdock.app}" APP=target/stable/Firdock.app
    # Separate build folders, so switching between the two apps doesn't rebuild everything.
    T=target/stable UT=target/stable
else
    unset FIRDOCK_CHANNEL
    NAME="Firdock Dev" BUNDLE_ID="${BUNDLE_ID:-dev.firdock.app.dev}" APP="Firdock Dev.app"
    T=target UT=target
fi
VERSION="${VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' crates/firdock/Cargo.toml | head -1)}"
BUILD="${BUILD_NUMBER:-$(date +%Y%m%d%H%M)}"
ENT=crates/firdock/entitlements.plist
CLIENT="${DOCKER_CLIENT:-target/docker-client}" COMMANDS="docker docker-compose docker-buildx"

for f in vmlinux rootfs.img packages.txt; do
    [ -f "image/out/$f" ] || { echo "Missing image/out/$f. Run scripts/build-image.sh first." >&2; exit 1; }
done

for f in $COMMANDS; do
    [ -x "$CLIENT/$f" ] && continue
    [ "$FIRDOCK_CHANNEL" != stable ] || { echo "Missing $CLIENT/$f. Run scripts/docker-client.sh first: it fetches the docker command from Docker, about 107 MB." >&2; exit 1; }
    echo "Without the docker command, because $CLIENT/$f is missing (scripts/docker-client.sh fetches it)."
    COMMANDS=""
    break
done

CARGO_TARGET_DIR="$T" cargo build --release -p firdock
(cd ui && CARGO_TARGET_DIR="$UT" cargo build --release)

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/image"
cp "ui/$UT/release/Firdock" "$APP/Contents/MacOS/Firdock"
# Not `firdock`: this filesystem ignores case, so that name would overwrite the app itself.
cp "$T/release/firdock" "$APP/Contents/MacOS/firdock-cli"
cp ui/assets/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
# The VM attaches these read-only, so they can live inside the signed bundle.
for f in vmlinux rootfs.img; do
    cp -c "image/out/$f" "$APP/Contents/Resources/image/$f" 2>/dev/null || cp "image/out/$f" "$APP/Contents/Resources/image/$f"
done
chmod 644 "$APP/Contents/Resources/image/"*
mkdir -p "$APP/Contents/Resources/licenses"
# For people who have no docker command. One that's installed always comes first (crates/firdock/src/setup/client.rs).
if [ -n "$COMMANDS" ]; then
    mkdir -p "$APP/Contents/Resources/bin"
    for f in $COMMANDS; do
        cp -c "$CLIENT/$f" "$APP/Contents/Resources/bin/$f" 2>/dev/null || cp "$CLIENT/$f" "$APP/Contents/Resources/bin/$f"
    done
    for f in LICENSE NOTICE; do cp "scripts/docker-client/$f" "$APP/Contents/Resources/licenses/docker-$f.txt"; done
fi
for f in LICENSE NOTICE; do cp $f "$APP/Contents/Resources/licenses/firdock-$f.txt"; done
python3 scripts/licenses.py "$APP/Contents/Resources/licenses/rust-libraries.txt"
cp image/out/packages.txt "$APP/Contents/Resources/licenses/linux-packages.txt"
find ui/assets ui/vendor/gpui -maxdepth 3 \( -iname '*LICENSE*' -o -iname 'OFL*' \) | while read -r l; do
    cp "$l" "$APP/Contents/Resources/licenses/$(echo "$l" | tr / _)"
done
. image/kernel/version
cp image/kernel/out/GPL-2.0.txt "$APP/Contents/Resources/licenses/linux-GPL-2.0.txt"
cat > "$APP/Contents/Resources/licenses/linux.txt" <<TXT
The virtual machine in $NAME runs Linux $KERNEL_VERSION with changes, under the GNU General Public License,
version 2 only (linux-GPL-2.0.txt), and starts containers with crun, with changes, under version 2 or later of
the same license. Their complete source is a file named linux-$KERNEL_VERSION-firdock-….tar, published next to
the app.
TXT
cp image/moby/LICENSE "$APP/Contents/Resources/licenses/docker-Apache-2.0.txt"
cp image/moby/NOTICE "$APP/Contents/Resources/licenses/docker-NOTICE.txt"
cat > "$APP/Contents/Resources/licenses/docker.txt" <<TXT
The virtual machine in $NAME runs Docker Engine and containerd, both with changes, under the Apache License,
version 2.0 (docker-Apache-2.0.txt, docker-NOTICE.txt). The changes are in the same file, in the folder moby.
TXT

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>$NAME</string>
    <key>CFBundleDisplayName</key><string>$NAME</string>
    <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
    <key>CFBundleExecutable</key><string>Firdock</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$BUILD</string>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
    <key>LSArchitecturePriority</key><array><string>arm64</string></array>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSLocalNetworkUsageDescription</key><string>$NAME reaches its own virtual machine over a network inside this Mac, which makes the ports your containers publish faster.</string>
</dict>
</plist>
PLIST

# A Developer ID signature needs the hardened runtime and a secure timestamp for notarization.
if [ "$SIGN_IDENTITY" = "-" ]; then
    OPTS=""
else
    OPTS="--options runtime --timestamp"
fi
# Inside out, never --deep: each binary gets its own entitlements.
for f in $COMMANDS; do
    codesign --force $OPTS --sign "$SIGN_IDENTITY" "$APP/Contents/Resources/bin/$f"
done
codesign --force $OPTS --sign "$SIGN_IDENTITY" --entitlements "$ENT" "$T/release/firdock"
codesign --force $OPTS --sign "$SIGN_IDENTITY" --entitlements "$ENT" "$APP/Contents/MacOS/firdock-cli"
codesign --force $OPTS --sign "$SIGN_IDENTITY" "$APP/Contents/MacOS/Firdock"
codesign --force $OPTS --sign "$SIGN_IDENTITY" "$APP"
codesign --verify --strict --verbose=1 "$APP"
echo "Built $PWD/$APP ($NAME $VERSION, $BUNDLE_ID, signed with $SIGN_IDENTITY)"
