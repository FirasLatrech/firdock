#!/bin/bash
# `firdock import` tests. Needs a running VM and OrbStack. Real imports only ever use --only with
# firdock-import-test-* names, and only those names are created and removed, on both engines.
# The full source is touched by --dry-run alone. A real refused import runs against a fake engine.
cd "$(dirname "$0")/.."
BIN="$PWD/target/release/firdock"
O() { DOCKER_CONTEXT= DOCKER_HOST="unix://$HOME/.orbstack/run/docker.sock" docker "$@"; }
D() { DOCKER_CONTEXT= DOCKER_HOST="unix://${FIRDOCK_HOME:-$HOME/.firdock-dev}/run/docker.sock" docker "$@"; }
PRE=firdock-import-test
HELPER_LABEL=dev.firdock.import.helper
pass=0; fail=0
ok() { pass=$((pass+1)); echo "ok   $1"; }
bad() { fail=$((fail+1)); echo "FAIL $1: ${2:0:600}"; }
eq() { if [ "$2" == "$3" ]; then ok "$1"; else bad "$1" "wanted [$2], got [$3]"; fi; }
has() { if [[ "$3" == *"$2"* ]]; then ok "$1"; else bad "$1" "wanted '$2' in: $3"; fi; }
hasnt() { if [[ "$3" != *"$2"* ]]; then ok "$1"; else bad "$1" "did not want '$2' in: $3"; fi; }

T="$PWD/target/e2e-import"; rm -rf "$T"; mkdir -p "$T/bind"; echo from-mac > "$T/bind/f"
TMPD=""
remove_on() { # engine
    local e="$1"
    $e ps -a --filter "name=$PRE" --format '{{.Names}}' | grep "^$PRE" | while read -r c; do $e rm -fv "$c" >/dev/null; done
    $e ps -aq --filter "label=$HELPER_LABEL" | while read -r c; do $e rm -f "$c" >/dev/null; done
    $e images --format '{{.Repository}}:{{.Tag}}' | grep "^$PRE" | while read -r i; do $e rmi -f "$i" >/dev/null; done
    $e volume ls -q | grep "^$PRE" | while read -r v; do $e volume rm -f "$v" >/dev/null; done
    $e network ls --format '{{.Name}}' | grep "^$PRE" | while read -r n; do $e network rm "$n" >/dev/null; done
}
reset_dest() {
    remove_on D
    # An untagged image a test container left behind has no name to match on.
    [ -s "$T/dest-untagged" ] && { D rmi -f "$(cat "$T/dest-untagged")" >/dev/null 2>&1; rm -f "$T/dest-untagged"; }
}
cleanup() {
    [ -n "$MOCK" ] && kill "$MOCK" 2>/dev/null
    reset_dest; remove_on O
    [ -s "$T/old-id" ] && O rmi -f "$(cat "$T/old-id")" >/dev/null 2>&1
    [ -n "$TMPD" ] && rm -rf "$TMPD"
    rm -rf "${FIRDOCK_HOME:-$HOME/.firdock-dev}/import-partial"
}
trap cleanup EXIT
cleanup
TMPD="$(mktemp -d /tmp/firdock-e2e-import.XXXXXX)"

snap() { # engine: everything it holds, not just the test names
    $1 ps -a --no-trunc --format '{{.ID}} {{.Names}} {{.State}}' | sort
    $1 images --no-trunc --format '{{.ID}} {{.Repository}}:{{.Tag}}' | sort
    $1 volume ls -q | sort
    $1 network ls --no-trunc --format '{{.ID}} {{.Name}}' | sort
}
sum() { # engine, volume: path, owner, mode, type, file links, link target, size, mtime, checksum
    $1 run --rm --name "$PRE-sum-$$" -v "$2":/d:ro alpine:3.23 sh -c '
        cd /d && find . | sort | while IFS= read -r f; do
            stat -c "%n|%u|%g|%a|%F" "$f"
            if [ -L "$f" ]; then readlink "$f"
            elif [ -f "$f" ]; then stat -c "%h|%s|%Y" "$f"; sha256sum < "$f"; fi
        done'
}
helpers() { echo "$(O ps -aq --filter "label=$HELPER_LABEL")$(D ps -aq --filter "label=$HELPER_LABEL")"; }
view() { $1 inspect "$2" | jq -cS '.[0] | [.Config.Env, .Config.Cmd, .Config.Entrypoint, .Config.Labels, .Config.ExposedPorts, .Config.Image, .HostConfig.RestartPolicy, .HostConfig.PortBindings, .HostConfig.NetworkMode, (.Mounts | map({Type, Name, Destination, RW}) | sort_by(.Destination)), (.NetworkSettings.Networks | keys), .NetworkSettings.Networks["'$PRE'-net"].Aliases]'; }
imp() { "$BIN" import "$@"; }

echo "== set up the source"
O network create --subnet 10.251.77.0/24 --label proj=one --label com.docker.compose.project=$PRE-proj --label com.docker.compose.network=net $PRE-net >/dev/null
O volume create --label kept=yes --label com.docker.compose.project=$PRE-proj --label com.docker.compose.volume=vol $PRE-vol >/dev/null
O run --rm --name $PRE-seed -v $PRE-vol:/d alpine:3.23 sh -c '
    cd /d; echo hello > plain; head -c 64000000 /dev/urandom > big.bin; truncate -s 5M sparse
    mkdir -p "dir with space/nested" empty; echo x > "dir with space/nested/fïle"
    chown 123:456 plain; chmod 640 plain; ln -s plain link; ln plain hard
    chown -R 999:999 "dir with space"; chmod 4755 empty; chown 70:71 /d; chmod 0700 /d'
commit() { # image, marker
    O run --name $PRE-seed alpine:3.23 sh -c "echo $2 > /marker" >/dev/null
    O commit $PRE-seed "$1" >/dev/null; O rm $PRE-seed >/dev/null
}
commit $PRE-img:1 tiny
O tag $PRE-img:1 $PRE-img:2
commit $PRE-moved:1 old
O create --name $PRE-stopped --label com.docker.compose.project=$PRE-other $PRE-moved:1 cat /marker >/dev/null
O image inspect $PRE-moved:1 --format '{{.Id}}' > "$T/old-id"
commit $PRE-moved:1 new
O run -d --name $PRE-app --restart unless-stopped -e A=one -e "B=two words" \
    -l com.docker.compose.project=$PRE-proj -l com.docker.compose.service=app -l custom=lab \
    -p 127.0.0.1:18765:80 --network $PRE-net --network-alias appalias \
    -v $PRE-vol:/vol -v /anon -v "$T/bind":/bind:ro --entrypoint /bin/sh $PRE-img:1 -c 'echo anon > /anon/data; exec sleep 100000' >/dev/null
sleep 1
ANON="$(O inspect $PRE-app | jq -r '.[0].Mounts[] | select(.Destination=="/anon") | .Name')"
SRC_STARTED="$(O inspect $PRE-app --format '{{.State.StartedAt}}')"
SRC_VIEW="$(view O $PRE-app)"
SRC_SUM="$(sum O $PRE-vol)"
SRC_SNAP="$(snap O)"
source_same() { # everything on the source, so another program using OrbStack shows up here by name
    local d; d="$(diff <(echo "$SRC_SNAP") <(snap O))"
    if [ -z "$d" ]; then ok "source unchanged after $1"; else bad "source unchanged after $1" "$d"; fi
}
ONLY_ALL=(--only $PRE-app --only $PRE-stopped --only $PRE-vol --only $PRE-img)

echo "== refusals and options"
reset_dest; DEST_SNAP="$(snap D)"
out="$(imp --dry-run 2>&1)"; code=$?
eq "full dry-run exits 1 because it can't fit" 1 "$code"
has "full dry-run says not enough disk" "not enough free disk" "$out"
has "full dry-run lists sizes" "Free:" "$out"
has "refusal points at --only" "--only" "$out"
has "no --from says which source" "Source: orbstack" "$out"
has "no --from says it chose" "chosen because" "$out"
has "full dry-run warns about a running volume" "is in use by running" "$out"
source_same "full dry-run"
eq "dest unchanged after full dry-run" "$DEST_SNAP" "$(snap D)"
out="$(imp --dry-run --json 2>/dev/null)"; code=$?
eq "--json refusal exits 1" 1 "$code"
eq "--json is all valid lines" 0 "$(echo "$out" | jq -e . >/dev/null 2>&1; echo $?)"
has "--json refusal ends in error" "not enough free disk" "$(echo "$out" | tail -1 | jq -r .error)"
out="$(imp --only $PRE-nothing-here 2>&1)"; code=$?
eq "unknown --only exits 1" 1 "$code"; has "unknown --only is named" "$PRE-nothing-here" "$out"
out="$(imp --from "${FIRDOCK_HOME:-$HOME/.firdock-dev}/run/docker.sock" --dry-run 2>&1)"; has "refuses itself as source" "is Firdock itself" "$out"
out="$(imp --from /nonexistent.sock --dry-run 2>&1)"; has "dead --from is refused" "isn't running" "$out"
out="$(imp --bogus 2>&1)"; has "unknown option" "unknown option" "$out"
out="$(imp --from orbstack --dry-run --only $PRE-img 2>&1)"; has "--from orbstack" "Source: orbstack" "$out"

cat > "$TMPD/mock.py" <<'PY'
# A fake engine. "huge" advertises 100 TB, "cut" drops every data stream halfway.
import json, socketserver, sys
mode, path, log = sys.argv[1:4]
T = 100 * 10**12
name = "firdock-import-test-" + mode
DF = {"LayersSize": T if mode == "huge" else 1000, "Containers": [], "BuildCache": [],
      "Images": [{"Id": "sha256:aa", "RepoTags": [name + ":1"], "Size": T if mode == "huge" else 1000, "SharedSize": 0, "Labels": None}],
      "Volumes": [{"Name": name + "-vol", "Driver": "local", "Labels": {}, "Options": None, "UsageData": {"Size": T if mode == "huge" else 1000}}]}
class H(socketserver.StreamRequestHandler):
    def handle(self):
        line = self.rfile.readline().decode(); length = 0
        while True:
            h = self.rfile.readline().decode().strip()
            if not h: break
            if h.lower().startswith("content-length:"): length = int(h.split(":")[1])
        self.rfile.read(length)
        method, url = line.split()[:2]
        open(log, "a").write(f"{method} {url}\n")
        def send(body, code=200):
            b = json.dumps(body).encode()
            self.wfile.write(b"HTTP/1.1 %d X\r\nContent-Length: %d\r\n\r\n" % (code, len(b)) + b)
        if url.endswith("/get") or "/archive" in url:
            self.wfile.write(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n400\r\n" + b"\0" * 1024 + b"\r\n")
        elif url.startswith("/images/alpine"): send({}, 404 if method == "GET" else 200)
        elif url.startswith("/images/create"): send({"status": "pulled"})
        elif url == "/system/df": send(DF)
        elif url == "/networks": send([])
        elif url == "/info": send({"DriverStatus": []})
        elif url == "/_ping": send({})
        elif method == "POST" and url.startswith("/containers/create"): send({"Id": "h"}, 201)
        elif method == "DELETE": send({}, 200)
        else: send({})
socketserver.UnixStreamServer(path, H).serve_forever()
PY
mock() { # mode
    rm -f "$TMPD/s" "$TMPD/log"; python3 "$TMPD/mock.py" "$1" "$TMPD/s" "$TMPD/log" & MOCK=$!
    for _ in $(seq 1 50); do [ -S "$TMPD/s" ] && break; sleep 0.1; done
}
stop_mock() { kill "$MOCK"; wait "$MOCK" 2>/dev/null; MOCK=; }

mock huge; DEST_SNAP="$(snap D)"
out="$(imp --from "$TMPD/s" 2>&1)"; code=$?
eq "real run, too big: exits 1" 1 "$code"
has "real run, too big: refused" "not enough free disk" "$out"
has "real run, too big: names the size" "200000.0 GB" "$out"
hasnt "real run, too big: no data read" "/get" "$(cat "$TMPD/log")"
hasnt "real run, too big: no helper made" "/containers/create" "$(cat "$TMPD/log")"
eq "real run, too big: dest unchanged" "$DEST_SNAP" "$(snap D)"
stop_mock

mock cut
out="$(imp --from "$TMPD/s" --json 2>/dev/null)"; code=$?
eq "cut streams: exits 1" 1 "$code"
has "missing helper image is pulled" "POST /images/create?fromImage=alpine&tag=3.23" "$(cat "$TMPD/log")"
has "pulled helper image is removed again" "DELETE /images/alpine:3.23" "$(cat "$TMPD/log")"
has "helper on the source is mounted through a never-started container" "/archive?path=/data" "$(cat "$TMPD/log")"
hasnt "helper is never started" "/start" "$(cat "$TMPD/log")"
has "cut streams: image reported" "image firdock-import-test-cut:1" "$(echo "$out" | tail -1 | jq -r .error)"
has "cut streams: volume reported" "volume firdock-import-test-cut-vol" "$(echo "$out" | tail -1 | jq -r .error)"
eq "cut streams: no partial image" "" "$(D images -q $PRE-cut:1)"
eq "cut streams: no partial volume" "" "$(D volume ls -q | grep "^$PRE-cut")"
eq "cut streams: dest helper removed" "" "$(D ps -aq --filter "label=$HELPER_LABEL")"
eq "cut streams: no marker left" "" "$(ls "${FIRDOCK_HOME:-$HOME/.firdock-dev}/import-partial" 2>/dev/null)"
stop_mock

echo "== dry run with a selection"
DEST_SNAP="$(snap D)"
out="$(imp --dry-run "${ONLY_ALL[@]}" 2>&1)"; code=$?
eq "dry-run exits 0" 0 "$code"
has "dry-run lists the volume with size" "Would import volume $PRE-vol (" "$out"
has "dry-run lists the image" "Would import image $PRE-img:1" "$out"
has "dry-run lists the container" "Would import container $PRE-app" "$out"
has "dry-run warns about the running container's volume" "in use by running $PRE-app" "$out"
eq "dry-run changes nothing on dest" "$DEST_SNAP" "$(snap D)"
source_same "selected dry-run"

echo "== kinds"
out="$(imp --volumes --only $PRE-vol 2>&1)"; eq "--volumes exits 0" 0 "$?"
eq "--volumes brings the volume" "$PRE-vol" "$(D volume ls -q | grep "^$PRE")"
eq "--volumes brings no image" "" "$(D images -q $PRE-img:1)"
eq "--volumes brings no container" "" "$(D ps -aq --filter name=$PRE)"
reset_dest
out="$(imp --images --only $PRE-img 2>&1)"; eq "--images exits 0" 0 "$?"
eq "--images brings every tag" "$PRE-img:1 $PRE-img:2 " "$(D images --format '{{.Repository}}:{{.Tag}}' | grep "^$PRE" | sort | tr '\n' ' ')"
eq "--images brings no volume" "" "$(D volume ls -q | grep "^$PRE")"
eq "--images brings no network" "" "$(D network ls --format '{{.Name}}' | grep "^$PRE")"
reset_dest

echo "== full import of the test project, as JSON"
out="$(/usr/bin/time -l "$BIN" import --json --only $PRE-proj --only $PRE-stopped 2>"$T/time")"; code=$?
eq "import exits 0" 0 "$code"
eq "--json lines all parse" 0 "$(echo "$out" | jq -e . >/dev/null 2>&1; echo $?)"
eq "final line is done" true "$(echo "$out" | tail -1 | jq -r .done)"
has "progress has current and total" '"total"' "$(echo "$out" | grep '"step":"volume"')"
rss="$(awk '/maximum resident/ {print $1}' "$T/time")"
if [ "${rss:-999999999}" -lt 30000000 ]; then ok "copied a 69 MB volume in $((rss/1000000)) MB of memory"; else bad "memory" "max rss $rss"; fi
eq "volume matches byte for byte" "$SRC_SUM" "$(sum D $PRE-vol)"
eq "volume root owner and mode kept" "70 71 700" "$(D run --rm -v $PRE-vol:/d:ro alpine:3.23 stat -c '%u %g %a' /d)"
eq "volume labels kept" "yes" "$(D volume inspect $PRE-vol --format '{{index .Labels "kept"}}')"
eq "anonymous volume copied" "$(sum O "$ANON")" "$(sum D "$ANON")"
eq "container matches the source" "$SRC_VIEW" "$(view D $PRE-app)"
eq "container is not started" created "$(D inspect $PRE-app --format '{{.State.Status}}')"
eq "restart policy kept" unless-stopped "$(D inspect $PRE-app --format '{{.HostConfig.RestartPolicy.Name}}')"
eq "compose label kept" $PRE-proj "$(D inspect $PRE-app --format '{{index .Config.Labels "com.docker.compose.project"}}')"
eq "custom label kept" lab "$(D inspect $PRE-app --format '{{index .Config.Labels "custom"}}')"
eq "project groups" $PRE-app "$(D ps -a --filter label=com.docker.compose.project=$PRE-proj --format '{{.Names}}')"
eq "network subnet kept" 10.251.77.0/24 "$(D network inspect $PRE-net --format '{{(index .IPAM.Config 0).Subnet}}')"
eq "network driver kept" bridge "$(D network inspect $PRE-net --format '{{.Driver}}')"
eq "network labels kept" one "$(D network inspect $PRE-net --format '{{index .Labels "proj"}}')"
eq "image content kept" tiny "$(D run --rm --entrypoint cat $PRE-img:1 /marker)"
eq "moved tag: not imported as a tag from the old container" "" "$(D images -q $PRE-moved:1)"
eq "moved tag: container keeps its old image" old "$(D start -a $PRE-stopped)"
D inspect $PRE-stopped --format '{{.Image}}' > "$T/dest-untagged"
eq "no helpers left" "" "$(helpers)"
eq "source volume still matches" "$SRC_SUM" "$(sum O $PRE-vol)"
eq "source container not restarted" "$SRC_STARTED" "$(O inspect $PRE-app --format '{{.State.StartedAt}}')"
eq "source container still running" running "$(O inspect $PRE-app --format '{{.State.Status}}')"
eq "source container unchanged" "$SRC_VIEW" "$(view O $PRE-app)"
source_same "import"

echo "== second run"
DEST_SNAP="$(snap D)"; DEST_ID="$(D inspect $PRE-app --format '{{.Id}}')"
out="$(imp --json --only $PRE-proj --only $PRE-stopped)"; eq "second run exits 0" 0 "$?"
eq "second run imports nothing" 0 "$(echo "$out" | tail -1 | jq -r .imported)"
if [ "$(echo "$out" | tail -1 | jq -r .skipped)" -ge 3 ]; then ok "second run reports skips"; else bad "second run reports skips" "$out"; fi
has "second run says why" "already present" "$(echo "$out" | grep skipped)"
eq "second run changes nothing on dest" "$DEST_SNAP" "$(snap D)"
eq "second run keeps the same container" "$DEST_ID" "$(D inspect $PRE-app --format '{{.Id}}')"
eq "volume still matches" "$SRC_SUM" "$(sum D $PRE-vol)"
source_same "second run"
reset_dest

echo "== never overwrites"
D volume create $PRE-vol >/dev/null
D run --rm -v $PRE-vol:/d alpine:3.23 sh -c 'echo firdock-data > /d/mine'
D run --name $PRE-seed alpine:3.23 sh -c 'echo firdock-image > /marker' >/dev/null
D commit $PRE-seed $PRE-img:1 >/dev/null; D rm $PRE-seed >/dev/null
D create --name $PRE-app --label mine=yes alpine:3.23 true >/dev/null
D network create --subnet 10.251.78.0/24 $PRE-net >/dev/null
ID="$(D inspect $PRE-app --format '{{.Id}}')"; NET="$(D network inspect $PRE-net --format '{{.Id}}')"
out="$(imp "${ONLY_ALL[@]}" 2>&1)"; eq "import beside existing data exits 0" 0 "$?"
has "says the volume is there" "volume $PRE-vol: already present" "$out"
has "warns about the different image" "image $PRE-img:1 already exists on Firdock with different content" "$out"
eq "dest volume untouched" firdock-data "$(D run --rm -v $PRE-vol:/d:ro alpine:3.23 cat /d/mine)"
eq "dest volume got no source files" "" "$(D run --rm -v $PRE-vol:/d:ro alpine:3.23 ls /d | grep plain)"
eq "dest image tag untouched" firdock-image "$(D run --rm $PRE-img:1 cat /marker)"
eq "other tag still imported" tiny "$(D run --rm --entrypoint cat $PRE-img:2 /marker)"
eq "dest container untouched" "$ID yes" "$(D inspect $PRE-app --format '{{.Id}} {{index .Config.Labels "mine"}}')"
eq "dest network untouched" "$NET" "$(D network inspect $PRE-net --format '{{.Id}}')"
D inspect $PRE-stopped --format '{{.Image}}' > "$T/dest-untagged" 2>/dev/null
source_same "import beside existing data"
reset_dest

echo "== subnet in use"
D network create --subnet 10.251.77.0/24 $PRE-occupy >/dev/null
out="$(imp --containers --only $PRE-app 2>&1)"; eq "import with a taken subnet exits 0" 0 "$?"
has "says the subnet moved" "subnet isn't free" "$out"
sub="$(D network inspect $PRE-net --format '{{(index .IPAM.Config 0).Subnet}}')"
if [ -n "$sub" ] && [ "$sub" != 10.251.77.0/24 ]; then ok "network got another subnet ($sub)"; else bad "network got another subnet" "$sub"; fi
eq "labels survive the move" one "$(D network inspect $PRE-net --format '{{index .Labels "proj"}}')"
reset_dest

echo "== --start"
out="$(imp --containers --start --only $PRE-app --only $PRE-stopped 2>&1)"; eq "--start exits 0" 0 "$?"
has "--start reports one started" "started 1" "$out"
D inspect $PRE-stopped --format '{{.Image}}' > "$T/dest-untagged"
eq "running on the source: started" running "$(D inspect $PRE-app --format '{{.State.Status}}')"
eq "not running on the source: left alone" created "$(D inspect $PRE-stopped --format '{{.State.Status}}')"
eq "started container sees its volume" hello "$(D exec $PRE-app cat /vol/plain)"
eq "started container sees its anonymous volume" anon "$(D exec $PRE-app cat /anon/data)"
eq "started container sees the Mac bind mount" from-mac "$(D exec $PRE-app cat /bind/f)"
eq "--start left the source running" "$SRC_STARTED" "$(O inspect $PRE-app --format '{{.State.StartedAt}}')"
reset_dest

wait_helper() { for _ in $(seq 1 2000); do [ -n "$(O ps -aq --filter "label=$HELPER_LABEL")" ] && return 0; sleep 0.01; done; return 1; }
# Both early, as the helpers are being made, and later, with the stream underway.
for sig in INT TERM INT:0.15 TERM:0.3; do
    delay="${sig#*:}"; [ "$delay" == "$sig" ] && delay=0; sig="${sig%:*}"
    echo "== $sig during a volume copy, after ${delay}s"
    "$BIN" import --volumes --only $PRE-vol >"$T/out" 2>&1 & pid=$!
    wait_helper || bad "$sig: helper appeared" "no helper seen"
    sleep "$delay"
    kill -$sig $pid; wait $pid; code=$?
    eq "$sig: exits 130" 130 "$code"
    eq "$sig: helpers removed" "" "$(helpers)"
    eq "$sig: partial volume removed" "" "$(D volume ls -q | grep "^$PRE")"
    eq "$sig: source unchanged" "$SRC_SUM" "$(sum O $PRE-vol)"
done
source_same "interrupts"

echo "== killed during a volume copy"
"$BIN" import --volumes --only $PRE-vol >"$T/out" 2>&1 & pid=$!
wait_helper || bad "kill: helper appeared" "no helper seen"
kill -9 $pid; wait $pid 2>/dev/null
out="$(imp --volumes --only $PRE-vol 2>&1)"; eq "rerun after kill exits 0" 0 "$?"
hasnt "rerun doesn't take the partial copy as present" "already present" "$out"
eq "rerun after kill: volume matches" "$SRC_SUM" "$(sum D $PRE-vol)"
eq "rerun after kill: helpers swept" "" "$(helpers)"
out="$(imp --volumes --only $PRE-vol 2>&1)"; has "then it counts as present" "already present" "$out"
source_same "kill"

echo
echo "$pass passed, $fail failed"
[ "$fail" = 0 ]
