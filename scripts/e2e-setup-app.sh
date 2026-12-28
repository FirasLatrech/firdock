#!/bin/bash
# The app's first sheet and its settings, used by a script on a throwaway Mac (scripts/fake-mac.py) with a VM of its
# own. No window opens, and nothing on this Mac changes.
#
#   cargo build --manifest-path ui/Cargo.toml --features drive
#   ./scripts/e2e-setup-app.sh [folder]   with a picture of every step in that folder
cd "$(dirname "$0")/.."
APP="${APP:-$PWD/ui/target/debug/Firdock}"; D="$PWD/target/release/firdock"; SHOTS="$1"
pass=0; fail=0
eq() { if [ "$2" == "$3" ]; then pass=$((pass+1)); echo "ok   $1"; else fail=$((fail+1)); echo "FAIL $1: wanted [${2:0:300}], got [${3:0:300}]"; fi; }
T="$(cd "$(mktemp -d "${TMPDIR:-/tmp}/fda.XXXX")" && pwd -P)"
[ -n "$T" ] || exit 1
M="$T/m"; H="$M/home"
export FIRDOCK_ROOT="$M" FIRDOCK_HOME="$T/f" SHELL=/bin/zsh FIRDOCK_IMAGE_DIR="${FIRDOCK_IMAGE_DIR:-$PWD/image/out}"
unset DOCKER_CONTEXT DOCKER_HOST DOCKER_CONFIG FIRDOCK_MEMORY_GIB FIRDOCK_IDLE_SECS FIRDOCK_CPUS
ln -sf "$D" "$(dirname "$APP")/firdock-cli"
app() { FIRDOCK_UI_DRIVE="$T/ui" "$APP" >"$T/log" 2>&1 </dev/null & PID=$!; }
do_() { python3 scripts/ui.py "$T/ui" "$@" || { fail=$((fail+1)); echo "FAIL $*"; }; }
shot() { [ -z "$SHOTS" ] || do_ 'move 5 5' 'sleep 0.3' "shot $SHOTS/$1.png"; }
state() { "$D" setup --status --json "$@" </dev/null | jq -r .on | xargs; }
c() { "$D" config "$@" </dev/null 2>&1; }
cleanup() { kill "$PID" 2>/dev/null; "$D" stop </dev/null >/dev/null 2>&1; [ "$fail" = 0 ] || { echo "what the app said:"; tail -40 "$T/log"; }; rm -rf "$T"; }
trap cleanup EXIT
place() { do_ text | awk -v t="$1" '{ x=$1; y=$2; w=$3; h=$4; $1=$2=$3=$4=""; sub(/^ +/, ""); if ($0 == t) { print x, y, w, h; exit } }'; }
[ -z "$SHOTS" ] || mkdir -p "$SHOTS"

echo "== the first sheet"
python3 scripts/fake-mac.py "$M"
mkdir -p "$M/Applications/OrbStack.app" "$H/bin"; ln -s "$(command -v docker)" "$H/bin/docker"; echo 'export PATH="$HOME/bin:$PATH"' > "$H/.zshrc"
DOCKER_CONFIG="$H/.docker" docker context create orbstack --description OrbStack --docker host=unix:///nowhere >/dev/null
DOCKER_CONFIG="$H/.docker" docker context use orbstack >/dev/null 2>&1
app; do_ 'wait "OrbStack, as now" 20'; shot 01-welcome
do_ 'size 760 460' 'sleep 0.5'; shot 01-welcome-small; do_ 'size 1080 680' 'sleep 0.5'
touch "$M/cancel"
do_ 'click Set up' 'sleep 0.4'; shot 02-working
do_ 'wait "Almost ready" 60'; shot 03-password-cancelled
eq "docker stays where it was" "true false true false false false false true" "$(state)"
rm "$M/cancel"; "$D" status </dev/null | awk '{print $2; exit}' > "$M/address"
do_ 'click Try again' 'wait "is ready" 60'; shot 04-ready
eq "all but the place of the other engine, and the usual socket" "true false true false false true true true" "$(state)"
do_ 'click Done' 'sleep 0.3'
kill $PID; wait $PID 2>/dev/null; app; do_ 'wait "No containers" 20'
eq "it comes only once" "" "$(do_ text | grep Welcome)"

echo "== settings"
do_ 'key cmd-,' 'wait "docker goes to OrbStack" 20' 'sleep 1'; shot 05-general
do_ 'scroll 600 400 -900'; shot 06-general-more; do_ 'scroll 600 400 900'
switch_of() { set -- $(place "$1"); echo "$((${1%.*} + 620)) $((${2%.*} + 20))"; }
do_ "click $(switch_of 'Use Firdock Dev for docker')" 'wait "docker goes to Firdock Dev." 20'
eq "a switch does what it says" "true" "$(state current)"
mkdir -p "$H/.ssh"; echo "Host elsewhere" > "$H/.ssh/config"
do_ "click $(switch_of 'ssh into Linux machines')" 'wait "ssh ubuntu@firdock-dev" 20'; shot 07-general-ssh
eq "ssh gets one line of ours, before what was there" "true Include Host" "$(state ssh) $(grep -oE '^(Include|Host)' "$H/.ssh/config" | xargs)"
do_ "click $(switch_of 'ssh into Linux machines')" 'wait "know your Linux machines" 20'
eq "and is as it was once that's turned off" "false Host elsewhere" "$(state ssh) $(cat "$H/.ssh/config")"
do_ "click $(switch_of 'ssh into Linux machines')" 'wait "ssh ubuntu@firdock-dev" 20'
set -- $(place "Docker's usual socket"); do_ "click $((${1%.*} + 620)) $((${2%.*} + 31))" 'wait "docker.sock find Firdock Dev." 20'
eq "programs that only look at the usual place find it" "true $FIRDOCK_HOME/run/docker.sock" "$(state socket) $(readlink "$M/var/run/docker.sock")"
touch "$M/cancel"; do_ "click $(switch_of 'Domains for containers')" 'wait "was cancelled" 20'; shot 07-general-error
eq "and stays on when the Mac says no" "true" "$(state domains)"
rm "$M/cancel"; DOCKER_CONFIG="$H/.docker" docker context use orbstack >/dev/null 2>&1

DOCKER_HOST="unix://$FIRDOCK_HOME/run/docker.sock" docker run -d --name web nginx:alpine >/dev/null 2>"$T/run" || cat "$T/run"
do_ 'click Resources' 'wait "used now" 20' 'sleep 4'; shot 08-resources
set -- $(place "8 GB"); x=$((${1%.*} - 12)) y=$((${2%.*} + 11))
do_ "drag $((x - 95)) $y $((x - 130)) $y" 'wait "from the next restart" 20'; shot 09-resources-restart
NEW="$(c get memory_gib)"; eq "the slider sets the limit" "yes" "$([ "$NEW" -lt 8 ] && echo yes)"
do_ 'click "15 min"' 'sleep 1'; eq "one click sets when it sleeps" "900" "$(c get idle_secs)"
do_ 'click Restart now' 'wait "Restart Firdock Dev?"'; shot 10-restart-question
do_ 'click "Restart"' 'sleep 1' 'wait "used now" 60'
for _ in $(seq 60); do [ "$(c --json | jq -r .vm.memory_gib)" = "$NEW" ] && break; sleep 0.5; done
eq "the VM has the new limit" "$NEW" "$(c --json | jq -r .vm.memory_gib)"

# With a container running, the app asks first.
apply() { do_ 'key cmd-a' "type $1" 'click Apply' 'sleep 0.5'; if do_ text | grep -q "Restart Docker with these settings?"; then do_ 'click "Restart Docker"'; fi; }
do_ 'click "Docker engine"' 'wait log-level'; shot 11-docker
do_ 'key cmd-a' 'type {' 'key enter' 'type "debug": true' 'key enter' 'type "ip": "127.0.0.1"' 'wait "probably a comma"'; shot 12-docker-mistake
eq "broken settings can't be applied" "Firdock's own" "$(do_ 'click Apply' 'sleep 0.5'; [ -e "$FIRDOCK_HOME/config/daemon.json" ] && echo changed || echo "Firdock's own")"
apply '{"colour": "red"}'; do_ 'wait "Docker has no setting named colour" 30'; shot 13-docker-refused
apply '{"debug": true}'; do_ 'wait "Docker runs with these settings" 60'; shot 14-docker-applied
eq "Docker has them" "true" "$(DOCKER_HOST="unix://$FIRDOCK_HOME/run/docker.sock" docker info --format '{{.Debug}}' 2>/dev/null)"
do_ 'click Updates'; shot 15-updates
do_ 'click Reset'; shot 16-reset
do_ 'click Undo setup…' 'wait "Undo the setup?"'; shot 17-undo-question
do_ 'click "Undo setup"' 'sleep 1'; for _ in $(seq 40); do [ "$(state)" = "false false false false false false false false" ] && break; sleep 0.5; done
eq "everything is undone" "false false false false false false false false" "$(state)"
do_ 'click Delete everything…' 'wait "Type delete"' 'type delete'; shot 18-delete-question
do_ 'click "Delete everything"' 'sleep 2'; for _ in $(seq 60); do [ -z "$(DOCKER_HOST="unix://$FIRDOCK_HOME/run/docker.sock" docker images -q 2>&1)" ] && break; sleep 0.5; done
eq "and deleted" "" "$(DOCKER_HOST="unix://$FIRDOCK_HOME/run/docker.sock" docker images -q 2>&1)"
for size in "760 460" "1600 1000"; do
    do_ "size $size" 'sleep 0.5'
    for p in General Resources "Docker engine" Updates Reset; do do_ "click \"$p\""; shot "size-${size% *}-$(echo "$p" | tr 'A-Z ' 'a-z-')"; done
done
echo; echo "$pass passed, $fail failed"
[ "$fail" = 0 ]
