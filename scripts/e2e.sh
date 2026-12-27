#!/bin/bash
# End-to-end test with the real docker client. Needs a running VM: `firdock start`.
cd "$(dirname "$0")/.."
D=target/release/firdock
export DOCKER_HOST="unix://${FIRDOCK_HOME:-$HOME/.firdock-dev}/run/docker.sock"
unset DOCKER_CONTEXT
# Builds must run in the engine under test, not in whichever builder is selected on this Mac.
export BUILDX_BUILDER=default
pass=0; fail=0
check() { # name, expected substring, command...
    local name="$1" want="$2"; shift 2
    local out; out="$("$@" 2>&1)"
    if [[ "$out" == *"$want"* ]]; then pass=$((pass+1)); echo "ok   $name"
    else fail=$((fail+1)); echo "FAIL $name: wanted '$want', got: ${out:0:400}"; fi
}
# The Mac-side listener opens before the container is ready, so wait for a real reply.
wait_port() { for _ in $(seq 1 100); do curl -s -m 1 -o /dev/null "http://$1:$2/" && return; sleep 0.1; done; }

T="$PWD/target/e2e"; rm -rf "$T"; mkdir -p "$T"
VM_IP="$($D status | awk '{print $2}')"
cleanup() { docker rm -f e2e-db e2e-restart e2e-low e2e-watch e2e-web e2e-udp e2e-a e2e-b e2e-domain e2e-https >/dev/null 2>&1
    docker compose -p e2ecomp -f "$T/compose.yml" down -v >/dev/null 2>&1
    docker network rm e2e-net >/dev/null 2>&1; docker volume rm e2e-vol >/dev/null 2>&1
    rm -rf "$TMPD"; }
cleanup
TMPD="$(mktemp -d /tmp/firdock-e2e.XXXXXX)"

echo "== engine"
check "server version" "linux" docker version --format '{{.Server.Os}}'
check "pull and run" "hello-e2e" docker run --rm alpine:3.23 echo hello-e2e
check "stdin half-close" "piped" sh -c 'echo piped | docker run --rm -i alpine:3.23 cat'
check "exit code" "exit=7" sh -c 'docker run --rm alpine:3.23 sh -c "exit 7"; echo exit=$?'
check "tty allocation" "/dev/pts" python3 -c '
import os, pty
pid, fd = pty.fork()
if pid == 0: os.execvp("docker", ["docker", "run", "--rm", "-t", "alpine:3.23", "tty"])
out = b""
try:
    while (b := os.read(fd, 1024)): out += b
except OSError: pass
print(out.decode())'

# The VM's own processes, network, hostname and IPC, which a container runtime can silently get wrong.
check "host pid namespace" "firdock-agent" docker run --rm --pid=host alpine:3.23 cat /proc/1/comm
check "host network namespace" "firdock0" docker run --rm --network host alpine:3.23 ls /sys/class/net
check "host uts namespace" "firdock" docker run --rm --uts=host alpine:3.23 hostname
check "container pid namespace" "cat" docker run --rm alpine:3.23 cat /proc/1/comm
check "shared pid namespace" "sleep" sh -c 'docker run -d --name e2e-a alpine:3.23 sleep 30 >/dev/null; docker run --rm --pid=container:e2e-a alpine:3.23 cat /proc/1/comm; docker rm -f e2e-a >/dev/null'
check "privileged" "vda" docker run --rm --privileged alpine:3.23 ls /dev
check "memory limit" "67108864" docker run --rm -m 64m alpine:3.23 cat /sys/fs/cgroup/memory.max
check "read-only root" "Read-only" docker run --rm --read-only alpine:3.23 touch /x

check "x86 container" "x86_64" docker run --rm --platform linux/amd64 alpine:3.23 uname -m
check "a container can use Docker" "OK" docker run --rm -v /var/run/docker.sock:/var/run/docker.sock nginx:alpine curl -s --unix-socket /var/run/docker.sock http://d/_ping

vm() { docker run --rm --privileged --pid=host --network none alpine:3.23 nsenter -t 1 -m sh -c "$1"; }
check "every virtual device has a driver" "missing=0" vm 'n=0; for d in /sys/bus/virtio/devices/*; do [ -e "$d/driver" ] || n=$((n+1)); done; echo missing=$n'
mem() { vm 'awk "/^MemTotal/{t=\$2} /^NotAdded/{n=\$2} END{print int(t/1024), int((t-n)/1024)}" /proc/meminfo'; } # what programs are told, what's there
check "starts with little memory" "yes" sh -c "set -- $(mem); [ \$2 -lt 1100 ] && echo yes || echo \$*"
check "programs are told about all of it" "yes" sh -c "set -- $(mem); [ \$1 -gt 1700 ] && echo yes || echo \$*"
check "memory is added for a program that needs it" "1300000000" docker run --rm alpine:3.23 sh -c 'head -c 1300000000 /dev/zero | tail -c 1300000000 | wc -c'
check "and nothing was killed for it" "oom_kill 0" vm 'grep "^oom_kill " /proc/vmstat'
check "swapping is limited too" "exit=137" sh -c 'docker run --rm -m 32m --memory-swap 32m alpine:3.23 sh -c "head -c 99000000 /dev/zero | tail -c 99000000 >/dev/null"; echo exit=$?'
check "Docker's bookkeeping doesn't wait for the disk" "1" vm 'cat /sys/fs/ext4/vdb/sync_late'
check "compressed swap is active" "/dev/zram0" vm 'cat /proc/swaps'

echo "== other processors"
for p in amd64:x86_64 386:x86 arm/v7:armv7 arm/v6:armhf ppc64le:ppc64le riscv64:riscv64 s390x:s390x; do
    check "linux/${p%%:*}" "${p#*:}" docker run --rm --platform "linux/${p%%:*}" alpine:3.23 apk --print-arch
done
check "docker info lists them" "linux/s390x" docker info
check "the builder lists them" "linux/arm64, linux/amd64, linux/386" docker buildx inspect default
printf 'FROM alpine:3.23\nRUN apk --print-arch > /arch\n' > "$T/Dockerfile"
check "build for several at once" "armv7 x86_64" sh -c "docker buildx build -q --platform linux/arm64,linux/amd64,linux/arm/v7 -t e2e-arch '$T' >/dev/null
    for p in arm/v7 amd64; do docker run --rm --platform linux/\$p e2e-arch cat /arch; done | xargs"
for p in amd64 arm/v7; do # sudo needs the second, builds of small images the third
    check "$p: a login shell knows it's one" "-sh" docker run --rm --platform "linux/$p" alpine:3.23 su -l -c 'echo $0'
    check "$p: a program can run as its owner" "secret" docker run --rm --platform "linux/$p" alpine:3.23 sh -c '
        cp /usr/bin/iconv /tmp/i; chmod 4755 /tmp/i; echo secret > /tmp/s; chmod 600 /tmp/s; su nobody -s /bin/sh -c "/tmp/i /tmp/s"'
    check "$p: runs in a root folder without /proc" "works" docker run --rm --platform "linux/$p" alpine:3.23 sh -c 'mkdir /r; cp -r /bin /lib /r; chroot /r /bin/echo works'
done
docker run -d --name e2e-a --platform linux/amd64 alpine:3.23 sh -c 'for i in 1 2 3; do sleep 1; done; exec sleep 60' >/dev/null; sleep 5
check "x86 programs are translated only once" "/run/firdock/rosetta/" vm "cat /proc/$(docker inspect -f '{{.State.Pid}}' e2e-a)/maps"
check "and nothing of that is left in the container" "No such file" docker exec e2e-a ls /root/.cache
docker rm -f e2e-a >/dev/null

echo "== run --rm" # is answered when the container has ended, before it's removed. Nobody may notice.
again() { local n=0; for _ in $(seq "$1"); do sh -c "$2" >/dev/null 2>&1 || n=$((n+1)); done; echo "failed=$n"; }
check "same name again at once" "failed=0" again 20 'docker run --rm --name e2e-rm alpine:3.23 true'
check "not listed afterwards" "failed=0" again 10 'docker run --rm --name e2e-rm alpine:3.23 true; [ -z "$(docker ps -aq -f name=e2e-rm)" ]'
check "its volume can be removed at once" "failed=0" again 10 'docker run --rm -v e2e-rmv:/v alpine:3.23 touch /v/x && docker volume rm e2e-rmv'
check "its network can be removed at once" "failed=0" again 5 'docker network create e2e-rmn && docker run --rm --network e2e-rmn alpine:3.23 true; docker network rm e2e-rmn'
check "all of its output arrives" "588895" sh -c 'docker run --rm alpine:3.23 seq 100000 | wc -c'
check "command not found" "exit=127" sh -c 'docker run --rm alpine:3.23 nosuchcommand; echo exit=$?'
check "command not executable" "exit=126" sh -c 'docker run --rm alpine:3.23 /etc/passwd; echo exit=$?'
check "killed from outside" "exit=137" sh -c 'docker run --rm --name e2e-rm alpine:3.23 sleep 30 & sleep 1; docker kill e2e-rm >/dev/null; wait $!; echo exit=$?'
check "20 at once" "20" sh -c 'for _ in $(seq 20); do docker run --rm alpine:3.23 echo ok & done | grep -c ok'
check "runc still works" "ok" docker run --rm --runtime runc alpine:3.23 echo ok

echo "== files"
echo from-mac > "$T/f.txt"
check "bind mount read" "from-mac" docker run --rm -v "$T:/w" alpine:3.23 cat /w/f.txt
docker run --rm -v "$T:/w" alpine:3.23 sh -c 'echo from-linux > /w/g.txt'
check "bind mount write" "from-linux" cat "$T/g.txt"
check "write ownership" "owner=$(id -un)" stat -f owner=%Su "$T/g.txt"
echo tmp-ok > "$TMPD/x"
check "bind mount under /tmp" "tmp-ok" docker run --rm -v "$TMPD:/w" alpine:3.23 cat /w/x
check "hard links" "links=2" docker run --rm -v "$T:/w" alpine:3.23 sh -c 'cd /w && touch h1 && ln h1 h2 && stat -c links=%h h1'
check "file mode" "750" docker run --rm -v "$T:/w" alpine:3.23 sh -c 'cd /w && touch m && chmod 750 m && stat -c %a m'
mkdir "$T/w"; echo one > "$T/w/existing.txt"
cat > "$T/watch.js" <<'JS'
const fs = require("fs");
fs.watch("/w", (ev, name) => console.log(`event ${name}`));
console.log("watching");
JS
docker run -d --name e2e-watch -v "$T:/s" -v "$T/w:/w" node:alpine node /s/watch.js >/dev/null
for _ in $(seq 1 50); do docker logs e2e-watch 2>&1 | grep -q watching && break; sleep 0.2; done
sleep 1; echo two > "$T/w/existing.txt"; sleep 2
check "file watch sees macOS edit" "existing.txt" docker logs e2e-watch
docker logs e2e-watch > /dev/null 2>&1; n=$(docker logs e2e-watch 2>&1 | wc -l); sleep 3
check "file watch does not loop" "$n" sh -c 'docker logs e2e-watch 2>&1 | wc -l'
before=$(docker logs e2e-watch 2>&1 | wc -l); echo new > "$T/w/created.txt"; sleep 2; after=$(docker logs e2e-watch 2>&1 | wc -l)
check "file watch sees macOS create" "yes" sh -c "[ $after -gt $before ] && echo yes || echo no"
check "new macOS file readable" "new" docker exec e2e-watch cat /w/created.txt
docker rm -f e2e-watch >/dev/null
docker volume create e2e-vol >/dev/null
docker run --rm -v e2e-vol:/v alpine:3.23 sh -c 'echo persisted > /v/x'
check "named volume" "persisted" docker run --rm -v e2e-vol:/v alpine:3.23 cat /v/x

try_db() { # name, ready text, docker args
    local n=$1 want=$2; shift 2; mkdir -p "$T/db-$n"; local ok=no
    docker run -d --name e2e-db "$@" >/dev/null 2>&1
    for _ in $(seq 1 90); do docker logs e2e-db 2>&1 | grep -q "$want" && { ok=yes; break; }; [ "$(docker inspect -f "{{.State.Running}}" e2e-db)" = false ] && break; sleep 1; done
    check "$n on a bind mount" "yes" echo "$ok"; docker rm -f e2e-db >/dev/null 2>&1; }
try_db postgres "ready to accept connections" -e POSTGRES_PASSWORD=x -v "$T/db-postgres:/var/lib/postgresql/data" postgres:16-alpine
try_db mariadb "ready for connections" -e MARIADB_ROOT_PASSWORD=x -v "$T/db-mariadb:/var/lib/mysql" mariadb:11

echo "== ports"
docker run -d --name e2e-web -p 18080:80 nginx:alpine >/dev/null; wait_port 127.0.0.1 18080
check "tcp forward" "nginx" curl -sS -m 5 -I http://127.0.0.1:18080
check "tcp forward over localhost" "200" curl -sS -m 5 -o /dev/null -w '%{http_code}' http://localhost:18080
check "docker port output" "127.0.0.1:18080" docker port e2e-web
docker run -d --name e2e-udp -p 15354:5353/udp alpine:3.23 sh -c 'while true; do nc -u -l -p 5353 -e cat; done' >/dev/null 2>&1
docker rm -f e2e-udp >/dev/null 2>&1
docker run -d --name e2e-udp -p 18053:5353/udp alpine:3.23 sh -c 'while true; do echo udp-pong | nc -u -l -p 5353 -w 2; done' >/dev/null; sleep 1
check "udp forward" "udp-pong" sh -c 'echo ping | nc -u -w 2 127.0.0.1 18053'
head -c 50000000 /dev/urandom > "$T/big"; sum=$(shasum < "$T/big")
docker cp -q "$T/big" e2e-web:/usr/share/nginx/html/big
check "large file intact through docker cp and a port" "$sum" sh -c 'curl -sS -m 20 http://127.0.0.1:18080/big | shasum'
check "large file intact out of docker" "$sum" sh -c 'docker exec e2e-web cat /usr/share/nginx/html/big | shasum'
# macOS serves all of a VM's vsock connections from one queue, so one that isn't read could stop the rest.
(curl -s http://127.0.0.1:18080/big | sleep 5) & sleep 1
check "a stuck download blocks nobody" "OK 200" sh -c "curl -s -m 3 --unix-socket '${DOCKER_HOST#unix://}' http://d/_ping; curl -s -m 3 -o /dev/null -w ' %{http_code}' http://127.0.0.1:18080/"
wait
docker rm -f e2e-web >/dev/null; sleep 0.5
check "forward released" "refused" sh -c 'curl -sS -m 3 http://127.0.0.1:18080 2>&1 || true; nc -z 127.0.0.1 18080 || echo refused'

docker run -d --name e2e-low -p 981:80 nginx:alpine >/dev/null; wait_port 127.0.0.1 981
check "port below 1024" "nginx" curl -sS -m 5 -I http://127.0.0.1:981
LAN_IP="$(ipconfig getifaddr en0 || true)"
if [ -n "$LAN_IP" ]; then check "low port not exposed to LAN" "closed" sh -c "curl -s -m 2 http://$LAN_IP:981 >/dev/null && echo open || echo closed"; fi
docker rm -f e2e-low >/dev/null

echo "== network"
check "internet from container" "200" docker run --rm alpine:3.23 wget -q -S -O /dev/null https://example.com 2>&1
check "dns from container" "Non-authoritative answer" docker run --rm alpine:3.23 nslookup example.com
check "host.docker.internal" "$(echo "$VM_IP" | cut -d. -f1-3).1" docker run --rm alpine:3.23 nslookup host.docker.internal
docker network create e2e-net >/dev/null
docker run -d --name e2e-b --network e2e-net nginx:alpine >/dev/null; sleep 1
check "user network name lookup" "nginx" docker run --rm --network e2e-net alpine:3.23 wget -qO- http://e2e-b
check "user network internet" "Non-authoritative answer" docker run --rm --network e2e-net alpine:3.23 nslookup example.com
docker rm -f e2e-b >/dev/null

echo "== build and compose"
printf 'FROM alpine:3.23\nRUN echo built > /b\nCMD cat /b\n' > "$T/Dockerfile"
docker build -q -t e2e-img "$T" >/dev/null 2>&1
check "docker build" "built" sh -c "docker build -q --no-cache -t e2e-img '$T' >/dev/null && docker run --rm e2e-img"
cat > "$T/compose.yml" <<'YML'
services:
  web:
    image: nginx:alpine
    ports: ["18081:80"]
  probe:
    image: alpine:3.23
    command: sh -c "sleep 1; wget -qO- http://web; sleep 60"
YML
docker compose -p e2ecomp -f "$T/compose.yml" up -d >/dev/null 2>&1; wait_port 127.0.0.1 18081
check "compose port" "nginx" curl -sS -m 5 -I http://127.0.0.1:18081
sleep 2
check "compose service dns" "Welcome" docker compose -p e2ecomp -f "$T/compose.yml" logs probe

echo "== domains and HTTPS"
firdock_ca="$T/ca.pem"; $D ca > "$firdock_ca"
check "CA is valid and name constrained" "Name Constraints" openssl x509 -in "$firdock_ca" -noout -text
check "dns server" "$VM_IP" dig +short +time=2 @127.0.0.1 -p 15354 anything.firdock.local
docker run -d --name e2e-domain -l 'dev.firdock.domains=custom.firdock.local,*.wild.firdock.local,other.firdock.local@8080' nginx:alpine >/dev/null; sleep 1
c() { curl -sS -m 5 --cacert "$firdock_ca" --resolve "$1:80:$VM_IP" --resolve "$1:443:$VM_IP" "${@:2}"; }
check "http by container name" "nginx" c e2e-domain.firdock.local -I http://e2e-domain.firdock.local
check "https by container name" "nginx" c e2e-domain.firdock.local -I https://e2e-domain.firdock.local
check "https custom domain" "nginx" c custom.firdock.local -I https://custom.firdock.local
check "https wildcard" "nginx" c a.b.wild.firdock.local -I https://a.b.wild.firdock.local
check "explicit port unreachable gives 502" "HTTP/1.1 502" c other.firdock.local -I http://other.firdock.local
check "compose domain" "nginx" c web.e2ecomp.firdock.local -I https://web.e2ecomp.firdock.local
check "unknown domain gives 404" "HTTP/1.1 404" c nope.firdock.local -I http://nope.firdock.local
check "index lists domains" "e2e-domain.firdock.local" c firdock.local http://firdock.local
docker rm -f e2e-domain >/dev/null

echo "== lifecycle"
docker run -d --name e2e-restart --restart unless-stopped -p 18082:80 nginx:alpine >/dev/null; wait_port 127.0.0.1 18082
docker volume create e2e-vol >/dev/null; docker run --rm -v e2e-vol:/v alpine:3.23 sh -c 'echo survives > /v/x'
$D stop >/dev/null
check "socket removed on stop" "gone" sh -c "[ -e '${DOCKER_HOST#unix://}' ] && echo exists || echo gone"
check "port released on stop" "refused" sh -c 'nc -z 127.0.0.1 18082 || echo refused'
$D start >/dev/null
check "clean shutdown (no journal recovery)" "0" sh -c "grep -c 'recovering journal' '${FIRDOCK_HOME:-$HOME/.firdock-dev}/log/console.log'"
check "volume survives restart" "survives" docker run --rm -v e2e-vol:/v alpine:3.23 cat /v/x
wait_port 127.0.0.1 18082
check "restart policy and forward return" "nginx" curl -sS -m 5 -I http://127.0.0.1:18082
docker rm -f e2e-restart >/dev/null

echo "== sleep"
status() { $D status | cut -d' ' -f1; }
wait_status() { for _ in $(seq 1 60); do [ "$(status)" = "$1" ] && break; sleep 1; done; status; }
# The VM only sleeps when nothing runs, and containers that aren't this test's are left alone.
if [ -n "$(docker ps -q)" ]; then echo "skipped: other containers are running"; else
    docker create --name e2e-a alpine:3.23 echo woken >/dev/null; $D stop >/dev/null
    FIRDOCK_IDLE_SECS=5 $D start >/dev/null; docker run --rm alpine:3.23 true
    check "sleeps when nothing runs" "asleep" wait_status asleep
    check "docker ps while asleep" "e2e-a" docker ps -a --format '{{.Names}}'
    check "docker ps leaves it asleep" "asleep" status
    check "wakes for a command that needs it" "woken" docker start -a e2e-a
    check "awake again" "running" status
    docker run -d --rm --name e2e-b alpine:3.23 sleep 25 >/dev/null; sleep 22
    check "stays awake while a container runs" "running" status
    # A client that stays connected without doing anything: the VM is replaced, not switched off.
    python3 -c '
import socket, sys, time
s = socket.socket(socket.AF_UNIX); s.connect(sys.argv[1])
s.sendall(b"GET /_ping HTTP/1.1\r\nHost: d\r\n\r\n"); s.recv(4096); time.sleep(45)' "${DOCKER_HOST#unix://}" & sleep 42
    check "gives memory back while a client stays connected" "restarting to give memory back" cat "${FIRDOCK_HOME:-$HOME/.firdock-dev}/log/daemon.log"
    wait; check "works after that" "e2e-a" docker ps -a --format '{{.Names}}'
    wait_status asleep >/dev/null; check "stops while asleep" "Stopped" $D stop
    $D start >/dev/null
fi

cleanup
echo; echo "passed $pass, failed $fail"
[ "$fail" = 0 ]
