#!/bin/bash
# What a developer's Mac does to Firdock: commands that race, programs that crash, full disks, damaged files, taken
# ports. Everything happens in a VM, a data folder and a small disk image of its own, and is deleted afterwards. Needs
# alpine:3.23 from a running Docker (DOCKER_HOST), and takes about five minutes. With names, only those parts run:
# scripts/e2e-robust.sh crashes ports
cd "$(dirname "$0")/.."
D="$PWD/target/release/firdock"; T="$PWD/target/robust"; ONLY=" $* "
pass=0; fail=0
check() { # name, expected substring, command...
    local name="$1" want="$2"; shift 2
    local out; out="$("$@" 2>&1)"
    if [[ "$out" == *"$want"* ]]; then pass=$((pass+1)); echo "ok   $name"
    else fail=$((fail+1)); echo "FAIL $name: wanted '$want', got: ${out:0:400}"; fi
}
part() { [ "$ONLY" = "  " ] || [[ "$ONLY" == *" $1 "* ]] || return 1; echo "== $1"; }
until_ok() { local n=$1; shift; for _ in $(seq $((n*4))); do "$@" >/dev/null 2>&1 && return; sleep 0.25; done; return 1; } # seconds, command...
# A client that hangs is what this looks for, so none may take longer than this.
dk() { python3 -c 'import subprocess,sys
try: sys.exit(subprocess.run(["docker",*sys.argv[1:]],timeout=60).returncode)
except subprocess.TimeoutExpired: print("HANGS"); sys.exit(99)' "$@"; }
vm() { dk run --rm --privileged --pid=host --network none alpine:3.23 nsenter -t 1 -m -n sh -c "$1"; }
status() { "$D" status </dev/null 2>&1; }
running() { status | grep -q ^running; }
start() { "$D" start </dev/null 2>&1; }
stop() { "$D" stop </dev/null 2>&1; }
# The process of this test's own VM: the one that has its disk open, and isn't the daemon.
vm_process() { lsof -t "$FIRDOCK_HOME/data.img" | grep -vx "$(cat "$FIRDOCK_HOME/lock")"; }
small_disk() { hdiutil detach -force "$T/mac" >/dev/null 2>&1; rm -f "$T/mac.sparseimage"; [ "$1" = off ] || { mkdir -p "$T/mac"; hdiutil create -size 2g -fs APFS -volname firdock-robust -type SPARSE "$T/mac" >/dev/null && hdiutil attach -nobrowse -mountpoint "$T/mac" "$T/mac.sparseimage" >/dev/null; }; }

export FIRDOCK_HOME="$T/home" FIRDOCK_IDLE_SECS=0 FIRDOCK_MEMORY_GIB=3 FIRDOCK_DISK_GIB=8
[ ! -d "$T/home" ] || stop >/dev/null; small_disk off; rm -rf "${T:?}"; mkdir -p "$T"
docker save alpine:3.23 -o "$T/alpine.tar" || { echo "needs a running Docker with alpine:3.23"; exit 1; }
unset DOCKER_CONTEXT; export DOCKER_HOST="unix://$FIRDOCK_HOME/run/docker.sock" BUILDX_BUILDER=default
trap 'stop >/dev/null; kill $HELD 2>/dev/null; FIRDOCK_HOME="$T/mac/home" stop >/dev/null; small_disk off; rm -rf "${T:?}"' EXIT

echo "== start"
a=$( (start; echo "exit=$?") & (start; echo "exit=$?") & wait)
check "two starts at once both succeed" "2" sh -c "echo '$a' | grep -c exit=0"
docker load -q -i "$T/alpine.tar" >/dev/null; dk run --rm -v keep:/v alpine:3.23 sh -c 'echo precious > /v/f'
check "status is one line when all is well" "1" sh -c "'$D' status | wc -l"

if part races; then
    (stop >/dev/null) & sleep 0.2; start >/dev/null; wait
    check "a start during a stop wins" "running" status
    (start > "$T/start") & sleep 0.1; stop >/dev/null; wait
    check "a stop during a start wins" "stopped" status
    start >/dev/null; rm -f "$FIRDOCK_HOME"/run/*.sock
    check "deleted sockets are noticed" "something has deleted" status
    check "it can still be stopped" "Stopped." stop
    check "and started again" "Started" start
fi

if part leftovers; then
    stop >/dev/null; : > "$FIRDOCK_HOME/mac"; rm -rf "$FIRDOCK_HOME/config"; echo '{"containers":' > "$FIRDOCK_HOME/run/lists.json"
    check "damaged small files are replaced" "Started" start
    check "and nothing is lost" "precious" dk run --rm -v keep:/v alpine:3.23 cat /v/f
    stop >/dev/null
    long="$T/$(printf 'a%.0s' $(seq 80))"
    check "a path that's too long" "is too long" env FIRDOCK_HOME="$long" "$D" start
    echo x > "$T/file"; check "a file instead of a folder" "is a file" env FIRDOCK_HOME="$T/file" "$D" start
    mkdir "$T/closed"; chmod 500 "$T/closed"; check "a folder that can't be written" "can't write to its folder" env FIRDOCK_HOME="$T/closed" "$D" start; chmod 700 "$T/closed"
    check "a missing image" "missing VM image file" env FIRDOCK_IMAGE_DIR="$T/none" "$D" start
    mkdir "$T/cut"; image="$("$D" version | sed -n 's/^image //p')"; cp -c "$image/vmlinux" "$T/cut/"; head -c 50000000 "$image/rootfs.img" > "$T/cut/rootfs.img"
    check "an image that was cut off" "rootfs.img is damaged" env FIRDOCK_IMAGE_DIR="$T/cut" "$D" start
    check "why it isn't running" "is damaged" status
    check "an unknown command fails" "exit=1" sh -c "'$D' strat >/dev/null 2>&1; echo exit=\$?"
    start >/dev/null
fi

if part settings; then
    stop >/dev/null; echo '{ "debug": true, }' > "$FIRDOCK_HOME/config/daemon.json"; start >/dev/null
    check "Docker does without a damaged daemon.json" "CONTAINER ID" dk ps
    check "and status says so" "doesn't start with your daemon.json" status
    rm "$FIRDOCK_HOME/config/daemon.json"
    stop >/dev/null; start >/dev/null; check "and works when it's corrected" "CONTAINER ID" dk ps
    until_ok 5 sh -c "'$D' status | grep -vq daemon.json"; check "status is quiet again" "1" sh -c "'$D' status | wc -l"
fi

if part crashes; then
    dk run -d --name web --restart unless-stopped alpine:3.23 sh -c 'trap "exit 0" TERM; while :; do sleep 1; done' >/dev/null; dk run -d --name plain alpine:3.23 sleep 9999 >/dev/null
    is_up() { dk ps --format '{{.Names}}' | grep -qx web; }
    vm 'kill -9 $(cat /run/docker.pid)' >/dev/null 2>&1; sleep 1; until_ok 40 is_up
    check "containers come back after dockerd has crashed" "web Up" dk ps --format '{{.Names}} {{.Status}}'
    check "who waits for a container isn't forgotten when containerd crashes" "exit=" sh -c "docker run --rm --privileged --pid=host --network none alpine:3.23 nsenter -t 1 -m -n sh -c 'kill -9 \$(pidof containerd)' & p=\$!; (sleep 40; kill -9 \$p) & wait \$p; echo exit=\$?"
    check "containers run on meanwhile" "web Up" dk ps --format '{{.Names}} {{.Status}}'
    kill -9 "$(vm_process)"; sleep 1; until_ok 30 is_up
    check "a VM that's gone is replaced" "web Up" dk ps --format '{{.Names}} {{.Status}}'
    check "status says why" "because the old one stopped by itself" status
    kill -9 "$(cat "$FIRDOCK_HOME/lock")"; sleep 1
    check "after the daemon was killed it's stopped" "stopped" status
    check "and starts" "Started" start
    check "with everything there" "precious" dk run --rm -v keep:/v alpine:3.23 cat /v/f
    for _ in 1 2 3; do until_ok 30 running; kill -9 "$(vm_process)"; sleep 1.5; done
    check "a VM that keeps ending stays off" "3 times within 10 minutes" status
    # A new folder: Linux is told to format its disk, and mustn't do it again when it starts over.
    export FIRDOCK_HOME="$T/new" DOCKER_HOST="unix://$T/new/run/docker.sock"; start >/dev/null; docker load -q -i "$T/alpine.tar" >/dev/null; dk run --rm -v keep:/v alpine:3.23 sh -c 'echo precious > /v/f'
    docker run --rm --privileged --pid=host --network none alpine:3.23 nsenter -t 1 -m sh -c 'echo c > /proc/sysrq-trigger' >/dev/null 2>&1 & PANIC=$!
    until_ok 60 sh -c "'$D' status | grep -q crashed"; until_ok 30 running; kill $PANIC 2>/dev/null
    check "a panic of Linux is noticed" "Linux in the old one crashed" status
    check "and explained" "sysrq triggered crash" status
    check "a new disk survives it" "precious" dk run --rm -v keep:/v alpine:3.23 cat /v/f
    stop >/dev/null; export FIRDOCK_HOME="$T/home" DOCKER_HOST="unix://$T/home/run/docker.sock"; start >/dev/null; dk rm -f web plain >/dev/null
fi

if part ports; then
    hold() { python3 -c 'import socket,sys,time; s=socket.socket(); s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1); s.bind(("127.0.0.1",39181)); s.listen(); time.sleep(600)' & HELD=$!; sleep 0.5; }
    listens() { nc -z 127.0.0.1 39181; }
    hold
    check "a taken port is refused, and by whom" "port 39181 is already in use on this Mac, by Python (process $HELD)" dk run --rm --name refused -p 39181:80 alpine:3.23 true
    check "and nothing waits for that container" "exit=125 left=" sh -c 'timeout 20 docker run --rm --name refused -p 39181:80 alpine:3.23 true >/dev/null 2>&1; echo "exit=$? left=$(docker ps -aq -f name=refused)"'
    kill $HELD; sleep 0.3
    check "a free one isn't" "fine" dk run --rm -p 39181:80 alpine:3.23 echo fine
    dk run -d --name back --restart always -p 39181:80 alpine:3.23 sh -c 'while :; do echo hi | nc -l -p 80; done' >/dev/null; stop >/dev/null; hold; start >/dev/null; until_ok 20 sh -c "'$D' status | grep -q 39181"
    check "a container that starts by itself runs without it, and status tells" "Port 39181 is in use on this Mac, by Python" status
    kill $HELD; until_ok 10 sh -c "'$D' status | grep -vq 39181"; sleep 2
    check "it gets the port when it's free" "hi" nc -w 2 127.0.0.1 39181
    dk rm -f back >/dev/null
fi

if part space; then
    size() { du -m "$FIRDOCK_HOME/data.img" | cut -f1; }
    small() { [ "$(size)" -lt $1 ]; }
    before=$(size); dk run --rm -v big:/b alpine:3.23 sh -c 'head -c 600m /dev/urandom > /b/x; sync'; dk volume rm big >/dev/null
    until_ok 15 small $((before+150)); check "deleted space goes back to the Mac" "yes" sh -c "[ $(size) -lt $((before+150)) ] && echo yes || echo $before $(size)"
    back() { until_ok 15 small $((before+150)); if small $((before+150)); then echo yes; else echo "$before MB before, $(size) MB now"; fi; }
    # What the app asks when someone has deleted something and waits for the space.
    trim() { python3 -c 'import socket,sys; s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.sendall(b"trim\n"); s.recv(100)' "$FIRDOCK_HOME/run/control.sock"; }
    fill() { dk exec big sh -c 'head -c 400m /dev/urandom > /x; sync'; }
    for v in one two; do dk run --rm -v $v:/b alpine:3.23 sh -c 'head -c 400m /dev/urandom > /b/x; sync'; done; dk volume rm one two >/dev/null
    check "also of two volumes in a row" "yes" back
    dk run -d --name big alpine:3.23 sleep 999 >/dev/null
    fill; dk exec big truncate -s 0 /x; trim; check "and what was freed in a container just before the app asks" "yes" back
    fill; trim; dk exec big truncate -s 0 /x; sleep 1; status >/dev/null; check "or just after" "yes" back
    dk rm -f big >/dev/null
    stop >/dev/null; FIRDOCK_DISK_GIB=16 start >/dev/null
    check "the disk can be made larger" "16777216" vm 'echo $(($(cat /sys/class/block/vdb/size)/2)); df -k /data | awk "END{exit \$2 < 16000000}"'
    dk run -d --name hog alpine:3.23 sh -c 'fallocate -l 15500m /x; cat /dev/zero > /y; sleep 999' >/dev/null; until_ok 60 sh -c "'$D' status | grep -q 'is full'"
    check "a full disk is told" "Docker's disk of 16.8 GB is full" status
    check "programs hear it too" "no space left on device" dk run --rm alpine:3.23 sh -c 'echo x > /x'
    # A deleted container's files go a moment later.
    dk rm -f hog >/dev/null; until_ok 10 dk run --rm alpine:3.23 sh -c 'echo x > /x'; check "and Docker can still clean up" "fine" dk run --rm alpine:3.23 sh -c 'echo x > /x && echo fine'
    vm 'yes "a line that something repeats for ever" | head -c 4000000 > /dev/console'; status >/dev/null
    check "logs have a limit" "yes" sh -c "[ \$(stat -f %z '$FIRDOCK_HOME/log/console.log') -lt 2200000 ] && echo yes"
    check "the VM's clock follows the Mac's" "$(date -u +%Y-%m-%dT%H)" sh -c "docker run --rm --privileged alpine:3.23 date -s 2026-01-01; '$D' status >/dev/null; docker run --rm alpine:3.23 date -u +%Y-%m-%dT%H"
    stop >/dev/null; python3 -c 'import os,sys; f=os.open(sys.argv[1],os.O_RDWR); os.pwrite(f,os.urandom(32768),0)' "$FIRDOCK_HOME/data.img"
    check "a damaged disk isn't touched" "To repair it: firdock repair" start
    check "a repair keeps the old one" "before-repair" "$D" repair
    check "and the data" "precious" dk run --rm -v keep:/v alpine:3.23 cat /v/f
fi

# The Mac's disk is full, or rather a small one that stands in for it. A container saves numbers all the while, and tells
# about each when it's safe. None of those may be missing afterwards, however the disk has failed.
if part mac-disk; then
    stop >/dev/null; small_disk on; export FIRDOCK_HOME="$T/mac/home" DOCKER_HOST="unix://$T/mac/home/run/docker.sock"
    cat > "$T/save.sh" <<'SH'
i=0; while :; do i=$((i+1)); if printf %09d $i > /v/new && sync /v/new && mv /v/new /v/n && sync /v; then echo $i; else i=$((i-1)); sleep 0.2; fi; done 2>/dev/null
SH
    left() { df -m "$T/mac" | awk 'NR==2{print $4}'; }
    fill() { dd if=/dev/zero of="$T/mac/filler" bs=1m count=$(($(left)-$1)) 2>/dev/null; }
    saves() { local n; n=$(tail -1 "$T/saved"); sleep 2; [ "$(tail -1 "$T/saved")" -gt "$n" ] && echo goes-on; }
    start >/dev/null; docker load -q -i "$T/alpine.tar" >/dev/null
    save() { docker run --rm -v db$1:/v -v "$T/save.sh:/s:ro" alpine:3.23 sh /s > "$T/saved" 2>/dev/null & sleep 2; }
    kept() { local last; last=$(tail -1 "$T/saved"); dk run --rm -v db$1:/v alpine:3.23 sh -c "n=\$(cat /v/n); [ \"\$(echo \$n | sed 's/^0*//')\" -ge $last ] && echo kept || echo \"$last was confirmed, and there is '\$n'\""; }
    save 1; fill 120; sleep 1
    check "containers can't fill the Mac's disk" "No space left on device" dk run --rm alpine:3.23 dd if=/dev/zero of=/x bs=1M count=400
    check "status says that it's full" "This Mac's disk is full" status
    rm "$T/mac/filler"; sleep 1; status >/dev/null
    check "what was running goes on when there's space again" "goes-on" saves
    check "without a new VM" "1" sh -c "grep -c 'VM started' '$FIRDOCK_HOME/log/daemon.log'"
    dk ps -q | xargs docker rm -f >/dev/null 2>&1; check "nothing confirmed is lost" "kept" kept 1
    # Something else takes the last byte while containers write.
    # Again and again, because the VM gives back what has been deleted.
    save 2; (while :; do for bs in 1m 64k 4k; do dd if=/dev/zero bs=$bs >> "$T/mac/filler"; done; sleep 0.1; done) 2>/dev/null & EATER=$!
    dk run --rm alpine:3.23 dd if=/dev/zero of=/x bs=1M count=200 conv=fsync >/dev/null 2>&1; until_ok 20 sh -c "'$D' status | grep -q \"can't be written\""
    check "status says that Docker's disk had to give up" "can't be written any more" status
    kill $EATER; wait $EATER 2>/dev/null; rm "$T/mac/filler"; until_ok 45 sh -c "docker run --rm alpine:3.23 true"
    check "Docker starts again by itself when there's space" "Docker's disk couldn't be written, and now it can" status
    check "and still nothing confirmed is lost" "kept" kept 2
    stop >/dev/null; small_disk off; export FIRDOCK_HOME="$T/home" DOCKER_HOST="unix://$T/home/run/docker.sock"
fi

echo; echo "passed $pass, failed $fail"
[ "$fail" = 0 ]
