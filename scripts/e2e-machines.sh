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
done
check "ubuntu systemd healthy" "healthy" sh -c "sleep 5; [ \"\$($D run -m e2e-ubuntu systemctl is-system-running)\" = running ] && echo healthy || $D run -m e2e-ubuntu systemctl --failed --no-legend"
first="e2e-$(echo $DISTROS | cut -d' ' -f1)"

echo "== shell and exec"
check "exit code" "exit=9" sh -c "$D run -m $first sh -c 'exit 9'; echo exit=\$?"
check "stdin" "piped" sh -c "echo piped | $D run -m $first cat"
check "stderr separated" "out=only-out err=only-err" sh -c "o=\$($D run -m $first sh -c 'echo only-out; echo only-err >&2' 2>'$T/err'); echo out=\$o err=\$(cat '$T/err')"
check "-w sets directory" "/tmp" "$D" run -m "$first" -w /tmp pwd
check "-u selects user" "root" "$D" run -m "$first" -u root whoami
check "missing machine" "not running" "$D" run -m nope true
check "large output intact" "2000000" sh -c "$D run -m $first sh -c 'head -c 2000000 /dev/zero' | wc -c"
check "real terminal" "tty=/dev/pts" python3 - "$D" "$first" <<'PY'
import os, pty, select, sys, time, struct, fcntl, termios
d, m = sys.argv[1:3]
pid, fd = pty.fork()
if pid == 0:
    os.execv(d, [d, "shell", m])
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
def read_for(sec):
    out = b""
    end = time.time() + sec
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.1)
        if r:
            try: out += os.read(fd, 65536)
            except OSError: break
    return out
read_for(1.5)
os.write(fd, b"echo tty=$(tty) size=$(stty size)\n")
out = read_for(1.5)
os.write(fd, b"exit\n")
read_for(0.5)
print(out.decode(errors="replace"))
PY

echo "== ports and domains"
"$D" run -m "$first" sh -c 'mkdir -p /tmp/www; echo machine-page > /tmp/www/index.html; nohup python3 -m http.server 18100 --bind 127.0.0.1 -d /tmp/www >/dev/null 2>&1 &' 
sleep 4
check "loopback server reaches Mac localhost" "machine-page" curl -sS -m 5 http://127.0.0.1:18100/
# Both address families, repeatedly: a forward that comes and goes must fail this.
check "machine forward stays up on IPv4 and IPv6" "stable=16" sh -c 'n=0; for i in 1 2 3 4 5 6 7 8; do curl -s -m 2 -o /dev/null http://127.0.0.1:18100/ && n=$((n+1)); curl -s -g -m 2 -o /dev/null "http://[::1]:18100/" && n=$((n+1)); sleep 1; done; echo stable=$n'
"$D" run -m "$first" sh -c 'nohup python3 -m http.server 18101 -d /tmp/www >/dev/null 2>&1 &'
sleep 4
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
