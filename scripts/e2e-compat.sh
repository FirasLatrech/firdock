#!/bin/bash
# What real projects and their tools rely on, beyond e2e.sh: simple and old API clients, Docker's socket by its
# path on the Mac, published ports seen from other containers, and swarm. Needs a running VM: `firdock start`.
# docs/compatibility.md lists what was tried by hand.
cd "$(dirname "$0")/.."
D=target/release/firdock
export DOCKER_HOST="unix://${FIRDOCK_HOME:-$HOME/.firdock-dev}/run/docker.sock"
unset DOCKER_CONTEXT
export BUILDX_BUILDER=default
SOCK="${DOCKER_HOST#unix://}"; A=alpine:3.23
pass=0; fail=0
check() { # name, expected substring, command...
    local name="$1" want="$2"; shift 2
    local out; out="$("$@" 2>&1)"
    if [[ "$out" == *"$want"* ]]; then pass=$((pass+1)); echo "ok   $name"
    else fail=$((fail+1)); echo "FAIL $name: wanted '$want', got: ${out:0:400}"; fi
}
wait_port() { for _ in $(seq 1 100); do curl -s -m 1 -o /dev/null "http://$1:$2/" && return; sleep 0.1; done; }
vm() { docker run --rm --privileged --pid=host --network none $A nsenter -t 1 -m -n sh -c "$1"; }
VM_IP="$($D status | awk '{print $2}')"
cleanup() { docker rm -f e2ec-a e2ec-b e2ec-plain e2ec-own e2ec-local e2ec-any e2ec-dns e2ec-neighbour >/dev/null 2>&1
    docker service rm e2ec-web >/dev/null 2>&1; docker swarm leave -f >/dev/null 2>&1; docker network rm e2ec-net e2ec-six >/dev/null 2>&1; docker rmi e2ec-img >/dev/null 2>&1; }
if [ "$(docker info --format '{{.Swarm.LocalNodeState}}')" != inactive ]; then echo "This Docker is part of a swarm, which these tests would end."; exit 1; fi
cleanup

echo "== API clients"
# The docker command always asks for an `Upgrade` before it sends input. Docker's API doesn't ask that of anyone.
simple() { python3 - "$SOCK" "$@" <<'PY'
import json, socket, sys
path, what = sys.argv[1:]
def ask(s, method, url, body=None, head=""):
    b = json.dumps(body).encode() if body is not None else b""
    s.sendall(f"{method} /v1.44{url} HTTP/1.1\r\nHost: d\r\n{head}Content-Type: application/json\r\nContent-Length: {len(b)}\r\n\r\n".encode() + b)
    got = b""
    while b"\r\n\r\n" not in got: got += s.recv(1)
    size = [int(l.split(b":")[1]) for l in got.split(b"\r\n") if l.lower().startswith(b"content-length")]
    body = b""
    while size and len(body) < size[0]: body += s.recv(size[0] - len(body))
    return int(got.split()[1]), body
def connect():
    s = socket.socket(socket.AF_UNIX); s.settimeout(10); s.connect(path); return s
def answer(s, line):
    s.sendall(line + b"\n"); got = b""
    while line not in got: got += s.recv(4096)
    return "echoed " + line.decode()
s = connect()
if what == "exec":
    made = ask(s, "POST", "/containers/e2ec-a/exec", {"Cmd": ["cat"], "AttachStdin": True, "AttachStdout": True})[1]
    stream = connect(); ask(stream, "POST", f"/exec/{json.loads(made)['Id']}/start", {"Detach": False})
    print(answer(stream, b"to-exec"))
elif what == "attach":
    ask(s, "POST", "/containers/create?name=e2ec-b", {"Image": "alpine:3.23", "Cmd": ["cat"], "OpenStdin": True, "HostConfig": {"AutoRemove": True}})
    stream = connect(); ask(stream, "POST", "/containers/e2ec-b/attach?stream=1&stdin=1&stdout=1"); ask(s, "POST", "/containers/e2ec-b/start")
    print(answer(stream, b"to-attach")); ask(s, "DELETE", "/containers/e2ec-b?force=1")
else:
    refused = ask(s, "POST", "/exec/nosuch/start", {}, "Connection: Upgrade\r\nUpgrade: tcp\r\n")[0]
    print(refused, *(ask(s, *r)[0] for r in [("GET", "/containers/json"), ("POST", "/volumes/create", {"Name": "e2ec-v"}), ("DELETE", "/volumes/e2ec-v")]))
PY
}
docker run -d --name e2ec-a $A sleep 300 >/dev/null
check "a client from 2016" '"Id"' curl -s --unix-socket "$SOCK" http://d/v1.24/containers/json
check "input for an exec without an upgrade" "echoed to-exec" simple exec
check "input for an attach without an upgrade" "echoed to-attach" simple attach
check "a connection goes on after a refusal" "404 200 201 204" simple refused
check "statistics leave nothing in the log" "same" sh -c "f='${FIRDOCK_HOME:-$HOME/.firdock-dev}/log/console.log'; a=\$(wc -c < \"\$f\"); docker stats --no-stream e2ec-a >/dev/null; sleep 0.3; [ \$a = \$(wc -c < \"\$f\") ] && echo same || tail -c 300 \"\$f\""

echo "== Docker's socket by its path on the Mac" # which is what DOCKER_HOST says, so Testcontainers and others mount that
check "mounted into a container" "OK" docker run --rm -v "$SOCK:/var/run/docker.sock" nginx:alpine curl -sS --unix-socket /var/run/docker.sock http://d/_ping
check "in a mounted folder above it" "OK" docker run --rm -v "$(dirname "$(dirname "$SOCK")"):/home" nginx:alpine curl -sS --unix-socket /home/run/docker.sock http://d/_ping

echo "== published ports, from other containers"
docker network create e2ec-net >/dev/null
docker run -d --name e2ec-plain -p 18180:80 nginx:alpine >/dev/null
docker run -d --name e2ec-local -p 127.0.0.1:18181:80 nginx:alpine >/dev/null
docker run -d --name e2ec-any -p 0.0.0.0:18182:80 nginx:alpine >/dev/null
docker run -d --name e2ec-own --network e2ec-net -p 127.0.0.1:18183:80 nginx:alpine >/dev/null
for p in 18180 18181 18182 18183; do wait_port 127.0.0.1 $p; done
GW="$(docker network inspect -f '{{(index .IPAM.Config 0).Gateway}}' bridge)"; OWN_GW="$(docker network inspect -f '{{(index .IPAM.Config 0).Gateway}}' e2ec-net)"
from() { docker run --rm --network "$1" nginx:alpine curl -s -m 3 -o /dev/null -w '%{http_code}' "http://$2"; }
check "-p on the default network, at the gateway" "200" from bridge "$GW:18180"
check "-p on the default network, from another network" "200" from e2ec-net "$OWN_GW:18180"
check "-p, from the container itself" "200" docker exec e2ec-plain curl -s -m 3 -o /dev/null -w '%{http_code}' "http://$GW:18180"
check "-p 127.0.0.1 stays closed" "000" from bridge "$GW:18181"
check "-p 127.0.0.1 stays closed for another network" "000" from e2ec-net "$OWN_GW:18181"
check "-p 127.0.0.1 on a network of its own stays closed" "000 000" sh -c "$(declare -f from); echo \$(from bridge $GW:18183) \$(from e2ec-net $OWN_GW:18183)"
check "the Mac reaches all of them" "200 200 200 200" sh -c 'for p in 18180 18181 18182 18183; do curl -s -m 3 -o /dev/null -w "%{http_code} " http://127.0.0.1:$p; done'
# Another machine on the Mac's virtual network: whatever this container sends arrives in the VM as if on eth0.
MADE="$(docker run -d --name e2ec-neighbour --network none nginx:alpine sleep 60)"; IP="${VM_IP%.*}.250"
docker run --rm --privileged --pid=host --network host $A sh -c "apk add -q iproute2-minimal iproute2-tc; n='nsenter -t $(docker inspect -f '{{.State.Pid}}' "$MADE") -n'
    ip link add e2ec0 type veth peer name e2ec1; ip link set e2ec1 netns $(docker inspect -f '{{.State.Pid}}' "$MADE"); ip link set e2ec0 up; ip route add $IP dev e2ec0 src $VM_IP
    \$n ip addr add $IP/24 dev e2ec1; \$n ip link set e2ec1 up; \$n ip neigh replace $VM_IP lladdr \$(cat /sys/class/net/e2ec0/address) dev e2ec1; \$n ip route add default via $VM_IP
    ip neigh replace $IP lladdr \$(\$n ip link show e2ec1 | sed -n 's/.*ether \\([^ ]*\\).*/\\1/p') dev e2ec0
    tc qdisc add dev e2ec0 clsact; tc filter add dev e2ec0 ingress matchall action mirred ingress redirect dev eth0"
neighbour() { docker exec e2ec-neighbour curl -s -m 2 -o /dev/null -w '%{http_code}' "http://$1"; }
check "another machine reaches what is published to all" "200" neighbour "$VM_IP:18182"
check "another machine doesn't reach -p" "000" neighbour "$VM_IP:18180"
check "another machine doesn't reach -p at the gateway" "000" neighbour "$GW:18180"
check "another machine doesn't reach -p 127.0.0.1" "000" neighbour "$VM_IP:18181"
docker rm -f e2ec-neighbour e2ec-plain e2ec-local e2ec-any e2ec-own >/dev/null
check "a container can publish port 53" "exit=0" sh -c 'docker run -d --name e2ec-dns --network e2ec-net -p 53:53/udp -p 53:53 alpine:3.23 sleep 60; echo exit=$?'
name() { docker run --rm --network "$1" $A nslookup -type=a host.docker.internal; }
for n in bridge e2ec-net host; do check "names still work then, network $n" "Address: 1" name $n; done
docker rm -f e2ec-dns >/dev/null

# The docker command needs to be from 2025 to leave IPv4 out, so this asks Docker itself.
curl -s --unix-socket "$SOCK" -H 'Content-Type: application/json' -d '{"Name":"e2ec-six","EnableIPv4":false,"EnableIPv6":true}' http://d/v1.48/networks/create >/dev/null
docker run -d --name e2ec-any --network e2ec-six -p 18182:80 nginx:alpine >/dev/null; wait_port 127.0.0.1 18182
check "a container without IPv4 has its port on the Mac" "200 200" sh -c 'for h in 127.0.0.1 "[::1]"; do curl -s -g -m 3 -o /dev/null -w "%{http_code} " "http://$h:18182"; done'
docker rm -f e2ec-any >/dev/null

echo "== programs that can't start" # with the text and the status that people look for
printf 'FROM %s\nRUN printf "echo hi\\n" > /a && printf "#!/bin/sh\\r\\n" > /b && chmod +x /a /b\n' $A | docker build -q -t e2ec-img - >/dev/null
check "not a program for this machine" "exec /a: exec format error exit=255" sh -c 'echo $(docker run --rm e2ec-img /a 2>&1; echo exit=$?)'
check "a script with Windows line ends" "exec /b: no such file or directory exit=255" sh -c 'echo $(docker run --rm e2ec-img /b 2>&1; echo exit=$?)'
check "the same through exec" "exec /a: exec format error exit=255" sh -c 'docker run -d --name e2ec-b e2ec-img sleep 30 >/dev/null; echo $(docker exec e2ec-b /a 2>&1; echo exit=$?); docker rm -f e2ec-b >/dev/null'

echo "== kernel"
check "the old iptables, which images up to Alpine 3.18 have" "MASQUERADE" docker run --rm --cap-add NET_ADMIN alpine:3.18 sh -c 'apk add -q iptables; iptables -t nat -A POSTROUTING -j MASQUERADE; iptables -t nat -S; iptables -V'

echo "== swarm"
check "swarm init picks the address itself" "is now a manager" docker swarm init
docker service create -q --detach --name e2ec-web --replicas 2 -p 18184:80 nginx:alpine >/dev/null; wait_port 127.0.0.1 18184
check "a service's port on the Mac" "nginx" curl -sS -m 5 -I http://127.0.0.1:18184
docker service update -q --detach --publish-rm 80 --publish-add 18185:80 e2ec-web >/dev/null; wait_port 127.0.0.1 18185
check "a changed port" "nginx refused" sh -c 'echo $(curl -sS -m 5 -I http://127.0.0.1:18185 | grep -o nginx) $(nc -z 127.0.0.1 18184 || echo refused)'
$D stop >/dev/null; $D start >/dev/null; wait_port 127.0.0.1 18185
check "it comes back after a restart, without being asked" "nginx" curl -sS -m 5 -I http://127.0.0.1:18185
docker service rm e2ec-web >/dev/null; sleep 1
check "the port goes with the service" "refused" sh -c 'nc -z 127.0.0.1 18185 || echo refused'

cleanup
echo; echo "passed $pass, failed $fail"
[ "$fail" = 0 ]
