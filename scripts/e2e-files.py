#!/usr/bin/env python3
"""File browser API tests. Needs a running VM. Set FIRDOCK_HOME to test a private one."""
import json, os, socket, subprocess, sys, tempfile

home = os.environ.get("FIRDOCK_HOME", os.path.expanduser("~/.firdock"))
env = dict(os.environ, DOCKER_HOST=f"unix://{home}/run/docker.sock")
failed = 0

def docker(*args):
    return subprocess.run(["docker", *args], env=env, capture_output=True, text=True).stdout.strip()

def call(req):
    s = socket.socket(socket.AF_UNIX)
    s.connect(home + "/run/control.sock")
    f = s.makefile("rwb")
    f.write(b"agent\n"); f.flush()
    assert f.readline().strip() == b"ok"
    f.write(json.dumps(req).encode() + b"\n"); f.flush()
    return json.loads(f.readline())

def check(name, ok, got=""):
    global failed
    print(("ok   " if ok else "FAIL ") + name + ("" if ok else f": {got}"))
    failed += not ok

docker("rm", "-f", "e2e-files")
docker("volume", "rm", "e2e-files-vol")
docker("run", "-d", "--name", "e2e-files", "-v", "e2e-files-vol:/data", "alpine:3.23", "sleep", "300")
docker("exec", "e2e-files", "sh", "-c",
       "echo hello-file > /data/a.txt; ln -s /etc/alpine-release /data/inside; ln -s ../../../../proc/1/comm /data/up; "
       "head -c 3000 /dev/urandom > /data/bin; head -c 300000 /dev/zero | tr '\\0' x > /data/big; mkfifo /data/pipe; mkdir /data/sub")
cid = docker("inspect", "-f", "{{.Id}}", "e2e-files")
c = {"kind": "container", "name": cid}
release = docker("exec", "e2e-files", "cat", "/etc/alpine-release")

r = call({"op": "files", **c, "path": "/data"})
names = [e["name"] for e in r["ok"]["entries"]]
check("lists a folder, folders first", names[0] == "sub" and "a.txt" in names, r)
r = call({"op": "read_file", **c, "path": "/data/a.txt"})
check("reads a text file", r.get("ok", {}).get("text") == "hello-file\n", r)
r = call({"op": "read_file", **c, "path": "/data/bin"})
check("marks binary files", r.get("ok", {}).get("binary") is True, str(r)[:200])
r = call({"op": "read_file", **c, "path": "/data/big"})
check("caps large previews", r.get("ok", {}).get("truncated") is True and len(r["ok"]["text"]) == 256 * 1024, str(r)[:100])
r = call({"op": "read_file", **c, "path": "/data/pipe"})
check("a FIFO can't hang it", "error" in r, r)
r = call({"op": "read_file", **c, "path": "/data/inside"})
check("symlink resolves in the container", r.get("ok", {}).get("text", "").strip() == release, r)
r = call({"op": "read_file", **c, "path": "/../../../../etc/alpine-release"})
check("dot-dot can't leave the container", r.get("ok", {}).get("text", "").strip() == release, r)
r = call({"op": "files", "kind": "volume", "name": "e2e-files-vol", "path": "/"})
check("lists a volume", "a.txt" in [e["name"] for e in r.get("ok", {}).get("entries", [])], r)
for kind, name in [("volume", "../../etc"), ("container", "x/../.."), ("machine", "../x"), ("nope", "x")]:
    r = call({"op": "files", "kind": kind, "name": name, "path": "/"})
    check(f"refuses {kind} {name!r}", r.get("error") == "invalid target", r)

with tempfile.TemporaryDirectory(dir=os.path.expanduser("~")) as d:
    r1 = call({"op": "save_file", **c, "path": "/data/a.txt", "dest": d})
    r2 = call({"op": "save_file", **c, "path": "/data/a.txt", "dest": d})
    p1, p2 = r1.get("ok", {}).get("path"), r2.get("ok", {}).get("path")
    check("saves to the Mac", p1 and open(p1).read() == "hello-file\n", r1)
    check("never overwrites", p2 and p2 != p1 and os.path.exists(p1), r2)
for dest in ["/etc", "/Users/../etc"]:
    r = call({"op": "save_file", **c, "path": "/data/a.txt", "dest": dest})
    check(f"refuses saving to {dest}", "error" in r, r)

docker("stop", "-t", "0", "e2e-files")
r = call({"op": "files", **c, "path": "/"})
check("stopped container gives a clear error", "isn't running" in r.get("error", ""), r)
docker("rm", "-f", "e2e-files")
docker("volume", "rm", "e2e-files-vol")
print(f"\npassed {'all' if not failed else 'some'}, failed {failed}")
sys.exit(1 if failed else 0)
