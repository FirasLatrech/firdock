#!/bin/bash
# What macOS knows and Docker uses: the user's SSH agent, the certificates they trust and their proxies.
#
# All of it is made up here: SSH agents with keys of their own, a registry with a private certificate authority, and
# proxies that write down who uses them. A folder takes the place of macOS's settings (FIRDOCK_MAC_SETTINGS), so this
# Mac's real ones are never read. Restarts the VM of FIRDOCK_HOME, and leaves it stopped. Needs the internet.
cd "$(dirname "$0")/.."
D="$PWD/target/release/firdock"; H="${FIRDOCK_HOME:-$HOME/.firdock-dev}"
export DOCKER_HOST="unix://$H/run/docker.sock" BUILDX_BUILDER=default
unset DOCKER_CONTEXT
pass=0; fail=0
check() { # name, expected substring, command...
    local name="$1" want="$2"; shift 2
    local out; out="$("$@" 2>&1)"
    if [[ "$out" == *"$want"* ]]; then pass=$((pass+1)); echo "ok   $name"
    else fail=$((fail+1)); echo "FAIL $name: wanted '$want', got: ${out:0:600}"; fi
}

M="$H/e2e-mac"; NET=e2e-corp; REG=172.30.7.2:5000; NAME=registry.e2e.corp; PORT=18770
cleanup() {
    docker rm -f e2e-registry e2e-stays e2e-peer e2e-proxy >/dev/null 2>&1; docker network rm $NET >/dev/null 2>&1
    "$D" machine delete e2e-mac >/dev/null 2>&1
    "$D" stop >/dev/null </dev/null
    jobs -p | xargs kill 2>/dev/null; [ ! -f "$M/agents" ] || xargs kill <"$M/agents" 2>/dev/null
    rm -rf "${M:?}"
}
trap cleanup EXIT
rm -rf "${M:?}"; mkdir -p "$M/docker"; chmod 700 "$M"
# The user's own settings for the docker client lead to their keychain.
ln -s "${DOCKER_CONFIG:-$HOME/.docker}/cli-plugins" "$M/docker/cli-plugins"
echo '{"auths": {"none.invalid": {"auth": "bm9uZTpub25l"}}}' >"$M/docker/config.json"; export DOCKER_CONFIG="$M/docker"

agent() { # name: an SSH agent with one key, called e2e-<name>
    ssh-keygen -q -t ed25519 -N '' -C "e2e-$1" -f "$M/$1.key"
    mkdir "$M/ssh-$1"; ssh-agent -a "$M/ssh-$1/agent" | sed -n 's/.*AGENT_PID=\([0-9]*\);.*/\1/p' >>"$M/agents"
    SSH_AUTH_SOCK="$M/ssh-$1/agent" ssh-add -q "$M/$1.key" 2>/dev/null
}
start() { FIRDOCK_MAC_SETTINGS="$M" "$D" start </dev/null >/dev/null; }
changed() { notifyutil -p "$M" >/dev/null; sleep "${1:-0.5}"; } # what securityd and configd do when a setting changes
proxies() { # KEY VALUE...: macOS's proxy settings
    { echo '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>ExceptionsList</key><array><string>*.direct.corp</string><string>example.org</string></array>'
      while [ $# -gt 0 ]; do echo "<key>$1</key>"; case $2 in [0-9]*[!0-9]*|[!0-9]*) echo "<string>$2</string>";; *) echo "<integer>$2</integer>";; esac; shift 2; done
      echo '</dict></plist>'; } >"$M/proxies.plist"; }
used() { sleep 0.2; cat "$M/proxy.log"; }
forget() { : >"$M/proxy.log"; }
engine() { docker run --rm --pid=host alpine:3.23 pgrep -x dockerd; }

agent mine; agent named; agent desktop
printf '[req]\ndistinguished_name=d\nx509_extensions=ca\n[d]\n[ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=keyCertSign\n[server]\nsubjectAltName=IP:%s,DNS:%s\n' "${REG%:*}" $NAME >"$M/ssl.cnf"
openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj "/CN=e2e company" -config "$M/ssl.cnf" -keyout "$M/ca.key" -out "$M/ca.pem" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj "/CN=$NAME" -config "$M/ssl.cnf" -keyout "$M/server.key" -out "$M/server.csr" 2>/dev/null
openssl x509 -req -in "$M/server.csr" -CA "$M/ca.pem" -CAkey "$M/ca.key" -CAcreateserial -days 30 -extfile "$M/ssl.cnf" -extensions server -out "$M/server.pem" 2>/dev/null
"$D" stop >/dev/null </dev/null
SSH_AUTH_SOCK="$M/ssh-mine/agent" start

echo "== SSH agent"
S=/run/host-services/ssh-auth.sock
printf 'FROM alpine:3.23\nRUN apk add -q --no-cache openssh-client-default\n' | docker build -q -t e2e-ssh - >/dev/null
check "a container uses the Mac's agent" "e2e-mine" docker run --rm -v $S:$S -e SSH_AUTH_SOCK=$S e2e-ssh ssh-add -l
check "without being root" "e2e-mine" docker run --rm -u 1234:1234 --cap-drop ALL -v $S:/agent.sock:ro -e SSH_AUTH_SOCK=/agent.sock e2e-ssh ssh-add -l
check "and can sign with its key" "signed" docker run --rm -u 1234 --mount type=bind,src=$S,target=$S -e SSH_AUTH_SOCK=$S -v "$M/mine.key.pub:/key.pub" e2e-ssh sh -c 'ssh-add -T /key.pub && echo signed'
check "mounted as \$SSH_AUTH_SOCK" "e2e-mine" docker run --rm -u 1234 -v "$M/ssh-mine/agent:/agent.sock" -e SSH_AUTH_SOCK=/agent.sock e2e-ssh ssh-add -l
check "20 at once" "20" sh -c "docker run --rm -v $S:$S -e SSH_AUTH_SOCK=$S e2e-ssh sh -c 'for i in \$(seq 20); do ssh-add -l & done | grep -c e2e-mine'"
printf 'services:\n  git:\n    image: e2e-ssh\n    command: ssh-add -l\n    volumes: ["%s:%s"]\n    environment: ["SSH_AUTH_SOCK=%s"]\n' $S $S $S >"$M/compose.yml"
check "from a Compose file" "e2e-mine" docker compose -p e2emac -f "$M/compose.yml" run --rm git
printf 'FROM e2e-ssh\nRUN --mount=type=ssh ssh-add -l >/keys\nCMD cat /keys\n' >"$M/Dockerfile"
check "docker build --ssh default" "e2e-named" sh -c "SSH_AUTH_SOCK='$M/ssh-named/agent' docker build -q --ssh default -t e2e-ssh-build -f '$M/Dockerfile' '$M' >/dev/null && docker run --rm e2e-ssh-build"
printf 'Host github.com\n  IdentityAgent /nowhere\nHost *\n  IdentityAgent "%s"\n' "$M/ssh-named/agent" >"$M/ssh-config"
check "the agent named in ~/.ssh/config, like 1Password's" "e2e-named" docker run --rm -v $S:$S -e SSH_AUTH_SOCK=$S e2e-ssh ssh-add -l
rm "$M/ssh-config"; echo "$M/ssh-desktop/agent" >"$M/launchd-ssh-auth-sock"; mv "$M/ssh-mine/agent" "$M/ssh-mine/gone"
check "launchd's agent when the daemon's own is gone" "e2e-desktop" docker run --rm -v $S:$S -e SSH_AUTH_SOCK=$S e2e-ssh ssh-add -l
rm "$M/launchd-ssh-auth-sock"
check "a clear end when there's none" "communication with agent failed" docker run --rm -v $S:$S -e SSH_AUTH_SOCK=$S e2e-ssh ssh-add -l
mv "$M/ssh-mine/gone" "$M/ssh-mine/agent"
"$D" machine create alpine e2e-mac </dev/null >/dev/null 2>&1; "$D" run -m e2e-mac -u root apk add -q openssh-client-default </dev/null
check "a Linux machine uses it too" "e2e-mine" "$D" run -m e2e-mac ssh-add -l </dev/null

echo "== certificates"
docker network create --subnet 172.30.7.0/24 $NET >/dev/null
docker run -d --name e2e-registry --network $NET --ip ${REG%:*} -p 127.0.0.1:$PORT:5000 -v "$M:/m:ro" -e REGISTRY_HTTP_TLS_CERTIFICATE=/m/server.pem -e REGISTRY_HTTP_TLS_KEY=/m/server.key registry:2 >/dev/null
docker run -d --name e2e-stays --stop-signal KILL alpine:3.23 sleep 9999 >/dev/null; stays="$(docker inspect -f '{{.State.StartedAt}}' e2e-stays)"
for _ in $(seq 50); do curl -s -k -o /dev/null "https://127.0.0.1:$PORT/v2/" && break; sleep 0.1; done
docker tag alpine:3.23 $REG/app:1
login() { curl -s -X POST -H 'Content-Type: application/json' -d "{\"username\":\"me\",\"password\":\"secret\",\"serveraddress\":\"$1\"}" --unix-socket "$H/run/docker.sock" http://d/auth; }
from() { printf 'FROM %s/app:1\nRUN echo built >/b\nCMD cat /b\n' "$1" | docker build -q --no-cache --pull -t e2e-from - && docker run --rm e2e-from; }
check "a company's registry isn't trusted at first" "certificate signed by unknown authority" docker push $REG/app:1
check "login isn't either" "certificate signed by unknown authority" login $REG
before="$(engine)"
cp "$M/ca.pem" "$M/certificates.pem"; changed
check "push, once macOS trusts its certificate" "digest: sha256" docker push $REG/app:1
docker rmi $REG/app:1 >/dev/null
check "pull" "Downloaded newer image" docker pull $REG/app:1
check "login" "Login Succeeded" login $REG
check "build from it" "built" from $REG
check "all that without a new engine" "$before" engine
: >"$M/certificates.pem"; changed
check "not trusted any more when macOS doesn't" "certificate signed by unknown authority" docker pull $REG/app:1
cp "$M/ca.pem" "$M/certificates.pem"; "$D" stop >/dev/null </dev/null; SSH_AUTH_SOCK="$M/ssh-mine/agent" start
docker start e2e-registry e2e-stays >/dev/null; stays="$(docker inspect -f '{{.State.StartedAt}}' e2e-stays)"
for _ in $(seq 50); do curl -s -k -o /dev/null "https://127.0.0.1:$PORT/v2/" && break; sleep 0.1; done
check "pull after a restart" "$REG/app:1" docker pull $REG/app:1
printf 'FROM alpine:3.23\nADD https://%s/v2/ /answer\nCMD cat /answer\n' $REG >"$M/Dockerfile.add"
check "a build's downloads trust it too" "{}" sh -c "docker build -q --no-cache -t e2e-from -f '$M/Dockerfile.add' '$M' >/dev/null && docker run --rm e2e-from"
check "and git" "not found" docker run --rm --privileged --pid=host --network none alpine:3.23 nsenter -t 1 -m -n -- git ls-remote https://$REG/x

echo "== proxies" # Only the proxy knows the registry's name.
forget; ./scripts/e2e-proxy.py http $((PORT+1)) "$M/proxy.log" $NAME=127.0.0.1:$PORT secret.corp=refuse & ./scripts/e2e-proxy.py socks $((PORT+2)) "$M/proxy.log" $NAME=127.0.0.1:$PORT &
H1=(HTTPEnable 1 HTTPProxy 127.0.0.1 HTTPPort $((PORT+1)) HTTPSEnable 1 HTTPSProxy localhost HTTPSPort $((PORT+1)))
web() { docker run --rm alpine:3.23 wget -q -T 15 -O /dev/null "$@" && echo fetched; }
check "no proxy: the name isn't known" "no such host" docker pull $NAME:5000/app:1
before="$(engine)"
proxies "${H1[@]}"; changed
check "a proxy set while containers run is used by them" "fetched" web https://example.com/
check "for HTTPS" "CONNECT example.com:443" used
check "and for HTTP" "fetched" web http://example.com/
check "which gets whole URLs" "GET http://example.com/" used
forget; docker pull -q alpine:3.23 >/dev/null
check "the engine uses it too" "CONNECT registry-1.docker.io:443" used
forget; check "a step of a build" "CONNECT example.com:443" sh -c "printf 'FROM alpine:3.23\nRUN wget -q -O /dev/null https://example.com/\n' | docker build -q --no-cache - >/dev/null; sleep 0.2; cat '$M/proxy.log'"
forget; "$D" run -m e2e-mac wget -q -O /dev/null https://example.com/ </dev/null
check "a Linux machine" "CONNECT example.com:443" used
docker run -d --name e2e-peer --network $NET nginx:alpine >/dev/null; sleep 0.5; forget
check "containers still reach each other" "Welcome to nginx" docker run --rm --network $NET alpine:3.23 wget -q -O - http://e2e-peer/
check "macOS's exceptions" "fetched" web https://example.org/
check "neither used the proxy" "lines=0" sh -c "sleep 0.2; echo lines=\$(wc -l <'$M/proxy.log' | tr -d ' ')"
check "all that without a new engine" "$before" engine
check "or a restarted container" "$stays" docker inspect -f '{{.State.StartedAt}}' e2e-stays
"$D" stop >/dev/null </dev/null; SSH_AUTH_SOCK="$M/ssh-mine/agent" start; docker start e2e-registry e2e-stays >/dev/null
for _ in $(seq 50); do curl -s -k -o /dev/null "https://127.0.0.1:$PORT/v2/" && break; sleep 0.1; done
stays="$(docker inspect -f '{{.State.StartedAt}}' e2e-stays)"; before="$(engine)"; forget
check "pull from a registry only the proxy can find" "$NAME:5000/app:1" docker pull $NAME:5000/app:1
check "through the proxy" "CONNECT $NAME:5000" used
check "build from it" "built" from $NAME:5000
check "what a proxy refuses" "403 Forbidden by e2e" docker pull secret.corp/app:1
check "containers are given no variables" "none=" docker run --rm alpine:3.23 sh -c 'echo none=$(env | grep -i proxy)'
proxies SOCKSEnable 1 SOCKSProxy 127.0.0.1 SOCKSPort $((PORT+2)); changed; forget; docker rmi $NAME:5000/app:1 >/dev/null
check "a SOCKS proxy instead" "$NAME:5000/app:1" docker pull $NAME:5000/app:1
check "through it" "SOCKS $NAME:5000" used
forget; web https://example.com/ >/dev/null; check "containers too" "SOCKS example.com:443" used
mkdir -p "$M/web"; echo "function FindProxyForURL(url, host) { return host == '$NAME' ? 'PROXY 127.0.0.1:1; PROXY 127.0.0.1:$((PORT+1))' : 'DIRECT'; }" >"$M/web/proxy.pac"
python3 -m http.server $((PORT+3)) --bind 127.0.0.1 -d "$M/web" >/dev/null 2>&1 &
proxies ProxyAutoConfigEnable 1 ProxyAutoConfigURLString "http://127.0.0.1:$((PORT+3))/proxy.pac"; changed; forget; docker rmi $NAME:5000/app:1 >/dev/null
check "a company's proxy file, whose first proxy is off" "$NAME:5000/app:1" docker pull $NAME:5000/app:1
check "through the second" "CONNECT $NAME:5000" used
forget; check "and what it sends straight" "fetched" web https://example.com/
check "goes straight" "lines=0" sh -c "sleep 0.2; echo lines=\$(wc -l <'$M/proxy.log' | tr -d ' ')"
proxies HTTPSEnable 1 HTTPSProxy 127.0.0.1 HTTPSPort 1; changed
check "a proxy that isn't running is named" "the proxy 127.0.0.1:1 is set in macOS but isn't running" docker pull $NAME:5000/app:1
proxies; changed; forget
check "no proxy any more" "fetched" web https://example.com/
check "the engine goes straight too" "alpine:3.23" docker pull alpine:3.23
check "nobody used one" "lines=0" sh -c "sleep 0.2; echo lines=\$(wc -l <'$M/proxy.log' | tr -d ' ')"
check "all that without a new engine" "$before" engine
check "or a restarted container" "$stays" docker inspect -f '{{.State.StartedAt}}' e2e-stays
# Someone runs their proxy in Docker. Its own connections mustn't come back to it.
printf 'FROM alpine:3.23\nRUN apk add -q --no-cache tinyproxy && sed -i "/^Allow/d; /^LogFile/d" /etc/tinyproxy/tinyproxy.conf\nCMD tinyproxy -d\n' | docker build -q -t e2e-proxy - >/dev/null
docker run -d --name e2e-proxy -p 127.0.0.1:$((PORT+4)):8888 e2e-proxy >/dev/null; sleep 1
proxies HTTPSEnable 1 HTTPSProxy 127.0.0.1 HTTPSPort $((PORT+4)); changed
check "a proxy that runs in a container itself" "fetched" web https://example.com/
check "the engine uses it" "alpine:3.23" docker pull alpine:3.23
check "and containers don't" "hosts=0" sh -c "echo hosts=\$(docker logs e2e-proxy 2>&1 | grep -c example.com) engine=\$(docker logs e2e-proxy 2>&1 | grep -c docker.io)"
docker rm -f e2e-proxy >/dev/null
if [ -e "$H/config/daemon.json" ]; then echo "skipped: this VM has a daemon.json of its own"; else
    proxies "${H1[@]}"; "$D" stop >/dev/null </dev/null
    sed 's/^{/{ "proxies": { "https-proxy": "http:\/\/own.corp:3128" },/' image/daemon.json >"$H/config/daemon.json"; start; forget
    check "proxies in daemon.json win" "own.corp" docker pull $NAME:5000/app:1
    check "for containers too" "fetched" web https://example.com/
    check "macOS's isn't used" "lines=0" sh -c "sleep 0.2; echo lines=\$(wc -l <'$M/proxy.log' | tr -d ' ')"
    rm "$H/config/daemon.json"
fi

echo; echo "passed $pass, failed $fail"
[ "$fail" = 0 ]
