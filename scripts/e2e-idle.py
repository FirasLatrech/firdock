#!/usr/bin/env python3
"""Test idle memory and wake-ups in a private VM.

Pass the signed Dev CLI and optionally a UI built with --features drive.
The test uses a separate Docker socket, client settings and disk, and pulls Alpine.
"""
from http.client import HTTPResponse
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


def state(home, question="state"):
    # The same read-only query as Activity. Polling Docker itself would delay sleep.
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(3)
        sock.connect(str(home / "run/control.sock"))
        sock.sendall((question + "\n").encode())
        return json.loads(sock.makefile("rb").readline())


def wait_for_sleep(home, seconds):
    stopped = time.monotonic()
    while not state(home)["asleep"]:
        if time.monotonic() - stopped > seconds:
            raise AssertionError(f"the empty VM still holds its memory after {seconds} seconds")
        time.sleep(0.25)
    assert state(home)["vm_pid"] is None
    return time.monotonic() - stopped


def keep_connected(home, pid):
    # A client reading Docker data must keep the ordinary grace period after a memory spike.
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(5)
        client.connect(str(home / "run/docker.sock"))
        for delay in (0, 13):
            time.sleep(delay)
            assert state(home)["vm_pid"] == pid, "the VM restarted during a read connection"
            client.sendall(b"GET /_ping HTTP/1.1\r\nHost: docker\r\n\r\n")
            with HTTPResponse(client) as response:
                response.begin()
                assert response.status == 200 and response.read() == b"OK"


def browse(home, cli, ui, env, run):
    from ui import App

    run(cli, "config", "set", "idle_secs", "3")
    for name, policy in [("automatic", "always"), ("manual", "unless-stopped")]:
        run("docker", "run", "-d", "--network", "none", "--name", name, "--restart", policy,
            "--label", "com.docker.compose.project=teststack", "--label", "com.docker.compose.service=" + name,
            "alpine:3.23", "sh", "-c", "echo idle-test-output; exec sleep 300")
    run("docker", "stop", "-t", "0", "automatic", "manual")
    wait_for_sleep(home, 10)
    (home / "window.json").write_text(json.dumps({"section": 0, "tab": 3, "selected": ["project:teststack"]}))
    (home / "firdock").symlink_to(cli)
    env.update(PATH=str(home) + os.pathsep + env["PATH"], FIRDOCK_UI_DRIVE=str(home / "ui.sock"))
    app = subprocess.Popen([ui], env=env)
    try:
        a = App(env["FIRDOCK_UI_DRIVE"])
        a.wait("Services")
        for view in ["Logs", "manual", "Info", "Activity", "Containers"]:
            a.do(f'click "{view}"')
            time.sleep(0.4)
            assert state(home)["asleep"], f"opening {view} woke Docker and restarted stopped services"
        a.wait("Wake Docker")
        a.do('click "Wake Docker"')
        a.wait("1 of 2 running")
        a.do('click "Logs"')
        a.wait("idle-test-output")
        states = {c["Names"][0]: c["State"] for c in state(home, "containers")}
        assert states == {"/automatic": "running", "/manual": "exited"}, states
        print("Browsing left Docker asleep. Only an explicit wake restarted the always service.")
    finally:
        app.terminate()
        app.wait(timeout=10)
        run("docker", "rm", "-f", "automatic", "manual")


def exercise(home):
    root = Path(__file__).resolve().parents[1]
    cli = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else root / "target/release/firdock"
    env = {k: v for k, v in os.environ.items() if not k.startswith(("FIRDOCK_", "DOCKER_"))}
    env.update(FIRDOCK_HOME=str(home), FIRDOCK_IMAGE_DIR=str(root / "image/out"),
               FIRDOCK_MEMORY_GIB="2", FIRDOCK_DISK_GIB="8", FIRDOCK_CPUS="2",
               DOCKER_HOST="unix://" + str(home / "run/docker.sock"), DOCKER_CONFIG=str(home / "client"))

    def run(*cmd):
        subprocess.run(cmd, env=env, check=True, timeout=120)

    try:
        run(cli, "start")
        pid = state(home)["vm_pid"]
        # A running process must survive even after it frees its large allocation.
        run("docker", "run", "--rm", "--network", "none", "--tmpfs", "/work:size=1400m",
            "alpine:3.23", "sh", "-ec",
            "dd if=/dev/zero of=/work/data bs=1M count=1100 2>/dev/null; rm /work/data; sleep 13")
        keep_connected(home, pid)
        elapsed = wait_for_sleep(home, 20)
        print(f"VM {pid} went to sleep {elapsed:.1f} seconds after the last client disconnected")
        run("docker", "run", "--rm", "--network", "none", "alpine:3.23", "true")
        new_pid = state(home)["vm_pid"]
        assert new_pid and new_pid != pid
        # A small, warm VM should still be available after the fast path's grace period.
        time.sleep(13)
        assert state(home)["vm_pid"] == new_pid, "a small VM went to sleep early"
        if len(sys.argv) > 2:
            browse(home, cli, sys.argv[2], env, run)
    finally:
        run(cli, "stop")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="firdock-idle-", dir="/tmp") as folder:
        exercise(Path(folder).resolve())
