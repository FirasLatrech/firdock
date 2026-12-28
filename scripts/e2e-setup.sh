#!/bin/bash
# `firdock setup`, `config` and `reset` on a throwaway Mac in a folder (scripts/fake-mac.py), with the real docker
# command and a VM of its own. Nothing on this Mac changes, and the script checks that as well.
#
#   ./scripts/e2e-setup.sh          everything, in about a minute
#   NO_VM=1 ./scripts/e2e-setup.sh  only what needs no VM
cd "$(dirname "$0")/.."
D="$PWD/target/release/firdock"
export BUILDX_BUILDER=default; unset DOCKER_CONTEXT DOCKER_HOST DOCKER_CONFIG
pass=0; fail=0
ok() { pass=$((pass+1)); echo "ok   $1"; }
bad() { fail=$((fail+1)); echo "FAIL $1: ${2:0:600}"; }
eq() { if [ "$2" == "$3" ]; then ok "$1"; else bad "$1" "wanted [$2], got [$3]"; fi; }
has() { if [[ "$3" == *"$2"* ]]; then ok "$1"; else bad "$1" "wanted '$2' in: $3"; fi; }
hasnt() { if [[ "$3" != *"$2"* ]]; then ok "$1"; else bad "$1" "did not want '$2' in: $3"; fi; }

# What this Mac has where the setup would change it. It must be the same at the end.
real() {
    for f in ~/.docker/config.json ~/.ssh/config ~/.zprofile ~/.zshrc ~/.zshenv ~/.profile ~/.bash_profile ~/.config/fish/conf.d/firdock.fish /etc/resolver/firdock.local; do [ -e "$f" ] && shasum "$f"; done
    find ~/.docker/contexts ~/.docker/cli-plugins /etc/resolver 2>/dev/null | sort
    security trust-settings-export "$T/real.plist" >/dev/null 2>&1; shasum "$T/real.plist" 2>/dev/null
}
# Paths of sockets can't be long, so this is as short as it gets.
T="$(cd "$(mktemp -d "${TMPDIR:-/tmp}/fds.XXXX")" && pwd -P)"
[ -n "$T" ] || exit 1
BEFORE="$(real)"
M="$T/m"; H="$M/home"
export FIRDOCK_ROOT="$M" FIRDOCK_HOME="$T/f" SHELL=/bin/zsh
export FIRDOCK_IMAGE_DIR="${FIRDOCK_IMAGE_DIR:-$PWD/image/out}" FIRDOCK_MEMORY_GIB=2
unset FIRDOCK_IDLE_SECS FIRDOCK_CPUS FIRDOCK_DISK_SYNC FIRDOCK_DISK_GIB
cleanup() { "$D" stop </dev/null >/dev/null 2>&1; [ -n "$STUB" ] && kill "$STUB" 2>/dev/null; rm -rf "$T"; }
trap cleanup EXIT

NAME="$("$D" version </dev/null | head -1 | sed 's/ [0-9.]*$//')"
CTX=firdock-dev; PORT=15354
[ "$NAME" = Firdock ] && { CTX=firdock; PORT=15353; }
new_mac() { rm -rf "$M" "$FIRDOCK_HOME/bin" "$FIRDOCK_HOME/setup.json"; python3 scripts/fake-mac.py "$M"; }
f() { "$D" "$@" </dev/null 2>&1; }
s() { f setup "$@"; }
state() { s --status --json "$1" | jq -r "$2"; }
D_() { DOCKER_CONFIG="$H/.docker" docker "$@" 2>&1; }
# Every file with its mode and content, every link with where it leads.
usual() { readlink "$M/var/run/docker.sock"; }
tree() { (cd "$H" && find . | sort | while IFS= read -r x; do if [ -L "$x" ]; then echo "$x -> $(readlink "$x")"; else echo "$x $(stat -f %Lp "$x") $([ -f "$x" ] && shasum < "$x")"; fi; done); find "$M/etc" "$M/keychain" "$M/trust.plist" 2>/dev/null | sort; cat "$M/login"; }
calls() { jq -c '.' "$M/calls" 2>/dev/null; }

echo "== a Mac that has never seen docker"
new_mac
CLEAN="$(tree)"
eq "nothing is on" "false false false false false false false false" "$(s --status --json | jq -r .on | xargs)"
eq "looking changes nothing" "$CLEAN" "$(tree)"
has "nobody to ask: only a context is added" "docker --context $CTX goes to $NAME." "$(s)"
has "docker knows it" "$CTX" "$(D_ context ls --format '{{.Name}} {{.DockerEndpoint}}')"
has "it leads to our socket" "unix://$FIRDOCK_HOME/run/docker.sock" "$(D_ context inspect $CTX --format '{{.Endpoints.docker.Host}}')"
eq "the current one stays" "default" "$(D_ context show)"
hasnt "and no password was asked for" "administrator" "$(calls)"
has "it becomes the current one when told to" "docker goes to $NAME." "$(s current)"
eq "docker agrees" "$CTX" "$(D_ context show)"
s --undo >/dev/null
eq "undone, nothing is left" "$CLEAN" "$(tree)"

echo "== a Mac with another engine"
other_engine() {
    mkdir -p "$H/.docker/cli-plugins" "$M/Applications/OrbStack.app"
    D_ context create orbstack --description OrbStack --docker host=unix:///nowhere/orb.sock >/dev/null
    printf '{\n\t"auths": {\n\t\t"ghcr.io": {}\n\t},\n\t"credsStore": "osxkeychain",\n\t"currentContext": "orbstack",\n\t"unknown to docker": [1, {"currentContext": "x"}]\n}' > "$H/.docker/config.json"
    chmod 640 "$H/.docker/config.json"
    ln -s /Applications/Gone.app/docker-compose "$H/.docker/cli-plugins/docker-compose"
    printf 'export EDITOR=vi' > "$H/dotfiles.zprofile"; ln -s dotfiles.zprofile "$H/.zprofile"
}
new_mac; other_engine
CLEAN="$(tree)"
eq "it says who docker goes to" "OrbStack" "$(state current .other)"
mv "$M/Applications/OrbStack.app" "$M/gone"
has "an app that's gone isn't asked for its place" "docker finds no engine." "$(state current .says)"
mv "$M/gone" "$M/Applications/OrbStack.app"
s >/dev/null
eq "a context doesn't change that" "OrbStack" "$(state current .other)"
s current >/dev/null; s current >/dev/null
eq "docker goes to us now" "$CTX" "$(D_ context show)"
eq "only that line is different" "1" "$(diff <(printf '{\n\t"auths": {\n\t\t"ghcr.io": {}\n\t},\n\t"credsStore": "osxkeychain",\n\t"currentContext": "orbstack",\n\t"unknown to docker": [1, {"currentContext": "x"}]\n}') "$H/.docker/config.json" | grep -c '^>')"
s --undo current context >/dev/null
eq "undone to the last byte" "$CLEAN" "$(tree)"
s current >/dev/null; D_ context use orbstack >/dev/null; s --undo current >/dev/null
eq "whoever has moved on stays there" "orbstack" "$(D_ context show)"
new_mac; other_engine; echo '{ "currentContext": ' > "$H/.docker/config.json"
has "a broken file of docker's is left alone" "isn't valid JSON" "$(s current)"
eq "and not written to" '{ "currentContext": ' "$(cat "$H/.docker/config.json")"
new_mac; echo 'export DOCKER_HOST=tcp://1.2.3.4:2375' > "$H/.zshrc"; s current >/dev/null
has "a variable that wins is mentioned" "DOCKER_HOST is set" "$(state current .problem)"

echo "== commands in the terminal"
fresh() { env -i HOME="$H" USER="$USER" LOGNAME="$USER" SHELL="$SHELL" PATH=/usr/bin:/bin:/usr/sbin:/sbin TERM=dumb "$SHELL" -ilc "$1" 2>/dev/null; }
new_mac; other_engine; CLEAN="$(tree)"
s path >/dev/null
eq "a new window finds the command" "$FIRDOCK_HOME/bin/$CTX" "$(fresh "command -v $CTX")"
has "and it works" "$NAME" "$(fresh "$CTX version")"
eq "the link to the dotfiles is still one" "dotfiles.zprofile" "$(readlink "$H/.zprofile")"
s path >/dev/null
eq "twice is once" "1" "$(grep -c 'command line tools' "$H/.zprofile")"
eq "someone else's dead link stays" "/Applications/Gone.app/docker-compose" "$(readlink "$H/.docker/cli-plugins/docker-compose")"
s --undo path >/dev/null
eq "undone to the last byte" "$CLEAN" "$(tree)"
eq "with nothing left of the commands" "no" "$([ -e "$FIRDOCK_HOME/bin" ] && echo yes || echo no)"
mkdir -p "$T/mine"; printf '#!/bin/sh\necho mine\n' > "$T/mine/docker"; chmod +x "$T/mine/docker"
echo "export PATH=$T/mine:\$PATH" > "$H/.zshrc"; s path >/dev/null
eq "a docker of one's own comes first" "mine" "$(fresh docker)"
has "and it says so" "docker is the one in $T/mine" "$(state path .says)"
has "so is a helper for passwords that went with another app" "docker-credential-osxkeychain is gone" "$(state path .problem)"
cp "$T/mine/docker" "$T/mine/docker-credential-osxkeychain"
has "and a dead link where Compose belongs" "leads to an app that's gone" "$(state path .problem)"
eq "someone who changes shells" "2" "$(SHELL=/bin/bash "$D" setup path </dev/null >/dev/null 2>&1; grep -l 'command line tools' "$H/.zprofile" "$H/.bash_profile" | wc -l | xargs)"
s --undo path >/dev/null; rm "$H/.zshrc"
eq "gets all of it undone" "$CLEAN" "$(tree)"
new_mac; echo 'export PATH=/usr/bin:/bin' > "$H/.zshrc"
has "a PATH that's set anew afterwards is noticed" "sets the PATH anew" "$(s path)"
new_mac; printf 'x' > "$H/.zprofile"; chmod 444 "$H/.zprofile"
has "a file that can't be written is left to the user" "Add this line yourself: export PATH=" "$(s path)"
new_mac; export SHELL=/bin/bash; echo 'export FROM_PROFILE=1' > "$H/.profile"; CLEAN="$(tree)"; s path >/dev/null
eq "bash keeps reading .profile" "1 $FIRDOCK_HOME/bin/$CTX" "$(fresh "echo \$FROM_PROFILE \$(command -v $CTX)")"
s --undo >/dev/null; eq "undone in bash too" "$CLEAN" "$(tree)"
export SHELL=/bin/tcsh; has "an unknown shell gets an explanation" "doesn't know your shell" "$(s path)"; export SHELL=/bin/zsh

echo "== ssh"
new_mac; CLEAN="$(tree)"
has "a line leads ssh to the machines" "ssh ubuntu@$CTX" "$(s ssh)"
eq "in a folder that's the user's alone" "700 600" "$(stat -f %Lp "$H/.ssh" "$H/.ssh/config" | xargs)"
has "ssh goes through firdock then" "ssh-proxy" "$(ssh -F "$H/.ssh/config" -G "ubuntu@$CTX" | grep -i ^proxycommand)"
has "without a name it's the default user" "user default" "$(ssh -F "$H/.ssh/config" -G "$CTX" | grep '^user ')"
s --undo ssh >/dev/null; eq "undone, with its folder" "$CLEAN" "$(tree)"
mkdir -m 700 "$H/.ssh"; printf '# mine\nHost *\n  Compression yes' > "$H/.ssh/config"; chmod 644 "$H/.ssh/config"; CLEAN="$(tree)"; s ssh >/dev/null; s ssh >/dev/null
eq "once is enough, and it comes before any Host" "1 2:" "$(grep -c '^Include ' "$H/.ssh/config") $(grep -n '^Include ' "$H/.ssh/config" | grep -o '^[0-9]*:')"
eq "other hosts stay as they were" "compression yes" "$(ssh -F "$H/.ssh/config" -G example.com | grep -iE '^(compression|proxycommand) ')"
s --undo >/dev/null; eq "undone to the letter" "$CLEAN" "$(tree)"

echo "== domains and login"
new_mac; CLEAN="$(tree)"; touch "$M/cancel"
has "a cancelled password changes nothing" "was cancelled" "$(s domains)"
rm "$M/cancel"; eq "really nothing" "$CLEAN" "$(tree)"
s domains >/dev/null
eq "the file for the names" "nameserver 127.0.0.1 port $PORT" "$(grep -v '^#' "$M/etc/resolver/firdock.local" | xargs)"
has "the dialog says what for" "adds the file" "$(calls | grep osascript | tail -1)"
n="$(calls | grep -c osascript)"; s domains >/dev/null
eq "once is enough, so nobody is asked again" "$n" "$(calls | grep -c osascript)"
s --undo >/dev/null; eq "undone, with its folder" "$CLEAN" "$(tree)"
n="$(calls | grep -c osascript)"; s --undo >/dev/null
eq "nothing to undo, nothing asked" "$n" "$(calls | grep -c osascript)"
mkdir "$M/etc/resolver"; printf 'nameserver 10.0.0.1\nport 53\n' > "$M/etc/resolver/firdock.local"; CLEAN="$(cat "$M/etc/resolver/firdock.local")"
s domains >/dev/null; s --undo domains >/dev/null
eq "someone else's file comes back" "$CLEAN" "$(cat "$M/etc/resolver/firdock.local")"
s login >/dev/null; eq "starts on login" "on" "$(cat "$M/login")"
echo blocked > "$M/login"; has "macOS has the last word" "turned off in System Settings" "$(state login .problem)"
s --undo login >/dev/null; eq "and no longer" "off" "$(cat "$M/login")"

echo "== certificate"
# A stand-in for the daemon that hands out certificates like the VM's, so a reset can be played in a moment.
certificate() { # file, allowed name
    printf '[req]\ndistinguished_name=d\nx509_extensions=v\nprompt=no\n[d]\nCN=Firdock Local CA\n[v]\nbasicConstraints=critical,CA:TRUE\nnameConstraints=critical,permitted;DNS:%s\n' "$2" > "$T/ca.cnf"
    /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -keyout /dev/null -out "$1" -days 30 -config "$T/ca.cnf" 2>/dev/null
}
new_mac; CLEAN="$(tree)"; mkdir -p "$FIRDOCK_HOME/run"
certificate "$T/one.pem" firdock.local; certificate "$T/two.pem" firdock.local; certificate "$T/any.pem" com
has "without a VM there's no certificate" "Start $NAME first" "$(s https)"
cat > "$T/stub.py" <<'PY'
import os, socket, sys
s = socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.listen(8)
while True:
    c, _ = s.accept(); q = c.recv(99).strip()
    c.sendall({b"status": b"running 192.168.64.9\n", b"ca": open(sys.argv[2], "rb").read()}.get(q, b"{}\n")); c.close()
PY
cp "$T/one.pem" "$T/now.pem"; echo 192.168.64.9 > "$M/address"
python3 "$T/stub.py" "$FIRDOCK_HOME/run/control.sock" "$T/now.pem" & STUB=$!
for _ in $(seq 50); do [ -S "$FIRDOCK_HOME/run/control.sock" ] && break; sleep 0.1; done
touch "$M/cancel"; has "cancelled: not trusted" "didn't take the certificate" "$(s https)"; rm "$M/cancel"
eq "and not left in the keychain" "$CLEAN" "$(tree)"
has "trusted" "Your Mac trusts" "$(s https)"
eq "for browsers, and in one's own keychain" "sslServer basicX509 1" "$(plutil -convert json -o - "$M/trust.plist" | jq -r '.trustList[].trustSettings[].kSecTrustSettingsPolicyName' | xargs) $(ls "$M/keychain" | wc -l | xargs)"
cp "$T/two.pem" "$T/now.pem"
has "another one after a reset isn't mistaken for it" "an older certificate" "$(state https .says)"
s https >/dev/null; eq "but can be trusted too" "true" "$(state https .on)"
cp "$T/any.pem" "$T/now.pem"
has "one that's good for other names is refused" "isn't limited to firdock.local" "$(s https)"
cp "$T/two.pem" "$T/now.pem"; s domains >/dev/null
eq "names lead to this VM" "null" "$(state domains .problem)"
echo 192.168.64.77 > "$M/address"; has "another Firdock that answers is noticed" "Another Firdock answers" "$(state domains .problem)"
: > "$M/address"; has "so is nobody at all" "doesn't find these names" "$(state domains .problem)"; rm "$M/address"
s --undo >/dev/null; rm -f "$M/trust.plist"; eq "undone, both of them" "$(rm -f "$M/address"; echo "$CLEAN")" "$(tree)"
kill "$STUB"; wait "$STUB" 2>/dev/null; STUB=""; rm -f "$FIRDOCK_HOME/run/control.sock"

echo "== everything at once"
new_mac; other_engine; CLEAN="$(tree)"
s --yes >/dev/null; s --yes >/dev/null
(s --yes >/dev/null & s --yes >/dev/null & s --yes current path >/dev/null & wait)
eq "all but the certificate, which needs a VM" "true true true true true true false true" "$(s --status --json | jq -r .on | xargs)"
has "undoing all of it says so" "as it was before the setup" "$(s --undo)"
eq "and it's true" "$CLEAN" "$(tree)"
eq "Firdock's own folder keeps no trace either" "" "$(ls "$FIRDOCK_HOME" | grep -E 'bin|setup|ssh')"
has "a step that doesn't exist" "unknown step" "$(s nonsense)"
# Someone at a terminal.
cat > "$T/talk.py" <<'PY'
import os, pty, select, sys, time
answers = sys.argv[1].split(",")
pid, fd = pty.fork()
if pid == 0: os.execv(sys.argv[2], sys.argv[2:])
out, end = b"", time.time() + 30
while time.time() < end:
    if select.select([fd], [], [], 0.2)[0]:
        try: got = os.read(fd, 4096)
        except OSError: break
        if not got: break
        out += got
        if out.rstrip().endswith((b"[Y/n]", b"[y/N]", b"go on:")) and answers: os.write(fd, answers.pop(0).encode() + b"\n")
print(out.decode(errors="replace").replace("\r", ""))
PY
talk() { python3 "$T/talk.py" "$1" "$D" "${@:2}"; }
TALK="$(talk n,y,maybe,n,y,y,y,y,n,y setup)"
has "it asks, and explains itself again" "Please answer y or n." "$TALK"
has "says how it went" "Done. New terminal windows know $CTX." "$TALK"
eq "and does what was answered" "true false true true true true false true" "$(s --status --json | jq -r .on | xargs)"
has "in a terminal the password is asked for there" '"sudo"' "$(calls)"
s --undo >/dev/null; eq "undone" "$CLEAN" "$(tree)"

echo "== settings"
c() { f config "$@"; }
rm -rf "$FIRDOCK_HOME"
eq "a default" "90" "$(c get idle_secs)"
c set idle_secs 600 >/dev/null; eq "is changed" "600" "$(c get idle_secs)"
eq "in a file" '{"idle_secs":600}' "$(jq -c . "$FIRDOCK_HOME/config.json")"
has "a value that can't be is refused" "takes a whole number from 1 to" "$(c set cpus 999)"
has "so is a setting that doesn't exist" "there's no setting ram" "$(c set ram 4)"
eq "and changes nothing" '{"idle_secs":600}' "$(jq -c . "$FIRDOCK_HOME/config.json")"
eq "a variable wins" "7" "$(FIRDOCK_IDLE_SECS=7 "$D" config get idle_secs </dev/null)"
c reset idle_secs >/dev/null; eq "back to the default, and no file" "90 no" "$(c get idle_secs) $([ -e "$FIRDOCK_HOME/config.json" ] && echo yes || echo no)"
has "broken JSON for Docker is refused, with the place" "Line 2: There's a comma after the last entry" "$(printf '{"debug": true,\n "ip": "127.0.0.1",\n}' | "$D" config docker set - 2>&1)"
eq "and not kept" "no" "$([ -e "$FIRDOCK_HOME/config/daemon.json" ] && echo yes || echo no)"

if [ -z "$NO_VM" ]; then
echo "== a VM with bad settings"
export DOCKER_HOST="unix://$FIRDOCK_HOME/run/docker.sock"
mkdir -p "$FIRDOCK_HOME/config"
printf '{"cpus": 0, "disk_sync": "never", "memory": 3, "disk_gib": 16, "idle_secs": 0}' > "$FIRDOCK_HOME/config.json"
echo '{ "debug": tru' > "$FIRDOCK_HOME/config/daemon.json"
OUT="$(f start)"
has "it starts" "Started in" "$OUT"
has "and says what it ignored" "cpus is 0 in config.json" "$OUT"
has "all of it" "a setting memory, which Firdock doesn't know" "$OUT"
eq "Docker runs without its broken settings" "linux" "$(docker version --format '{{.Server.Os}}' 2>&1)"
has "and that's said too" "doesn't start with your daemon.json" "$(f status)"
eq "the disk is as big as it was told" "16" "$(($(stat -f %z "$FIRDOCK_HOME/data.img") >> 30))"
printf '{ half' > "$FIRDOCK_HOME/config.json"
has "a file that isn't JSON doesn't matter either" "goes by its defaults" "$(f restart)"
rm "$FIRDOCK_HOME/config.json"

echo "== Docker's settings"
c docker reset >/dev/null
docker pull -q alpine:3.23 >/dev/null 2>&1
docker run -d --name keeps --init alpine:3.23 sleep 3600 >/dev/null; docker run -d --name policy --restart always --init alpine:3.23 sleep 3600 >/dev/null
vm() { docker run --rm --privileged --pid=host --network none alpine:3.23 nsenter -t 1 -m sh -c "$1" 2>&1; }
BOOT="$(vm 'cat /proc/sys/kernel/random/boot_id')"
new() { jq "$1" image/daemon.json | "$D" config docker set - 2>&1; }
has "a setting Docker doesn't know" "Docker has no setting named colour" "$(new '.colour = "red"')"
has "a value of the wrong kind" "has to be true or false" "$(new '.debug = "yes"')"
eq "neither is kept" "no" "$([ -e "$FIRDOCK_HOME/config/daemon.json" ] && echo yes || echo no)"
has "good ones are applied" "Docker has restarted with them." "$(new '.debug = true | .labels = ["from=e2e"]')"
eq "Docker has them" "true [from=e2e]" "$(docker info --format '{{.Debug}} {{.Labels}}' 2>/dev/null)"
eq "what ran before runs again" "keeps policy" "$(docker ps --format '{{.Names}}' | sort | xargs)"
eq "in the same VM" "$BOOT" "$(vm 'cat /proc/sys/kernel/random/boot_id')"
has "ones that Docker doesn't start with" "the old ones are back" "$(new '."data-root" = "/proc/nowhere"')"
eq "leave everything as it was" "true [from=e2e] keeps policy" "$(docker info --format '{{.Debug}} {{.Labels}}' 2>/dev/null) $(docker ps --format '{{.Names}}' | sort | xargs)"
has "and back to the built-in ones" "Docker has restarted" "$(c docker reset)"
eq "with nothing left behind" "" "$(ls "$FIRDOCK_HOME/config")"

echo "== limits, and a real certificate"
has "a new limit waits for a restart" "counts when the VM next starts" "$(c set cpus 2)"
f restart >/dev/null; eq "and is there after it" "2" "$(docker info --format '{{.NCPU}}' 2>/dev/null)"
new_mac; f status | awk '{print $2; exit}' > "$M/address"
s domains https >/dev/null; eq "both on" "true true" "$(s --status --json domains https | jq -r .on | xargs)"
docker run -d --name web nginx:alpine >/dev/null 2>&1
page() { curl -s -m 5 --cacert "$1" --resolve "web.firdock.local:443:$(cat "$M/address")" https://web.firdock.local/ 2>&1 | grep -q 'Welcome to nginx' && echo 1; }
for _ in $(seq 40); do [ "$(page "$M"/keychain/*)" = 1 ] && break; sleep 0.25; done
eq "what the Mac trusts is what a browser gets" "1" "$(page "$M"/keychain/*)"

echo "== reset"
has "not by accident" "Say so with: --yes" "$(f reset)"
has "nor by a slip of the finger" "nothing was deleted" "$(talk no reset)"
has "it says what would go" "for good: 3 containers and 2 images." "$(talk no reset)"
SPARE="$(ls -i "$FIRDOCK_HOME/data.img" | awk '{print $1}')"
has "it empties Firdock" "is empty." "$(f reset --yes)"
eq "nothing is left" "" "$(docker ps -aq)$(docker images -q)$(docker volume ls -q)"
eq "on a new disk" "yes" "$([ "$SPARE" != "$(ls -i "$FIRDOCK_HOME/data.img" | awk '{print $1}')" ] && echo yes)"
eq "the settings stay" "2" "$(c get cpus)"
has "and the old certificate no longer counts" "an older certificate" "$(state https .says)"
f stop >/dev/null
fi

echo "== the usual socket"
new_mac; CLEAN="$(tree)"; JOB="$M/Library/LaunchDaemons/dev.firdock.dev.socket.plist"; [ "$CTX" = firdock ] && JOB="$M/Library/LaunchDaemons/dev.firdock.socket.plist"
has "programs find nothing there" "find nothing." "$(state socket .says)"
has "it leads them here" "/var/run/docker.sock find $NAME." "$(s socket)"
eq "with a link" "$FIRDOCK_HOME/run/docker.sock" "$(usual)"
has "that's made again when the Mac starts" "$FIRDOCK_HOME/run/docker.sock $M/var/run/docker.sock" "$(plutil -extract ProgramArguments json -o - "$JOB" | jq -r '.[2:] | join(" ")')"
has "the password dialog says why" "where many programs look for Docker" "$(calls | tail -1)"
rm "$M/var/run/docker.sock"; eq "without the link it isn't on" "false" "$(state socket .on)"
s socket >/dev/null; s --undo socket >/dev/null
eq "undone, nothing is left" "$CLEAN gone" "$(tree) $([ -e "$JOB" ] || [ -L "$M/var/run/docker.sock" ] || echo gone)"
mkdir -p "$H/.orbstack/run"; touch "$H/.orbstack/run/docker.sock"; ln -s "$H/.orbstack/run/docker.sock" "$M/var/run/docker.sock"
eq "whoever has it is named" "OrbStack" "$(state socket .other)"
s socket >/dev/null; s socket >/dev/null; eq "it changes hands" "$FIRDOCK_HOME/run/docker.sock" "$(usual)"
s --undo socket >/dev/null; eq "and back" "$H/.orbstack/run/docker.sock" "$(usual)"
s socket >/dev/null; ln -sfn /elsewhere "$M/var/run/docker.sock"; s --undo socket >/dev/null
eq "someone else's stays" "/elsewhere gone" "$(usual) $([ -e "$JOB" ] || echo gone)"
rm "$M/var/run/docker.sock"; echo theirs > "$M/var/run/docker.sock"
has "another engine's own socket isn't replaced" "Stop that one first" "$(s socket)"
eq "it's still there" "theirs" "$(cat "$M/var/run/docker.sock")"
rm "$M/var/run/docker.sock"; touch "$M/cancel"
has "a cancelled dialog changes nothing" "Nothing was changed" "$(s socket)"
eq "really" "gone" "$([ -e "$JOB" ] || [ -L "$M/var/run/docker.sock" ] || echo gone)"

echo "== a report, and the way out"
new_mac; CLEAN="$(tree)"; export KUBECONFIG="$T/kube"
printf 'apiVersion: v1\nkind: Config\nclusters: []\ncontexts: []\nusers: []\n' > "$KUBECONFIG"
s context path ssh >/dev/null
has "it says where the report is" "$T/report.txt" "$(f report "$T/report.txt")"
has "how the setup is, is in it" "docker --context $CTX goes to $NAME." "$(cat "$T/report.txt")"
hasnt "the user's name isn't" "$(id -un)" "$(cat "$T/report.txt")"
eq "nobody else can read it" "600" "$(stat -f %Lp "$T/report.txt")"
has "it never replaces a file" "File exists" "$(f report "$T/report.txt")"
has "nothing goes without a yes" "Say so with: --yes" "$(f uninstall)"
has "it can leave the containers" "Done. Your containers are still in $FIRDOCK_HOME." "$(f uninstall --keep-data --yes)"
eq "the Mac is as it was before" "$CLEAN" "$(tree)"
s context path ssh >/dev/null; has "or take everything" "Done." "$(f uninstall --yes)"
eq "nothing is left" "$CLEAN no folder" "$(tree) $([ -e "$FIRDOCK_HOME" ] || echo no folder)"

echo "== this Mac"
eq "is as it was" "$BEFORE" "$(real)"
echo; echo "$pass passed, $fail failed"
[ "$fail" = 0 ]
