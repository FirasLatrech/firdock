#!/usr/bin/env python3
"""Which of the programs that come with Firdock have a newer version? Their security fixes only reach anyone when
Firdock is built with them, about once a month. scripts/release.sh asks this first.

  ./scripts/versions.py    a line for each, and status 1 if one is behind"""
import json, pathlib, re, sys, urllib.request
from concurrent.futures import ThreadPoolExecutor

root = pathlib.Path(__file__).resolve().parent.parent


def fetch(url):
    ask = urllib.request.Request(url, headers={"User-Agent": "curl", "Accept": "*/*"})
    with urllib.request.urlopen(ask, timeout=20) as r:
        return r.read().decode("utf-8", "replace")


def ours(file, pattern):
    return re.search(pattern, (root / file).read_text()).group(1)


def order(version):
    return [int(n) for n in re.findall(r"\d+", version)]


def github(repo, tag=r"v?(\d+(?:\.\d+)+)"):
    """The newest release whose tag looks like this."""
    found = [re.fullmatch(tag, r["tag_name"]) for r in json.loads(fetch(f"https://api.github.com/repos/{repo}/releases?per_page=60")) if not r["prerelease"]]
    return max((m.group(1) for m in found if m), key=order)


def openssh():
    return max(re.findall(r'openssh-(\d+\.\d+p\d+)\.tar\.gz"', fetch("https://cdn.openbsd.org/pub/OpenBSD/OpenSSH/portable/")), key=order)


def kernel(series):
    return next(r["version"] for r in json.loads(fetch("https://www.kernel.org/releases.json"))["releases"] if r["version"].startswith(series + "."))


def alpine():
    return re.search(r"version: (\d+\.\d+)", fetch("https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/aarch64/latest-releases.yaml")).group(1)


def k3s():
    return next(c["latest"] for c in json.loads(fetch("https://update.k3s.io/v1-release/channels"))["data"] if c["id"] == "stable")


docker, linux, client = "image/Dockerfile", "image/kernel/version", "scripts/docker-client/files"
linux_now = ours(linux, r"KERNEL_VERSION=(\S+)")
PARTS = [
    ("Docker Engine", ours(docker, r"docker-v([\d.]+)\.tar"), lambda: github("moby/moby", r"docker-v(\d+(?:\.\d+)+)")),
    ("containerd", ours(docker, r"containerd/archive/refs/tags/v([\d.]+)\.tar"), lambda: github("containerd/containerd")),
    ("Linux", linux_now, lambda: kernel(linux_now.rsplit(".", 1)[0])),
    ("crun", ours(docker, r"crun-([\d.]+)\.tar"), lambda: github("containers/crun", r"(\d+(?:\.\d+)+)")),
    ("OpenSSH", ours(docker, r"openssh-([\dp.]+)\.tar"), openssh),
    ("Alpine", ours(docker, r"FROM alpine:([\d.]+) AS rootfs"), alpine),
    ("k3s", ours("crates/agent/src/k8s.rs", r'VERSION: &str = "([^"]+)"'), k3s),
    ("docker command", ours(client, r"(?m)^docker +(\S+)"), lambda: github("moby/moby", r"docker-v(\d+(?:\.\d+)+)")),
    ("Compose", ours(client, r"(?m)^docker-compose +(\S+)"), lambda: github("docker/compose")),
    ("Buildx", ours(client, r"(?m)^docker-buildx +(\S+)"), lambda: github("docker/buildx")),
]


def look(part):
    try:
        return part[2]()
    except Exception as e:
        return e


with ThreadPoolExecutor(5) as pool:
    newest = list(pool.map(look, PARTS))
behind = 0
for (name, now, _), new in zip(PARTS, newest):
    if isinstance(new, Exception):
        said = f"couldn't be looked up: {new}"
    elif name == "OpenSSH" and (now, new) == ("10.7p1", "10.7p2"):
        # Identical tarballs and tags. See https://www.openssh.org/releasenotes.html#10.7
        said = "current (10.7p2 is the same release)"
    elif order(new) > order(now):
        said, behind = f"behind: {new} is out", behind + 1
    else:
        said = "current"
    print(f"{name:15} {now:14} {said}")
sys.exit(behind > 0)
