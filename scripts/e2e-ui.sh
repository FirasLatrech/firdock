#!/bin/bash
# Uses the app the way a person would, without a window on the screen, and checks what it shows.
#
#   target/release/firdock start && ./scripts/e2e-ui.sh
#
# Needs a running VM (FIRDOCK_HOME, or Firdock Dev's) and the docker client. Builds the app with its test mode unless
# APP says where it is. Everything it makes is called e2e-ui-* and deleted afterwards. PICTURES=dir keeps a picture
# of each step. Nothing it does shows on the screen, opens a browser or changes the Mac's clipboard.
cd "$(dirname "$0")/.."
export FIRDOCK_HOME="${FIRDOCK_HOME:-$HOME/.firdock-dev}"
export DOCKER_HOST="unix://$FIRDOCK_HOME/run/docker.sock"
unset DOCKER_CONTEXT
APP="${APP:-ui/target/debug/Firdock}"
if [ "$APP" = ui/target/debug/Firdock ]; then cargo build --quiet --manifest-path ui/Cargo.toml --features drive || exit 1; fi
# The app's own copy of the command line tool lies beside it, as in the bundle.
CLI="$(cd "$(dirname "$APP")" && pwd)/firdock-cli"
[ -e "$CLI" ] || ln -s "$PWD/target/release/firdock" "$CLI"

T="$(mktemp -d /tmp/firdock-ui.XXXXXX)"
cleanup() {
    [ -f "$T/pid" ] && kill "$(cat "$T/pid")" 2>/dev/null
    docker ps -aq --filter name=e2e-ui- | xargs docker rm -f >/dev/null 2>&1
    docker volume rm e2e-ui-vol e2e-ui-new >/dev/null 2>&1
    rm -rf "$T"
}
trap cleanup EXIT
docker version --format '{{.Server.Version}}' >/dev/null || { echo "Docker isn't answering on $DOCKER_HOST"; exit 1; }
docker ps -aq --filter name=e2e-ui- | xargs docker rm -f >/dev/null 2>&1

run() { docker run -d --stop-signal KILL --name "e2e-ui-$1" "${@:2}" >/dev/null || exit 1; }
sh_in() { run "$1" "${@:3}" alpine:3.23 sh -c "$2"; }
docker volume create e2e-ui-vol >/dev/null
run web -p 127.0.0.1::80 -v e2e-ui-vol:/data nginx:alpine
docker exec e2e-ui-web sh -c 'mkdir -p /data/deep/er; seq 500 > /data/deep/er/numbers.txt; printf "a\0b" > /data/deep/er/binary; mkdir /data/empty'
# One of everything a log can hold: both outputs, colors, JSON, a progress bar, wide letters, a very long line, no newline at the end.
EVERYTHING='echo first; echo "to stderr" >&2; printf "\033[31mred\033[0m plain \033[1;32mbold\033[0m\n"; echo "{\"level\":\"error\",\"msg\":\"it broke\",\"n\":3}"
echo "ERROR no route"; printf "\tat somewhere\n"; printf "10%%\r50%%\r100%%\n"; echo "é → 日本語 👍🏽 end"; head -c 40000 /dev/zero | tr "\0" x; echo; printf "a\tb\n"; printf "the end, without a newline"'
sh_in log "$EVERYTHING"
sh_in tty "$EVERYTHING" -t
sh_in many 'seq 200000 | sed "s/.*/line & of many/"; sleep 600'
sh_in live 'i=0; while true; do i=$((i+1)); echo "tick $i"; sleep 0.2; done'
sh_in broken 'echo "cannot reach the database" >&2; exit 3'
sh_in noshell 'rm /bin/sh; exec sleep 600'
sh_in one 'echo "from one"; sleep 600' --label com.docker.compose.project=e2e-ui-shop --label com.docker.compose.service=one
sh_in two 'echo "from two"; sleep 600' --label com.docker.compose.project=e2e-ui-shop --label com.docker.compose.service=two

start() {
    FIRDOCK_UI_DRIVE="$T/ui.sock" "$APP" >"$T/log" 2>&1 </dev/null &
    echo $! >"$T/pid"
    disown
}
quit() { kill "$(cat "$T/pid")"; while kill -0 "$(cat "$T/pid")" 2>/dev/null; do sleep 0.1; done; }
export T
start
python3 scripts/e2e-ui.py "$T/ui.sock" first; first=$?
python3 scripts/e2e-ui-voice.py "$T/ui.sock"; voice=$?
# What was open comes back.
quit
export FIRDOCK_UI_REFRESH=1
start
python3 scripts/e2e-ui.py "$T/ui.sock" again; again=$?
grep -iE "panicked|error" "$T/log" && again=1
[ $first = 0 ] && [ $voice = 0 ] && [ $again = 0 ]
