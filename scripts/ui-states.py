#!/usr/bin/env python3
"""Puts the app's Activity, Networks, Builds and Kubernetes screens into every state they have, with an engine that only
pretends (fake_engine.py), checks what they say and takes pictures. Needs no VM and no Docker:

  cargo build --manifest-path ui/Cargo.toml --features drive
  scripts/ui-states.py [FOLDER_FOR_PICTURES]

ONLY=networks,builds runs only these parts, and APP says where the app is if it isn't in ui/target/debug.
"""
import os, subprocess, sys, tempfile, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from fake_engine import *
from ui import App

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
APP = os.environ.get("APP", f"{ROOT}/ui/target/debug/Firdock")
SHOTS = sys.argv[1] if len(sys.argv) > 1 else None
SIZES = [(760, 460), (1080, 680), (1600, 1000)]
passed = failed = 0


def check(name, ok, detail=""):
    global passed, failed
    passed, failed = passed + bool(ok), failed + (not ok)
    print(f"ok   {name}" if ok else f"FAIL {name}: {str(detail)[:700]}", flush=True)


class Screen(App):
    def words(self):
        return [t[0] for t in self.texts()]

    def says(self, name, *wanted, sizes=False, seconds=6, never=()):
        """Checks that all of this is written there, and takes a picture."""
        end = time.time() + seconds * float(os.environ.get("PATIENCE", 1))
        while time.time() < end and not all(any(w in t for t in self.words()) for w in wanted):
            time.sleep(0.1)
        words = self.words()
        check(name, all(any(w in t for t in words) for w in wanted) and not any(any(n in t for t in words) for n in never), words)
        if SHOTS:
            for w, h in SIZES if sizes else [(1080, 680)]:
                self.do(f"size {w} {h}")
                time.sleep(0.35)
                self.do(f"shot {SHOTS}/{name.replace(' ', '-').replace(',', '')}{f'-{w}' if sizes else ''}.png")
            self.do("size 1080 680")
            time.sleep(0.2)


def many():
    """Fifty containers: eight projects, a machine or two, and everything that can be odd about them."""
    kinds = [("web", "nginx:alpine", ((8000, 80),)), ("api", "node:22-alpine", ((3000, 3000),)), ("db", "postgres:18-alpine", ((None, 5432),)), ("cache", "redis:7-alpine", ((None, 6379),)), ("worker", "python:3.13-slim", ())]
    names = ["shop", "blog", "analytics-platform-with-a-long-name", "mail", "auth", "search", "billing", "docs"]
    out = []
    for i, p in enumerate(names):
        for j, (n, image, ports) in enumerate(kinds):
            out.append(container(n, image, project=p, network=f"{p}_default", ip=f"172.{18 + i}.0.{j + 2}", ports=[(a and a + i, b) for a, b in ports], status="Up 2 hours (unhealthy)" if (i, j) == (1, 1) else None))
            out[-1]["Id"] = (f"{p}{n}".encode().hex() + "0" * 64)[:64]
    out += [container(f"loose-{i}", "alpine:3.23", ip=f"172.17.0.{i + 2}") for i in range(8)]
    return out + [container("registry", "registry:2", state="exited", ports=[(5000, 5000)]), container("stopped-one", state="exited")]


def use_some(e):
    for i, c in enumerate(e.containers):
        e.uses[c["Id"]] = ((i * 37 % 23) ** 2 / 4 if i % 3 else 0, (5 + i * 61 % 400) << 20, (i % 7 == 1) * 4e6, (i % 5 == 0) * 3e5 * (i + 1))
    e.uses.update(engine=(6, 160 << 20, 9e4, 0), net=(0, 0, 0, 2.5e6), ubuntu=(48, 700 << 20, 2e5, 4e4))


def activity(a, e):
    a.do("key cmd-8")
    a.says("activity with nothing running", "Docker engine", "Containers and machines show up here", sizes=True)
    e.containers = [container("web", "nginx:alpine", ip="172.17.0.2", ports=[(8080, 80)])]
    e.uses[e.containers[0]["Id"]] = (34, 90 << 20, 1e5, 8e5)
    e.changed()
    a.says("activity with one container", "nginx:alpine", "94 MB", sizes=True, seconds=8)
    e.containers = many()
    e.machines = [{"name": "ubuntu", "state": "running", "distro": "ubuntu", "release": "26.04", "arch": "arm64", "ip": "198.19.250.10"}]
    use_some(e)
    e.changed()
    time.sleep(12)
    a.says("activity with fifty containers", "billing", "5 containers", "Outside network", sizes=True)
    a.do("move 380 150")
    a.says("activity pointing at a graph", "seconds ago")
    y = next(t[2] for t in a.texts() if t[0] == "billing")
    a.do(f"right 400 {y + 8}")
    a.says("activity menu of a row", "End at once", "Copy name", "Stop all")
    a.do("key escape")
    a.do("key cmd-f")
    a.do("type ubun")
    a.says("activity filtered", "ubuntu 26.04", never=["shop"])
    a.do("key cmd-a")
    a.do("type nothing-like-this")
    a.says("activity without a match", "No matches")
    # The page of a container and of a machine.
    a.do("key cmd-a")
    a.do("type ubun")
    a.wait("ubuntu 26.04")
    a.do("click ubuntu")
    a.says("machine page", "of 12 cores", "26.04", sizes=True)
    a.do("key cmd-8")
    a.do("key cmd-f")
    a.do("type loose-3")
    time.sleep(0.5)
    # The first one is what was typed.
    a.do('click "loose-3" 2')
    a.says("container page", "of 12 cores", "no limit", "Status", sizes=True)
    a.do("key cmd-8")
    asked = len(e.asked)
    a.do("key cmd-2")
    time.sleep(3)
    before = sum(q.startswith("usage") for q in e.asked)
    time.sleep(5)
    check("nothing is measured on another screen", sum(q.startswith("usage") for q in e.asked) == before, e.asked[asked:])
    e.slow["usage"] = 3
    e.containers, e.machines = [container("web", "nginx:alpine", ip="172.17.0.2")], []
    e.changed()
    time.sleep(8)
    a.do("key cmd-8")
    a.says("activity while measuring", "…", "web")
    e.slow.clear()
    e.old = True
    time.sleep(2.5)
    a.says("activity with an engine from before the update", "Restart the engine to see this", seconds=8)
    e.old, e.asleep, e.containers = False, True, []
    e.changed()
    a.says("activity asleep", "Nothing is running", "VM is off", sizes=True, seconds=8)
    e.asleep = False
    e.changed()


def networks(a, e):
    e.containers, e.networks = [], []
    e.changed()
    a.do("key cmd-4")
    e.networks = BUILT_IN
    e.changed()
    a.says("networks with only Dockers own", "made by Docker", "bridge", "none", sizes=True)
    a.do("click none")
    a.says("network none", "no network at all", "No container is on this network")
    e.containers = many()
    e.networks = [network(f"{c}_default", f"172.{18 + i}.0.0/16", project=c) for i, c in enumerate(["shop", "blog", "analytics-platform-with-a-long-name", "mail", "auth", "search", "billing", "docs"])]
    e.networks += [network(f"net-{i:02d}", f"10.{50 + i}.0.0/24", internal=i % 9 == 0) for i in range(39)] + BUILT_IN
    e.changed()
    a.says("networks with fifty of them", "auth_default", "5 containers", sizes=True)
    a.do("click analytics-platform-with-a-long-name_default")
    a.says("network page", "Made by Compose", "On the Mac", "localhost:3002", "172.20.0.3", sizes=True)
    a.do("key cmd-f")
    a.do("type bridge")
    a.do("key enter")
    a.says("network bridge with eight containers", "by address only", "loose-0", "172.17.0.2")
    a.do("key cmd-f")
    a.do("key cmd-a")
    a.do("type net-0")
    time.sleep(0.4)
    a.do("click net-09")
    a.says("network that is internal", "No, containers only reach each other", "Your own")
    a.do("click 1026 22")
    a.says("network connect", "Connect to net-09", "It keeps the networks it has", sizes=True)
    a.do("key escape")
    a.do("click 503 22")
    a.says("network new", "New network", "Docker picks one", sizes=True)
    a.do("type net-09")
    a.do("key tab")
    a.do("type 10.0.0.7/24")
    a.says("network new, wrong", "There is a network with this name already", "has to be zero")
    a.do("key cmd-a")
    a.do("type 10.50.0.0/24")
    a.do("key shift-tab")
    a.do("key cmd-a")
    a.do("type mine")
    e.slow["POST /networks/create"] = 1.5
    e.refuse["POST /networks/create"] = "invalid pool request: Pool overlaps with other one on this address space"
    a.do("key enter")
    a.says("network being made", "Creating…")
    a.says("network refused", "Another network already uses these addresses", seconds=4)
    a.do("key escape")
    e.slow.clear()
    e.refuse.clear()
    a.do("click net-05")
    a.do("click 1054 22")
    a.says("network delete", "Delete the network net-05?", "No container uses it")
    a.do("key escape")


def networks_first(a, e):
    """What's shown before anything is known, with an app that has just been opened."""
    a.do("key cmd-4")
    a.says("networks loading", "Loading…")
    a.says("networks that could not be loaded", "Couldn't load the networks", "Try again", seconds=5)
    e.refuse.clear()
    e.slow.clear()
    e.networks = BUILT_IN
    a.do('click "Try again"')
    a.says("networks after trying again", "bridge", "made by Docker")
    e.old = False


FILE = "# The shop's API\nFROM node:22-alpine AS deps\nWORKDIR /app\nCOPY package*.json ./\nRUN npm ci --omit=dev\n\nFROM node:22-alpine\nCOPY --from=deps /app /app\nCMD [\"node\", \"server.js\"]\n"


def fill_builds(e):
    now = time.time()
    e.cache = (12_400_000_000, 9_100_000_000)
    e.steps = {
        "good": [step("a", "[internal] load build definition from Dockerfile", now - 900, now - 899.9) + step("b", "[deps 1/4] FROM docker.io/library/node:22-alpine@sha256:" + "a" * 64, now - 899, now - 899, True) + step("c", "[deps 3/4] COPY package*.json ./", now - 899, now - 898.8) + step("d", "[deps 4/4] RUN npm ci --omit=dev", now - 898.8, now - 861) + step("e", "[stage-1 2/2] COPY --from=deps /app /app", now - 861, now - 858) + step("f", "exporting to image", now - 858, now - 857) + said("d", "\x1b[33mnpm warn\x1b[0m deprecated inflight@1.0.6\n" + "".join(f"added package {i}\n" for i in range(400)) + "\nadded 400 packages in 37s\n", now - 862)],
        "bad": [step("a", "[internal] load build definition from Dockerfile", now - 300, now - 299.9) + step("c", "[deps 3/4] COPY package*.json ./", now - 299.9, now - 299.8, True) + step("d", "[deps 4/4] RUN npm ci --omit=dev", now - 299.8, now - 291, error="x") + step("e", "[stage-1 2/2] COPY --from=deps /app /app", needs=["d"]) + said("d", "npm error code ERESOLVE\nnpm error ERESOLVE unable to resolve dependency tree\nnpm error Found: react@19.0.0\n", now - 292)],
        "live": [step("a", "[internal] load build definition from Dockerfile", now - 14, now - 13.9) + step("b", "[deps 1/4] FROM docker.io/library/node:22-alpine", now - 13.9, now - 13) + step("d", "[deps 4/4] RUN npm ci --omit=dev", now - 13) + step("e", "[stage-1 2/2] COPY --from=deps /app /app", needs=["d"]) + step("f", "exporting to image", needs=["e"]) + said("d", "added 12 packages\nadded 40 packages\n")],
    }
    e.blobs = {"sha256:why": failure("exit code: 1", FILE, 5)}
    attrs = [("filename", "Dockerfile"), ("target", "prod"), ("build-arg:NODE_ENV", "production"), ("build-arg:VERSION", "2.14.0"), ("vcs:revision", "3f9c2d1"), ("vcs:source", "https://github.com/me/shop.git")]
    rest = [record(f"old{i}", f"service-{i:02d}:latest", now - 5000 - i * 4000, 3 + i * 7 % 200, 12, i % 12) for i in range(46)]
    rest.append(record("canceled", "half-done:latest", now - 4000, 12, 9))
    return [record("live", "shop-api:latest", now - 14), record("bad", "shop-api:latest", now - 300, 9, 8, 3, 'process "/bin/sh -c npm ci --omit=dev" did not complete successfully: exit code: 1', "sha256:why", attrs), record("good", "shop-api:latest", now - 900, 43, 14, 6, attrs=attrs, warnings=2)] + rest


def builds(a, e):
    e.containers, e.networks = [], BUILT_IN
    e.slow["ListenBuildHistory"], e.cache = 1.5, (12_400_000_000, 9_100_000_000)
    e.changed()
    a.do("key cmd-5")
    a.says("builds loading", "Loading…")
    a.says("builds with none", "No builds yet", sizes=True)
    all = fill_builds(e)
    e.slow.clear()
    e.builds = [all[2]]
    a.says("builds with one", "shop-api", "42% cached", "Build cache", sizes=True)
    e.builds = all
    a.says("builds with fifty", "running · ", "service-00", sizes=True)
    a.do('click "shop-api" 1')
    a.says("build running", "Running", "2 of 5 steps", "RUN npm ci --omit=dev", sizes=True)
    a.do('click "shop-api" 2')
    a.says("build failed", "Failed", "“npm ci --omit=dev” ended with exit code 1.", "ERESOLVE", "not run", sizes=True)
    a.do("click Details")
    a.says("build failed, in full", "What BuildKit said", "did not complete successfully")
    a.do("key escape")
    a.do('click "shop-api" 3')
    a.says("build done", "Done", "6 of 14 steps cached", "COPY --from=deps /app /app", sizes=True)
    a.do('click "RUN npm ci --omit=dev"')
    a.says("build step with its output", "The log has 203 more lines above this")
    a.do("click Log")
    a.says("build log", "added 400 packages in 37s", "deps 4/4", sizes=True)
    a.do("click Info")
    a.says("build info", "NODE_ENV", "production", "3f9c2d1", "Commit", sizes=True)
    a.do("click Delete…")
    a.says("build cache delete", "Delete the build cache?", "9.1 GB")
    a.do("key escape")
    a.do("click Steps")
    e.steps.pop("old0", None)
    a.do("click service-00")
    a.says("build that is forgotten", "already forgotten")
    e.asleep, before = True, len(e.asked)
    e.changed()
    a.says("builds asleep", "Asleep. This is the list from", "Wake it up", seconds=8, sizes=True)
    check("the app didn't ask for builds while asleep", not any(q.startswith(("POST /grpc", "GET /system")) for q in e.asked[before:]), e.asked[before:])


def builds_first(a, e):
    e.asleep = True
    e.changed()
    a.do("key cmd-5")
    a.says("builds asleep, never seen", "Asleep", "Wake it up", seconds=5)
    e.asleep = False
    e.refuse["POST /grpc"] = "page not found"
    e.changed()
    a.says("builds with a Docker that is too old", "Not with this engine", seconds=6)


def kubernetes(a, e):
    a.do("key cmd-7")
    a.says("kubernetes off", "Images you've built are there", "85 MB", "Start Kubernetes", sizes=True)
    e.refuse["k8s start"] = 'couldn\'t download Kubernetes: Head "https://registry-1.docker.io": dial tcp: lookup registry-1.docker.io: no such host'
    a.do('click "Start Kubernetes"')
    a.says("kubernetes that did not start", "Kubernetes didn't start", "Check the Mac's internet connection", "Start Kubernetes")
    os.makedirs(f"{e.home}/k8s")
    open(f"{e.home}/k8s/kubeconfig", "w").close()
    e.changed()
    a.says("kubernetes stopped", "Kubernetes is stopped", "Everything in the cluster is kept", never=["85 MB"])
    e.slow["kubectl"], e.k8s = 1.5, {"ready": True, "ports": []}
    e.changed()
    a.says("kubernetes loading", "Loading…")
    a.says("kubernetes with nothing in it", "Nothing in the cluster yet", "kubectl create deployment web", sizes=True)
    e.slow.clear()
    waits = lambda reason, message="": {"waiting": {"reason": reason, "message": message}}
    e.objects["/api/v1/pods"] = [pod(f"web-{i:02d}", labels={"app": "web"}, age=i * 7000) for i in range(40)] + [
        pod("api", "shop", state=waits("CrashLoopBackOff"), restarts=12), pod("db", "shop", "postgres:18", state=waits("ImagePullBackOff", 'Back-off pulling image "postgres:99": manifest unknown')),
        pod("migrate", "shop", state={"terminated": {"exitCode": 0, "reason": "Completed"}}), pod("a-pod-with-a-name-that-is-much-too-long-for-the-list-on-the-left", "kube-system")]
    e.objects["/api/v1/services"] = [{"metadata": {"name": "front", "namespace": "default"}, "spec": {"type": "LoadBalancer", "clusterIP": "10.43.0.7", "selector": {"app": "web"}, "ports": [{"port": 8080}]}}]
    e.objects["/api/v1/namespaces/shop/events"] = [{"type": "Warning", "reason": "Failed", "message": "Error: ErrImagePull", "count": 3, "metadata": {"name": "db.1", "namespace": "shop"}}]
    e.k8s = {"ready": True, "ports": [{"proto": "tcp", "port": 8080, "to": "10.43.0.7:8080"}]}
    e.changed()
    a.do("key cmd-1")
    a.do("key cmd-7")
    a.says("kubernetes with forty pods", "40 pods · 1 service", "Running · ", sizes=True)
    a.do("key cmd-f")
    a.do("type shop")
    a.says("kubernetes filtered by a namespace", "Keeps crashing · 12 restarts", "Can't get its image", "Finished", "2 failing", never=["web-01"])
    a.do("click db")
    a.do('click "Info"')
    a.says("kubernetes pod without its image", "There's no image with this name and tag", "Getting its image failed", "3 times", sizes=True)
    a.do("key cmd-f")
    a.do("key cmd-a")
    a.do("type fro")
    a.wait("localhost:8080")
    a.do("click front")
    a.says("kubernetes service", "Pods behind it", "front.default.svc.cluster.local", sizes=True)
    e.refuse["kubectl"], e.objects = "there's no cluster running. Start it with: firdock k8s start", {}
    a.do("key cmd-1")
    a.do("key cmd-7")
    a.says("kubernetes that can not be reached", "Couldn't load the cluster", "Try again")
    e.refuse.clear()
    a.do('click "Try again"')
    a.says("kubernetes after trying again", "Nothing in the cluster yet")
    e.asleep, before = True, len(e.asked)
    e.changed()
    time.sleep(1)
    a.do("key cmd-1")
    a.do("key cmd-7")
    a.says("kubernetes asleep", "Nothing runs in the cluster, so the VM is off", "Wake it up", sizes=True)
    time.sleep(2)
    check("looking at it doesn't wake the VM", not any(q.startswith("kubectl") for q in e.asked[before:]), e.asked[before:])
    e.slow["kubectl"] = 1.5
    a.do('click "Wake it up"')
    a.says("kubernetes waking up", "Waking up…")
    e.asleep = False
    e.changed()
    a.says("kubernetes after waking up", "Nothing in the cluster yet")


def pull(a, e, seconds):
    """Something that runs for this long, and that quitting would cut off."""
    e.slow["POST /images/create"] = seconds
    a.do("key cmd-2")
    a.wait("No images yet")
    a.do('click "Pull an image"')
    a.wait("Processor")
    a.do("type busybox")
    a.do("key enter")
    a.wait("Pulling busybox")


def ended(seconds=5):
    """How the app ended: 0 is well, and None is not at all."""
    try:
        return app.wait(seconds * float(os.environ.get("PATIENCE", 1)))
    except subprocess.TimeoutExpired:
        return None


def quits(how):
    """The Dock's Quit and a log out ask only if they'd cut something off."""
    def at_once(a, e):
        began = time.time()
        a.do(how)
        code = ended()
        check(f"with nothing running, {how} is over at once", code == 0, f"{code} after {time.time() - began:.1f} s")

    def asks(a, e):
        pull(a, e, 60)
        a.do(how)
        a.says(f"{how} asks while something runs", "Quit Firdock Dev now?", "Pulling busybox", "Stop and quit")
        a.do("key escape")
        a.says("Escape says no, and the app goes on", "Pulling busybox", never=["Stop and quit"])
        a.do("key cmd-4")
        a.says("and can be used as before", "made by Docker", never=["Stop and quit"])
        a.do(how)
        a.wait("Stop and quit")
        a.do('click "Stop and quit"')
        code = ended()
        check("a yes ends it", code == 0, code)

    def closed(a, e):
        pull(a, e, 60)
        a.do(how)
        a.wait("Stop and quit")
        a.do("key cmd-w")
        time.sleep(0.5)
        check("closing the window says no as well", app.poll() is None)
        a.do(how)
        time.sleep(1)
        a.says("without a window it opens one to ask in", "Quit Firdock Dev now?", "Stop and quit")

    def waits(a, e):
        pull(a, e, 4)
        a.do(how)
        a.wait("Stop and quit")
        if how == "dock-quit":
            # As someone does when nothing seems to happen.
            a.do(how)
            time.sleep(0.5)
            check("a second time changes nothing", app.poll() is None and a.words().count("Stop and quit") == 1, app.poll())
        code = ended(10)
        check("nobody answers, the work gets done, and then it ends by itself", code == 0, code)

    parts = [at_once, asks, closed, waits]
    for part in parts:
        part.__name__ = f"{how}-{part.__name__}"
    return parts


T = tempfile.mkdtemp(prefix="fd-states.", dir="/tmp")
if SHOTS:
    os.makedirs(SHOTS, exist_ok=True)
for n, part in enumerate([activity, networks, networks_first, builds, builds_first, kubernetes, *quits("dock-quit"), *quits("log-out")]):
    if os.environ.get("ONLY") and part.__name__ not in os.environ["ONLY"].split(","):
        continue
    print(f"== {part.__name__}")
    home = f"{T}/{n}"
    e = Engine(home)
    if part is networks_first:
        # An engine from before an update doesn't pass the list on, so Docker is asked, and may refuse.
        e.old, e.slow["GET /networks"], e.refuse["GET /networks"] = True, 1.5, "Error response from daemon: context deadline exceeded"
    e.networks = BUILT_IN if part.__name__.endswith("-asks") else []
    app = subprocess.Popen([APP], env={**os.environ, "FIRDOCK_HOME": home, "FIRDOCK_UI_DRIVE": f"{home}/ui.sock", "BUILDX_CONFIG": home}, stdout=subprocess.DEVNULL, stderr=open(f"{home}/app.log", "w"))
    try:
        a = Screen(f"{home}/ui.sock")
        a.do("size 1080 680")
        a.wait("Containers")
        part(a, e)
    finally:
        app.kill()
        said_wrong = [l for l in open(f"{home}/app.log") if "panicked" in l]
        check("nothing went wrong inside", not said_wrong, said_wrong)
subprocess.run(["rm", "-rf", T])
print(f"{passed} passed, {failed} failed")
sys.exit(failed > 0)
