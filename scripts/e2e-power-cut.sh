#!/bin/bash
# Cuts the power. A copy of the VM image writes down every write to its disk while several clients use Docker.
# Then the disk is looked at as a power cut at any moment would have left it: whatever Docker had confirmed must
# be there, and Docker must be able to work with it. Needs a running Docker to build that image. The test has a
# VM and a disk of its own. POINTS and SEED can be set.
set -e
cd "$(dirname "$0")/.."
T="$PWD/target/power-cut"; D="$PWD/target/release/firdock"
[ ! -d "$T/home" ] || FIRDOCK_HOME="$T/home" "$D" stop >/dev/null 2>&1 || true
rm -rf "${T:?}"; mkdir -p "$T/src" "$T/image" "$T/home"; chmod 700 "$T/home"
# With their times, or the kernel would be built again.
cp -Rp crates common image scripts Cargo.toml Cargo.lock "$T/src/"; rm -rf "${T:?}/src/image/out"

# The data disk goes through dm-log-writes, which keeps its log in memory.
sed -i '' 's#/sys/fs/ext4/vdb/#/sys/fs/ext4/dm-0/#' "$T/src/crates/agent/src/late.rs" "$T/src/crates/agent/src/space.rs"
sed -i '' 's/apk add --no-cache docker-engine/apk add --no-cache device-mapper python3 docker-engine/' "$T/src/image/Dockerfile"
python3 - "$T/src/image/firdock-init" <<'PY'
import sys
t = open(sys.argv[1]).read(); at = t.index("# Data disk: formatted on first boot")
print("""modprobe dm-log-writes
mkdir -p /run/wlog; mount -t tmpfs -o size=7g tmpfs /run/wlog; truncate -s 7G /run/wlog/log; losetup /dev/loop7 /run/wlog/log
dmsetup create --noudevsync wlog --table "0 $(blockdev --getsz /dev/vdb) log-writes /dev/vdb /dev/loop7"
""".join([t[:at], t[at:].replace("/dev/vdb", "/dev/dm-0")]), end="", file=open(sys.argv[1], "w"))
PY
(cd "$T/src" && scripts/build-image.sh >/dev/null) && mv "$T"/src/image/out/* "$T/image/"
docker save alpine:3.23 -o "$T/alpine.tar"

export FIRDOCK_HOME="$T/home" FIRDOCK_IMAGE_DIR="$T/image" FIRDOCK_DISK_GIB=8 FIRDOCK_IDLE_SECS=0 DOCKER_HOST="unix://$T/home/run/docker.sock"
unset DOCKER_CONTEXT
trap '"$D" stop >/dev/null; rm -rf "${T:?}"' EXIT
"$D" start; docker load -q -i "$T/alpine.tar"
docker run -d --name test --privileged --pid=host --network none alpine:3.23 sleep 99999 >/dev/null
vm() { docker exec test nsenter -t 1 -m -n "$@"; }
vm python3 "$PWD/scripts/e2e-power-cut.py" use /run/docker.sock "${SECONDS_OF_USE:-12}" 4 "${SEED:-1}"
vm python3 "$PWD/scripts/e2e-power-cut.py" cut /run/wlog/log "${POINTS:-200}" 8 "${SEED:-1}"
