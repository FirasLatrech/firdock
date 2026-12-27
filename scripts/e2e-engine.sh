#!/bin/bash
# Tests what our patches to Docker and containerd (image/moby) could break: an image that's out of date, disk space
# that doesn't come back, things left behind, and networks that aren't kept apart. Needs a running VM: `firdock start`.
# It kills both daemons at the end, so containers without a restart policy stop.
cd "$(dirname "$0")/.."
export DOCKER_HOST="unix://${FIRDOCK_HOME:-$HOME/.firdock-dev}/run/docker.sock"
unset DOCKER_CONTEXT
export BUILDX_BUILDER=default
pass=0; fail=0
check() { # name, expected substring, command...
    local name="$1" want="$2"; shift 2
    local out; out="$("$@" 2>&1)"
    if [[ "$out" == *"$want"* ]]; then pass=$((pass+1)); echo "ok   $name"
    else fail=$((fail+1)); echo "FAIL $name: wanted '$want', got: ${out:0:400}"; fi
}
limit() { perl -e 'alarm shift; exec @ARGV' "$@"; } # seconds, command...
api() { curl -s -m 20 --unix-socket "${DOCKER_HOST#unix://}" "$@"; }
again() { local n=0; for _ in $(seq "$1"); do sh -c "$2" >/dev/null 2>&1 || n=$((n+1)); done; echo "failed=$n"; }
vm() { docker run --rm --privileged --pid=host --network none alpine:3.23 nsenter -t 1 -m -n sh -c "$1"; }
T="$PWD/target/e2e-engine"; mkdir -p "$T"
cleanup() {
    docker rm -fv ee-a ee-b ee-c ee-d >/dev/null 2>&1
    docker network rm ee-one ee-two >/dev/null 2>&1; docker volume rm ee-vol >/dev/null 2>&1
    docker rmi -f ee-tag ee-other ee-commit ee-load ee-import ee-scratch ee-big ee-x86 busybox:1.36 >/dev/null 2>&1
}
cleanup
docker pull -q alpine:3.23 >/dev/null; docker pull -q nginx:alpine >/dev/null
image() { printf 'FROM alpine:3.23\nRUN echo %s > /which\nCMD ["cat", "/which"]\n' "$2" | docker build -q -t "$1" - >/dev/null 2>&1; }

echo "== images are never out of date"
image ee-tag one; image ee-other two
check "a built image" "one" docker run --rm ee-tag
image ee-tag three
check "built again with the same name" "three" docker run --rm ee-tag
docker run -d --name ee-a ee-tag sleep 100 >/dev/null
check "docker ps names it" "ee-tag" docker ps --filter name=ee-a --format '{{.Image}}'
docker tag ee-other ee-tag
check "the name moved to another image" "two" docker run --rm ee-tag
check "docker ps tells them apart" "sha256:" docker ps --no-trunc --filter name=ee-a --format '{{.Image}}'
check "by its ID" "two" sh -c 'docker run --rm $(docker inspect -f "{{.Id}}" ee-tag)'
check "by a short ID" "two" sh -c 'docker run --rm $(docker inspect -f "{{.Id}}" ee-tag | cut -c8-20)'
docker rmi ee-tag >/dev/null
check "a removed name is gone at once" "No such image" docker run --rm --pull never ee-tag
check "its other name still works" "two" docker run --rm ee-other
docker rm -f ee-a >/dev/null

echo "== platforms"
docker pull -q --platform linux/amd64 busybox:1.36 >/dev/null
check "only another platform is there" "x86_64" docker run --rm --pull never busybox:1.36 uname -m
check "Docker says so" "does not match the detected host platform" docker run --rm --pull never busybox:1.36 true
docker pull -q --platform linux/arm64 busybox:1.36 >/dev/null
check "this Mac's comes first when both are there" "aarch64" docker run --rm --pull never busybox:1.36 uname -m
check "the other one can be asked for" "x86_64" docker run --rm --pull never --platform linux/amd64 busybox:1.36 uname -m
check "a build for the other one" "x86_64" sh -c "printf 'FROM busybox:1.36\nRUN uname -m > /m\nCMD cat /m\n' | docker build -q --platform linux/amd64 -t ee-x86 - >/dev/null; docker run --rm --platform linux/amd64 ee-x86"
api -X DELETE 'http://d/v1.50/images/busybox:1.36?platforms=%7B%22os%22:%22linux%22,%22architecture%22:%22arm64%22%7D&force=1' >/dev/null
check "a platform that was removed is gone" "does not provide the specified platform" docker run --rm --pull never --platform linux/arm64 busybox:1.36 true
check "the other one is what's left" "x86_64" docker run --rm --pull never busybox:1.36 uname -m

echo "== other ways to an image"
docker save ee-other | sed 's/x/x/' >/dev/null
check "saved and loaded" "two" sh -c 'docker save ee-other -o "$0/save.tar" && docker rmi ee-other >/dev/null && docker load -q -i "$0/save.tar" >/dev/null && docker run --rm ee-other' "$T"
docker run --name ee-b ee-other sh -c 'echo four > /which; rm /etc/motd' >/dev/null
check "docker diff shows what changed" "D /etc/motd" docker diff ee-b
check "and nothing else" "3" sh -c 'docker diff ee-b | wc -l'
docker commit -c 'CMD ["cat", "/which"]' ee-b ee-commit >/dev/null
check "committed" "four" docker run --rm ee-commit
check "exported and imported" "four" sh -c 'docker export ee-b | docker import - ee-import >/dev/null; docker run --rm ee-import cat /which'
docker rm ee-b >/dev/null
check "from scratch" "no such file" sh -c "echo x > '$T/x'; printf 'FROM scratch\nCOPY x /\nCMD [\"/x\"]\n' > '$T/Dockerfile.s'; docker build -q -f '$T/Dockerfile.s' -t ee-scratch '$T' >/dev/null; docker run --rm ee-scratch /nothing"

echo "== the layer containers share"
docker run --name ee-a alpine:3.23 sh -c 'rm -f /.dockerenv; echo mine > /etc/mine; ln -sf /x /etc/mtab; chmod 700 /dev' >/dev/null
check "what one changes" "gone" sh -c 'docker start -a ee-a; docker cp ee-a:/.dockerenv - >/dev/null 2>&1 || echo gone'
check "others don't see" "/.dockerenv /proc/mounts" docker run --rm alpine:3.23 sh -c 'cat /etc/mine 2>/dev/null; echo $(ls /.dockerenv) $(readlink /etc/mtab)'
docker rm ee-a >/dev/null
docker create --name ee-a -w /new/dir alpine:3.23 cat /new/dir/f >/dev/null; echo copied > "$T/f"
check "files can be copied into its working directory before it runs" "copied" sh -c "docker cp -q '$T/f' ee-a:/new/dir/f && docker start -a ee-a"
docker rm ee-a >/dev/null
check "an unnamed volume gets the image's files" "index.html" docker run --rm -v /usr/share/nginx/html nginx:alpine ls /usr/share/nginx/html
check "a named one too" "index.html" docker run --rm -v ee-vol:/usr/share/nginx/html nginx:alpine ls /usr/share/nginx/html
check "also when it's empty already" "index.html" sh -c 'docker volume rm ee-vol >/dev/null; docker volume create ee-vol >/dev/null; docker run --rm -v ee-vol:/usr/share/nginx/html nginx:alpine ls /usr/share/nginx/html'

echo "== what ends at once is really over"
check "large input and output" "same" sh -c 'head -c 30000000 /dev/urandom > "$0/r"; a=$(shasum < "$0/r"); b=$(docker run --rm -i alpine:3.23 cat < "$0/r" | shasum); [ "$a" = "$b" ] && echo same' "$T"
check "the last output" "failed=0" again 30 '[ "$(docker run --rm alpine:3.23 sh -c "echo a; echo b >&2; echo c" 2>&1 | sort | tr -d "\n")" = abc ]'
check "exit codes" "failed=0" again 20 'docker run --rm alpine:3.23 sh -c "exit 3"; [ $? = 3 ]'
check "its port is free" "failed=0" again 15 'docker run --rm -p 18099:80 alpine:3.23 true'
docker network create --subnet 10.99.0.0/24 ee-one >/dev/null; docker network create ee-two >/dev/null
check "its address is free" "failed=0" again 10 'docker run --rm --network ee-one --ip 10.99.0.77 alpine:3.23 true'
check "docker ps doesn't show it" "failed=0" again 10 'docker run --rm --name ee-d alpine:3.23 true; [ -z "$(docker ps -aq -f name=ee-d)" ]'
check "something else that has its output open" "done" sh -c 'docker run --rm --pid=host alpine:3.23 sh -c "sleep 4 & echo done"'
check "40 at the same time" "40" sh -c 'for _ in $(seq 40); do docker run --rm alpine:3.23 echo ok & done | grep -c ok'

echo "== networks"
docker run -d --name ee-a --network ee-one nginx:alpine >/dev/null; docker run -d --name ee-b -p 18098:80 nginx:alpine >/dev/null
ip() { docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$1"; }
A=$(ip ee-a); B=$(ip ee-b); for _ in $(seq 50); do docker exec ee-b curl -s -o /dev/null http://127.0.0.1 && docker exec ee-a curl -s -o /dev/null http://127.0.0.1 && break; sleep 0.1; done
get() { docker run --rm "${@:2}" nginx:alpine curl -s -m 2 -o /dev/null -w '%{http_code}' "http://$1"; }
check "in the same network" "200" get "$A" --network ee-one
check "by name" "200" get ee-a --network ee-one
check "not from another network" "000" get "$A" --network ee-two
check "not from another network to the default one" "000" get "$B" --network ee-two
check "the VM reaches them" "200 200" docker run --rm --network host nginx:alpine sh -c "curl -s -o /dev/null -w '%{http_code} ' http://$A; curl -s -o /dev/null -w '%{http_code}' http://$B"
check "a published port" "200" curl -s -m 5 -o /dev/null -w '%{http_code}' http://127.0.0.1:18098
check "one rule for a network" "1" vm "iptables -t raw -S PREROUTING | grep -c -- '-d 10.99.0.0/24 .*DROP'"
docker network connect ee-two ee-a
check "connected while it runs" "200" get ee-a --network ee-two
docker restart -t 1 ee-a >/dev/null
check "after a restart" "200" sh -c 'sleep 0.5; docker run --rm --network ee-one nginx:alpine curl -s -m 2 -o /dev/null -w "%{http_code}" http://ee-a'
check "with another one's network" "127.0.0.1 200" docker run --rm --network container:ee-a nginx:alpine curl -s -o /dev/null -w '%{remote_ip} %{http_code}' http://127.0.0.1
check "a setting of the network" "777 1" docker run --rm --sysctl net.core.somaxconn=777 --sysctl net.ipv6.conf.all.disable_ipv6=1 alpine:3.23 sh -c 'echo $(cat /proc/sys/net/core/somaxconn /proc/sys/net/ipv6/conf/eth0/disable_ipv6)'
check "low ports without privileges" "0" docker run --rm --user 1000 alpine:3.23 cat /proc/sys/net/ipv4/ip_unprivileged_port_start
check "none at all" "1" docker run --rm --network none alpine:3.23 sh -c 'ls /sys/class/net | wc -l'
check "with runc" "eth0" docker run --rm --runtime runc alpine:3.23 ls /sys/class/net
docker rm -f ee-a ee-b >/dev/null; docker network rm ee-one ee-two >/dev/null
check "its rule goes with the network" "0" vm "iptables -t raw -S PREROUTING | grep -c 10.99.0.0; true"

echo "== builds"
check "a step has the network" "Example Domain" sh -c "printf 'FROM alpine:3.23\nRUN wget -qO- http://example.com > /p\nCMD cat /p\n' | docker build -q --no-cache -t ee-tag - >/dev/null; docker run --rm ee-tag"
check "or none" "built" sh -c "printf 'FROM alpine:3.23\nRUN --network=none [ \"\$(ls /sys/class/net)\" = lo ]\n' | docker build -q --no-cache - >/dev/null && echo built"
check "several at once" "6" sh -c "for i in 1 2 3 4 5 6; do printf 'FROM alpine:3.23\nRUN nslookup example.com >/dev/null; echo %s > /n\nRUN cat /n\n' \$i | docker build -q --no-cache - & done | grep -c sha256"

echo "== nothing is left behind"
snaps() { vm 'ls /var/lib/docker/containerd/daemon/io.containerd.snapshotter.v1.overlayfs/snapshots | wc -l'; }
used() { vm 'sync -f /data; df -m /data | tail -1 | awk "{print \$3}"'; }
settle() { sleep 8; } # containerd collects at once, or after a pause that's longer when the Mac is busy
settle; S0=$(snaps); U0=$(used)
docker run --name ee-c alpine:3.23 sh -c 'head -c 300000000 /dev/zero > /big' >/dev/null
check "a container's files are on the disk" "yes" sh -c "[ $(used) -gt $((U0+250)) ] && echo yes"
docker rm ee-c >/dev/null; settle
check "and free again after it's removed" "yes" sh -c "[ $(used) -lt $((U0+50)) ] && echo yes || echo $(used) after $U0"
docker run --rm alpine:3.23 sh -c 'head -c 300000000 /dev/zero > /big'; settle
check "after --rm too" "yes" sh -c "[ $(used) -lt $((U0+50)) ] && echo yes || echo $(used) after $U0"
size() { api 'http://d/v1.47/system/df?type=image' | sed 's/.*"LayersSize":\([0-9]*\).*/\1/'; }
L0=$(size); docker run --name ee-c alpine:3.23 sh -c 'head -c 200000000 /dev/zero > /big' >/dev/null; docker rm ee-c >/dev/null; L1=$(size)
check "docker system df doesn't count it" "yes" sh -c "[ $L1 -lt $((L0+100000000)) ] && echo yes || echo $L1 after $L0"
printf 'FROM alpine:3.23\nRUN head -c 200000000 /dev/urandom > /big\n' | docker build -q -t ee-big - >/dev/null 2>&1; docker run --rm ee-big true
docker rmi ee-big >/dev/null; docker builder prune -af >/dev/null
check "an image's too, with its build cache" "yes" sh -c "[ $(used) -lt $((U0+50)) ] && echo yes || echo $(used) after $U0"
settle
check "no layers" "yes" sh -c "[ $(snaps) -le $S0 ] && echo yes || echo $(snaps) after $S0"
running=$(docker ps -q | wc -l | tr -d ' ')
check "no network devices" "yes" sh -c "[ \$(($(vm 'ls /sys/class/net | grep -c ^veth; true'))) -le $((running*3)) ] && echo yes"
check "no network namespaces" "yes" sh -c "[ $(vm 'ls /run/docker/netns 2>/dev/null | wc -l') -le $((running+2)) ] && echo yes"
# One of these runs the command itself.
check "no mounts" "yes" sh -c "[ $(vm 'grep -c "^overlay /var/lib/docker/rootfs/overlayfs/" /proc/mounts') -le $((running+1)) ] && echo yes"

echo "== when a daemon dies"
ready() { for _ in $(seq 100); do limit 5 docker version >/dev/null 2>&1 && return; sleep 0.2; done; }
docker run -d --name ee-a --restart unless-stopped nginx:alpine >/dev/null; docker run -d --rm --name ee-d alpine:3.23 sleep 100 >/dev/null
docker run -d --name ee-b alpine:3.23 sleep 100 >/dev/null
for d in containerd dockerd; do
    for _ in 1 2 3 4; do (for _ in 1 2 3 4; do limit 25 docker run --rm alpine:3.23 true; [ $? != 142 ] || echo hung; done 2>/dev/null) & done > "$T/hung"
    [ $d = containerd ] && (limit 25 docker exec ee-b sleep 1; [ $? != 142 ] || echo hung) >> "$T/hung" 2>/dev/null &
    sleep 0.15; limit 25 docker run --rm --privileged --pid=host --network none alpine:3.23 nsenter -t 1 -m -n sh -c "kill -9 \$(pidof $d)" >/dev/null 2>&1 || true
    wait; ready
    check "nobody waits for ever when $d was killed" "0" sh -c "grep -c hung '$T/hung'"
    check "a container runs after that" "ok" limit 20 docker run --rm alpine:3.23 echo ok
done
check "one with a restart policy is back" "true" sh -c 'for _ in $(seq 40); do [ "$(docker inspect -f "{{.State.Running}}" ee-a)" = true ] && break; sleep 0.2; done; docker inspect -f "{{.State.Running}}" ee-a'
check "one with --rm is gone" "0" sh -c 'docker ps -aq -f name=ee-d | wc -l'
docker rm -f ee-a ee-b >/dev/null; settle; settle
check "nothing of the others is left" "yes" sh -c "[ $(snaps) -le $S0 ] && echo yes || echo $(snaps) after $S0"

cleanup
echo; echo "passed $pass, failed $fail"
[ "$fail" = 0 ]
