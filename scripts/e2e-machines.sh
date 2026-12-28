#!/bin/bash
# Machine tests. Needs a running VM. Creates machines named e2e-* and deletes them afterwards.
cd "$(dirname "$0")/.."
D="$PWD/target/release/firdock"
pass=0; fail=0
check() { local name="$1" want="$2"; shift 2; local out; out="$("$@" 2>&1)"
    if [[ "$out" == *"$want"* ]]; then pass=$((pass+1)); echo "ok   $name"
    else fail=$((fail+1)); echo "FAIL $name: wanted '$want', got: ${out:0:500}"; fi; }
VM_IP="$($D status | awk '{print $2}')"
T="$PWD/target/e2e-m"; rm -rf "$T"; mkdir -p "$T"
ok() { "$@"; echo "exit=$?"; }
CA="$T/ca.pem"; $D ca > "$CA"
DISTROS="${DISTROS:-ubuntu debian alpine fedora arch}"
# ssh starts its ProxyCommand in the user's shell, and some people's startup files take seconds.
export SHELL=/bin/sh
# ssh is set up in a throwaway home (FIRDOCK_ROOT, see crates/firdock/src/setup/mac.rs), never in the real one.
R="$T/root"; mkdir -p "$R/home"; FIRDOCK_ROOT="$R" FIRDOCK_HOME="$($D version | awk '$1 == "data" {print $2}')" "$D" setup ssh > "$T/setup-ssh"
HOST="$(sed -n 's/.*ssh ubuntu@//p' "$T/setup-ssh")"; SSH="ssh -F $R/home/.ssh/config"; head -c 3000000 /dev/urandom > "$T/random"
cleanup() { for m in $($D machine list | awk 'NR>1 && $1 ~ /^e2e-/ {print $1}'); do $D machine delete "$m"; done; }
cleanup

echo "== distros"
for d in $DISTROS; do
    m="e2e-$d"
    check "$d create" "Created" "$D" machine create "$d" "$m"
    check "$d runs as my uid" "uid=$(id -u)" "$D" run -m "$m" id
    check "$d sudo" "root" "$D" run -m "$m" sudo -n whoami
    check "$d init is pid 1" "init-ok" "$D" run -m "$m" sh -c 'grep -qxE "systemd|init" /proc/1/comm && echo init-ok'
    check "$d internet" "ok" "$D" run -m "$m" sh -c 'getent hosts example.com >/dev/null || nslookup example.com >/dev/null && echo ok'
    check "$d sees Mac files" "$(id -un)" "$D" run -m "$m" ls /Users
    check "$d cwd follows Mac" "$PWD" "$D" run -m "$m" pwd
    check "$d ssh" "$(id -un) root exit=3" sh -c "echo \$($SSH $m@$HOST 'id -un') \$($SSH root@$m@$HOST whoami) \$($SSH $m.$HOST 'exit 3'; echo exit=\$?)"
    check "$d scp both ways" "same" sh -c "scp -q -F '$R/home/.ssh/config' '$T/random' '$m@$HOST:/tmp/a b' && scp -q -F '$R/home/.ssh/config' '$m@$HOST:/tmp/a b' '$T/back' && cmp '$T/random' '$T/back' && echo same"
    check "$d sftp" "/tmp/s2" sh -c "printf 'put \"$T/random\" /tmp/s\nrename /tmp/s /tmp/s2\nls /tmp/s2\n' | sftp -q -F '$R/home/.ssh/config' -b - $m@$HOST"
    "$D" run -m "$m" -u root sh -c 'command -v rsync || apt-get install -y -qq rsync || apk add -q rsync || dnf install -y -q rsync || pacman -S --noconfirm rsync' >/dev/null 2>&1
    check "$d rsync" "same" sh -c "rm -rf '$T/rs'; rsync -a -e '$SSH' scripts $m@$HOST:/tmp/rs/ && rsync -a -e '$SSH' $m@$HOST:/tmp/rs/scripts '$T/rs/' && diff -r scripts '$T/rs/scripts' && echo same"
done
check "ubuntu systemd healthy" "healthy" sh -c "sleep 5; [ \"\$($D run -m e2e-ubuntu systemctl is-system-running)\" = running ] && echo healthy || $D run -m e2e-ubuntu systemctl --failed --no-legend"
first="e2e-$(echo $DISTROS | cut -d' ' -f1)"

echo "== shell and exec"
check "exit code" "exit=9" sh -c "$D run -m $first sh -c 'exit 9'; echo exit=\$?"
check "stdin" "piped" sh -c "echo piped | $D run -m $first cat"
check "a command after the machine's name" "/etc -la" "$D" shell -w /etc "$first" sh -c 'echo $PWD $0' -la
check "stderr separated" "out=only-out err=only-err" sh -c "o=\$($D run -m $first sh -c 'echo only-out; echo only-err >&2' 2>'$T/err'); echo out=\$o err=\$(cat '$T/err')"
check "-w sets directory" "/tmp" "$D" run -m "$first" -w /tmp pwd
check "-u selects user" "root" "$D" run -m "$first" -u root whoami
check "missing machine" "not found" "$D" run -m nope true
check "large output intact" "2000000" sh -c "$D run -m $first sh -c 'head -c 2000000 /dev/zero' | wc -c"
check "real terminal" "tty=/dev/pts" python3 scripts/typed.py 40x120 1 'echo tty=$(tty) size=$(stty size)' 'exit' -- "$D" shell "$first"

echo "== ssh"
check "the line in ~/.ssh/config" "Include" sed -n 2p "$R/home/.ssh/config"
check "editors find each machine by name" "Host $first.$HOST" cat "$(sed -n 's/^Include "*\([^"]*\)"*/\1/p' "$R/home/.ssh/config")"
check "a missing machine is named" "no machine 'nope'" $SSH root@nope@$HOST true
check "a mistyped one too" "no machine 'nope'" $SSH nope@$HOST true
check "a missing user is named" "no user 'nope'" $SSH nope@$first@$HOST true
check "stdin, stdout and stderr" "out=in err=e" sh -c "o=\$(echo in | $SSH $first@$HOST 'cat; echo e >&2' 2>'$T/err'); echo out=\$o err=\$(cat '$T/err')"
check "30 at once" "30" sh -c "for i in \$(seq 30); do $SSH $first@$HOST echo here </dev/null & done | grep -c here"
check "terminal, resized, interrupted" "size=50 120 left=130 exit=4" python3 scripts/typed.py 31x97 0.8 'resize 50x120' 'printf "size=%s " "$(stty size)"; sleep 30' '^C' 'echo left=$?' 'exit 4' -- $SSH $first@$HOST
# The Mac's web server is brought into the machine, and from there back to another port of the Mac.
(cd "$T" && exec python3 -m http.server 18121 >/dev/null 2>&1) & web=$!
$SSH -N -R 18121:127.0.0.1:18121 -L 18122:127.0.0.1:18121 -D 18123 $first@$HOST & tunnel=$!
for i in $(seq 50); do curl -s -m 1 -o /dev/null http://127.0.0.1:18122/ && break; sleep 0.1; done
check "ports forwarded both ways" "BEGIN CERTIFICATE" curl -s -m 5 http://127.0.0.1:18122/ca.pem
check "and as a proxy" "BEGIN CERTIFICATE" curl -s -m 5 --socks5-hostname 127.0.0.1:18123 http://127.0.0.1:18121/ca.pem
sleep 3 # The VM looks for new ports every 2 seconds.
check "a port from ssh -R doesn't go back to the Mac" "0" sh -c "grep -c 'm.*tcp $first 18121' '$(dirname "$(dirname "$(sed -n 's/^Include "*\([^"]*\)"*/\1/p' "$R/home/.ssh/config")")")/log/daemon.log'"
kill $tunnel $web; wait $tunnel $web 2>/dev/null
ssh-keygen -q -t ed25519 -N '' -C e2e-forwarded -f "$T/key"; eval "$(ssh-agent -a "$T/agent")" >/dev/null; ssh-add -q "$T/key" 2>/dev/null
check "agent forwarding" "e2e-forwarded" $SSH -A $first@$HOST ssh-add -l
kill "$SSH_AGENT_PID"; unset SSH_AUTH_SOCK SSH_AGENT_PID
left() { echo "$("$D" run -m "$first" pgrep -c sshd) servers, $(pgrep -f "ssh-proxy $HOST" | wc -l | tr -d ' ') proxies"; }
gone() { for _ in $(seq 20); do [ "$(left)" = "0 servers, 0 proxies" ] && break; sleep 0.5; done; left; }
check "nothing stays once ssh is gone" "0 servers, 0 proxies" gone

echo "== ports and domains"
"$D" run -m "$first" sh -c 'mkdir -p /tmp/www; echo machine-page > /tmp/www/index.html; nohup python3 -m http.server 18100 --bind 127.0.0.1 -d /tmp/www >/dev/null 2>&1 &' 
for i in $(seq 100); do curl -s -m 1 -o /dev/null http://127.0.0.1:18100/ && break; sleep 0.1; done
check "loopback server reaches Mac localhost" "machine-page" curl -sS -m 5 http://127.0.0.1:18100/
# Both address families, repeatedly: a forward that comes and goes must fail this.
check "machine forward stays up on IPv4 and IPv6" "stable=16" sh -c 'n=0; for i in 1 2 3 4 5 6 7 8; do curl -s -m 2 -o /dev/null http://127.0.0.1:18100/ && n=$((n+1)); curl -s -g -m 2 -o /dev/null "http://[::1]:18100/" && n=$((n+1)); sleep 1; done; echo stable=$n'
"$D" run -m "$first" sh -c 'nohup python3 -m http.server 18101 -d /tmp/www >/dev/null 2>&1 &'
sleep 4
own() { python3 -c '
import json, socket, sys
s = socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.sendall(b"state\n")
print((json.loads(s.makefile().readline())["domains"] or {}).get(sys.argv[2], "none"))' "${FIRDOCK_HOME:-$HOME/.firdock-dev}/run/control.sock" "$1"; }
if [ "$(sw_vers -productVersion | cut -d. -f1)" -ge 26 ]; then
    "$D" run -m "$first" sh -c 'nohup python3 -m http.server 18101 -d /tmp/www >/dev/null 2>&1 &'; sleep 1
    check "it has an address of its own on the Mac" "machine-page" curl -sS -m 5 "http://$(own "$first.firdock.local"):18101/"
    check "names below its own lead there too" "$(own "$first.firdock.local")" own "*.$first.firdock.local"
fi
check "https domain for machine" "machine-page" curl -sS -m 5 --cacert "$CA" --resolve "$first.firdock.local:443:$VM_IP" "https://$first.firdock.local/"
check "docker reachable by machine's bridge" "198.19.250" "$D" run -m "$first" ip -4 route
# On the Mac, only on its localhost.
(cd "$T" && echo mac-page > index.html && exec python3 -m http.server 18102 --bind 127.0.0.1 >/dev/null 2>&1) & web=$!; sleep 1
check "machine reaches the Mac's localhost" "mac-page" "$D" run -m "$first" sh -c 'curl -sS -m 5 http://host.docker.internal:18102/ || wget -qO- -T 5 http://host.docker.internal:18102/'
kill $web
"$D" run -m "$first" sh -c 'pkill -f http.server'; sleep 4
check "forward closes when server stops" "refused" sh -c 'nc -z 127.0.0.1 18100 || echo refused'

echo "== files"
echo pushed > "$T/p.txt"
check "push" "exit=0" ok "$D" push -m "$first" "$T/p.txt" /tmp/p.txt
check "pushed content" "pushed" "$D" run -m "$first" cat /tmp/p.txt
check "pull" "exit=0" ok "$D" pull -m "$first" /tmp/p.txt "$T/q.txt"
check "pulled content" "pushed" cat "$T/q.txt"
"$D" run -m "$first" sh -c "echo from-machine > '$T/m.txt'"
check "write to Mac folder" "from-machine" cat "$T/m.txt"
check "Mac file owned by me" "owner=$(id -un)" stat -f owner=%Su "$T/m.txt"

echo "== x86"
check "x86 create" "Created" "$D" machine create --arch amd64 ubuntu e2e-x86
check "x86 uname" "x86_64" "$D" run -m e2e-x86 uname -m
check "x86 sudo" "root" "$D" run -m e2e-x86 sudo -n whoami
check "x86 apt works" "ok" "$D" run -m e2e-x86 sh -c 'sudo apt-get update -qq >/dev/null 2>&1 && echo ok'
"$D" machine delete e2e-x86

echo "== limits and cloud-init"
check "limits create" "Created" "$D" machine create --memory 1 --cpus 1 alpine e2e-limit
check "memory limit applied" "1073741824" "$D" run -m e2e-limit cat /sys/fs/cgroup/memory.max
check "cpu limit applied" "100000 100000" "$D" run -m e2e-limit cat /sys/fs/cgroup/cpu.max
check "commands run inside the machine's cgroup" "firdock-exec" "$D" run -m e2e-limit cat /proc/self/cgroup
check "300 short commands, 8 at a time, all with their output and status" "300 100000 100000 0" python3 -c '
import collections, concurrent.futures, subprocess, sys
one = lambda _: subprocess.run([sys.argv[1], "run", "-m", "e2e-limit", "cat", "/sys/fs/cgroup/cpu.max"], stdin=subprocess.DEVNULL, capture_output=True, text=True)
with concurrent.futures.ThreadPoolExecutor(8) as pool: seen = collections.Counter((r.stdout.strip(), r.returncode) for r in pool.map(one, range(300)))
for (out, code), n in seen.items(): print(n, out, code)' "$D"
# A tmpfs write is charged to the cgroup, so going past 1 GiB must fail.
check "commands obey machine memory limit" "over-limit" sh -c "$D run -m e2e-limit -u root sh -c 'dd if=/dev/zero of=/tmp/fill bs=1M count=2048 2>/dev/null' || echo over-limit"
"$D" machine delete e2e-limit
printf '#cloud-config\nruncmd:\n  - echo cloud-ok > /root/ci\n' > "$T/ud.yml"
check "cloud-init create" "Created" "$D" machine create --user-data "$T/ud.yml" ubuntu e2e-cloud
"$D" run -m e2e-cloud -u root cloud-init status --wait >/dev/null 2>&1
check "cloud-init ran" "cloud-ok" "$D" run -m e2e-cloud -u root cat /root/ci
"$D" machine delete e2e-cloud

echo "== lifecycle"
"$D" run -m "$first" sh -c 'echo kept-data > ~/keep'
check "stop" "stopped" sh -c "$D machine stop $first; $D machine list | grep '^$first '"
check "exec on stopped fails" "not running" "$D" run -m "$first" true
check "start" "running" sh -c "$D machine start $first; $D machine list | grep '^$first '"
check "file survives" "kept-data" "$D" run -m "$first" sh -c 'cat ~/keep'
"$D" machine stop "$first"
check "clone" "exit=0" ok "$D" machine clone "$first" e2e-clone
check "rename" "exit=0" ok "$D" machine rename e2e-clone e2e-renamed
check "export" "exit=0" ok "$D" machine export e2e-renamed "$T/m.tar.gz"
check "import" "exit=0" ok "$D" machine import "$T/m.tar.gz" e2e-imported
"$D" machine start e2e-imported
check "imported data" "kept-data" "$D" run -m e2e-imported sh -c 'cat ~/keep'
check "imported hostname" "host=e2e-imported" "$D" run -m e2e-imported sh -c 'echo host=$(hostname)'
check "duplicate name refused" "already exists" "$D" machine create alpine e2e-imported
check "bad name refused" "invalid" "$D" machine create alpine '../evil'
"$D" machine start "$first"
"$D" stop >/dev/null; "$D" start >/dev/null; sleep 3
check "running machine returns after VM restart" "running" sh -c "$D machine list | grep '^$first '"
check "stopped machine stays stopped" "stopped" sh -c "$D machine list | grep '^e2e-renamed '"

cleanup
check "all deleted" "1-0" sh -c "$D machine list | awk '/^NAME/{h=1} /^e2e-/{n++} END{print h \"-\" n+0}'"
echo; echo "passed $pass, failed $fail"
[ "$fail" = 0 ]
