#!/usr/bin/env python3
"""Uses the app's Activity, Networks, Builds and Kubernetes screens and its menu from a script, and checks what they say
against Docker. Needs a running engine, and the app built for scripts:

  FIRDOCK_HOME=/tmp/x target/release/firdock start
  cargo build --manifest-path ui/Cargo.toml --features drive
  scripts/e2e-ui-activity.py /tmp/x [FOLDER_FOR_PICTURES]

It makes containers, networks and images whose names begin with "e2eui" and deletes them again. It also makes a
Kubernetes cluster, which downloads 85 MB into the VM, unless there is one already. ONLY=networks,kubernetes runs only
these parts, and APP says where the app is if it isn't in ui/target/debug. With IDLE=1
it also waits for the VM to fall asleep under each screen, which takes an engine without other containers that
was started with FIRDOCK_IDLE_SECS=15.
"""
import json, os, re, subprocess, sys, tempfile, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from ui import App

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HOME = os.path.abspath(sys.argv[1]) if len(sys.argv) > 1 else sys.exit(__doc__)
SHOTS = sys.argv[2] if len(sys.argv) > 2 else None
P = "e2eui"
T = tempfile.mkdtemp(prefix="firdock-e2e-ui.")
ENV = {k: v for k, v in os.environ.items() if k != "DOCKER_CONTEXT"}
# Builds must run in the engine under test, and nothing here may change this Mac's own Docker settings.
ENV.update(DOCKER_HOST=f"unix://{HOME}/run/docker.sock", BUILDX_BUILDER="default", DOCKER_CONFIG=f"{T}/docker", FIRDOCK_HOME=HOME)
os.mkdir(f"{T}/docker")
with open(f"{T}/docker/config.json", "w") as f:
    json.dump({"cliPluginsExtraDirs": [os.path.expanduser("~/.docker/cli-plugins")]}, f)
passed = failed = 0


def check(name, ok, detail=""):
    global passed, failed
    passed, failed = passed + bool(ok), failed + (not ok)
    print(f"ok   {name}" if ok else f"FAIL {name}: {str(detail)[:400]}", flush=True)


def docker(*args, ok=True):
    r = subprocess.run(["docker", *args], env=ENV, capture_output=True, text=True)
    if ok and r.returncode:
        sys.exit(f"docker {' '.join(args)}: {r.stderr.strip()}")
    return r.stdout.strip()


def state(question="state"):
    import socket
    s = socket.socket(socket.AF_UNIX)
    s.connect(f"{HOME}/run/control.sock")
    s.sendall(f"{question}\n".encode())
    b = b""
    while d := s.recv(65536):
        b += d
    return json.loads(b or b"null")


def until(what, seconds=10):
    """The first answer that says yes, or the last one."""
    end = time.time() + seconds * float(os.environ.get("PATIENCE", 1))
    while True:
        r = what()
        if r or time.time() > end:
            return r
        time.sleep(0.15)


def clean():
    ids = docker("ps", "-aq", "--filter", f"name={P}", ok=False).split()
    if ids:
        docker("rm", "-f", *ids, ok=False)
    docker("compose", "-p", f"{P}shop", "down", "-t", "0", ok=False)
    for n in docker("network", "ls", "-q", "--filter", f"name={P}", ok=False).split():
        docker("network", "rm", n, ok=False)
    for i in docker("images", "-q", f"{P}*", ok=False).split():
        docker("rmi", "-f", i, ok=False)


class Screen(App):
    def words(self):
        return [t[0] for t in self.texts()]

    def has(self, *texts, seconds=10):
        """Whether all of these are written somewhere, after a while."""
        return until(lambda: all(any(x in w for w in self.words()) for x in texts), seconds)

    def gone(self, text, seconds=10):
        return until(lambda: all(text not in w for w in self.words()), seconds)

    def row(self, name):
        """What's written in the same line as this, left of it and right of it."""
        all = self.texts()
        hit = next((t for t in all if t[0] == name and t[1] > 230), None)
        return [t[0] for t in all if hit and abs((t[2] + t[4] / 2) - (hit[2] + hit[4] / 2)) < 9]

    def at(self, name):
        return next((t for t in self.texts() if t[0] == name and t[1] > 230), None)

    def shot(self, name):
        if SHOTS:
            os.makedirs(SHOTS, exist_ok=True)
            self.do(f"shot {SHOTS}/{name}.png")

    def sizes(self, name):
        if SHOTS:
            for w, h in [(760, 460), (1600, 1000), (1080, 680)]:
                self.do(f"size {w} {h}")
                time.sleep(0.4)
                self.shot(f"{name}-{w}")

    def clicked(self, text, *then, seconds=10):
        """Clicks this once it's there, and waits for what that brings."""
        self.wait(text, seconds)
        self.do(f'click "{text}"')
        for t in then:
            self.wait(t, seconds)

    def press(self, x, y):
        self.do(f"click {x} {y}")

    def on_row(self, name, x=None):
        """Clicks in the row with this name, on the name itself or further along."""
        # Rows that use about the same keep changing places, until the pointer is over them.
        self.do("move 600 420")
        t = self.at(name)
        self.press(x or t[1] + 5, t[2] + t[4] / 2)

    def heading(self, column):
        """Clicks the head of a column in the table of activity."""
        t = next(t for t in self.texts() if t[0] == column and t[1] > 230 and 180 < t[2] < 225)
        self.press(t[1] + 5, t[2] + 8)


# Where the last button of a row is, in a window 1080 wide: in Activity, in a list, and in the bars above. And
# where a project is folded in Activity.
STOP, LAST, BAR_LIST, BAR, FOLD = 1053, 503, 503, 1054, 229


def number(texts, unit):
    """The first number with this unit in a row."""
    for t in texts:
        if m := re.fullmatch(rf"([\d.]+) ?{unit}", t):
            return float(m[1])


def activity(a):
    print("== activity")
    docker("run", "-d", "--name", f"{P}-busy", "alpine:3.23", "sh", "-c", "while :; do :; done")
    docker("run", "-d", "--name", f"{P}-full", "-m", "64m", "alpine:3.23", "sh", "-c", "head -c 30000000 /dev/zero | tail -c 30000000 | sleep 999")
    docker("run", "-d", "--name", f"{P}-host", "--network", "host", "alpine:3.23", "sleep", "999")
    shop()
    a.clicked("Activity", "Outside network")
    busy = until(lambda: (number(a.row(f"{P}-busy"), "%") or 0) > 60 and a.row(f"{P}-busy"), 12)
    check("a container that eats a core shows it", busy, a.row(f"{P}-busy"))
    check("the VM's own total is there", a.has("cores", "at most"))
    check("a project is one row with its containers under it", a.row(f"{P}shop") and "3 containers" in a.row(f"{P}shop") and a.at("site"), a.row(f"{P}shop"))
    memory = number(a.row(f"{P}-full"), "MB")
    stats = json.loads(docker("stats", "--no-stream", "--format", "{{json .}}", f"{P}-full"))["MemUsage"]
    check("its memory is what docker stats says", memory and abs(memory - float(re.match(r"[\d.]+", stats)[0]) * 1.048576) < 3, (memory, stats))
    check("no network where it can't be told apart", "–" in a.row(f"{P}-host"), a.row(f"{P}-host"))
    mine = lambda: [t[0] for t in a.texts() if t[0] in (f"{P}-busy", f"{P}-full", f"{P}-host")]
    a.heading("Name")
    check("a click on a column sorts by it", until(lambda: mine() == sorted(mine()), 3), mine())
    a.heading("Name")
    check("and a second one turns it around", until(lambda: mine() == sorted(mine(), reverse=True), 3), mine())
    a.heading("CPU")
    check("the hungriest is on top", until(lambda: mine()[0] == f"{P}-busy", 3), mine())
    a.sizes("activity")
    # The arrow in front of its name. A click on the name opens its page.
    a.on_row(f"{P}shop", FOLD)
    check("a project folds", a.gone("site", 3))
    a.on_row(f"{P}shop", FOLD)
    # The stop button is the last thing in the row.
    a.on_row(f"{P}-busy", STOP)
    check("stopping says so", a.has("stopping…", seconds=3), a.words())
    a.on_row(f"{P}-busy", STOP)
    time.sleep(1)
    running = docker("inspect", "-f", "{{.State.Running}}", f"{P}-busy")
    check("a double click doesn't end it", running == "true", running)
    time.sleep(2.5)
    a.on_row(f"{P}-busy", STOP)
    ended = until(lambda: a.at(f"{P}-busy") is None, 5) and docker("inspect", "-f", "{{.State.ExitCode}}", f"{P}-busy")
    check("a click on one that hangs ends it at once", ended == "137", ended)
    a.on_row(f"{P}-full")
    check("a row leads to the container, with its own graphs", a.has("Status", "of 67 MB at most", "Network"), a.words()[-30:])
    a.sizes("container")
    a.do("key cmd-8")
    a.wait("Outside network")
    a.heading("Name")
    for k in ["cmd-up", "down", "up", "enter"]:
        a.do(f"key {k}")
    check("the keyboard opens a row, too", a.has("Status", seconds=4), a.words()[-30:])


def shop():
    with open(f"{T}/compose.yml", "w") as f:
        f.write("services:\n  db: {image: 'redis:7-alpine'}\n  site: {image: 'nginx:alpine', ports: ['18477:80']}\n  worker: {image: 'alpine:3.23', command: sleep 999}\n")
    docker("compose", "-p", f"{P}shop", "-f", f"{T}/compose.yml", "up", "-d")


def networks(a):
    print("== networks")
    net = f"{P}-net"
    shop()
    a.clicked("Networks", "made by Docker", "bridge")
    docker("network", "create", "--subnet", "10.77.0.0/24", f"{P}-made")
    check("a network made elsewhere shows up by itself", a.has(f"{P}-made", "10.77.0.0/24", seconds=5))
    docker("network", "rm", f"{P}-made")
    check("and goes away by itself", a.gone(f"{P}-made", 5))
    a.clicked(f"{P}shop_default", "Made by Compose", "On the Mac")
    ip = docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", f"{P}shop-site-1")
    check("who is on it, with address, names and ports", a.has(ip, "site", f"{P}shop-site-1", f"site.{P}shop.firdock.local", "localhost:18477"), a.words())
    a.sizes("network")
    a.do("opened")
    a.clicked("localhost:18477")
    a.clicked(f"site.{P}shop.firdock.local")
    opened = json.loads(a.do("opened"))
    check("ports and names open in the browser", opened == ["http://localhost:18477", f"https://site.{P}shop.firdock.local"], opened)
    a.clicked("bridge", "by address only")
    a.press(BAR_LIST, 22)
    a.wait("New network")
    a.do("key escape")
    check("Escape closes the sheet", a.gone("No way to the internet or the Mac", 3))
    a.press(BAR_LIST, 22)
    a.wait("New network")
    a.do(f"type {net}")
    a.do("key tab")
    a.do("type 10.78.0.5/24")
    check("a wrong subnet is refused with a reason", a.has("has to be zero"))
    a.shot("network-new")
    a.do("key cmd-a")
    a.do("type 10.78.0.0/24")
    a.do("key enter")
    check("a new network", until(lambda: docker("network", "inspect", "-f", "{{(index .IPAM.Config 0).Subnet}}", net, ok=False) == "10.78.0.0/24") and a.has("No container is on this network"))
    a.press(BAR - 28, 22)
    a.wait(f"Connect to {net}")
    a.shot("network-connect")
    a.clicked("worker")
    aliases = lambda: docker("inspect", "-f", f'{{{{json (index .NetworkSettings.Networks "{net}").Aliases}}}}', f"{P}shop-worker-1", ok=False)
    check("a container joins under its service's name", until(lambda: "worker" in aliases()) and a.has("10.78.0.2", "worker"), (aliases(), a.words()))
    a.on_row("worker", BAR)
    check("leaving is asked first", a.has(f"Disconnect worker from {net}?", "You can connect it again"))
    a.do("key enter")
    check("and done", until(lambda: net not in docker("inspect", "-f", "{{json .NetworkSettings.Networks}}", f"{P}shop-worker-1")))
    a.wait("No container is on this network")
    a.press(BAR, 22)
    check("deleting names it", a.has(f"Delete the network {net}?"))
    a.clicked("Delete")
    check("and it's gone", until(lambda: net not in docker("network", "ls", "--format", "{{.Name}}").split()) and a.gone(net, 5))
    a.clicked(f"{P}shop_default", "Made by Compose")
    a.press(BAR, 22)
    check("a network in use isn't deleted", a.has("is in use by") and f"{P}shop_default" in docker("network", "ls", "--format", "{{.Name}}"))


def build(folder, tag, *more, wait=True):
    os.makedirs(f"{T}/{folder}", exist_ok=True)
    p = subprocess.Popen(["docker", "buildx", "build", "--builder", "default", "-t", tag, *more, f"{T}/{folder}"], env=ENV, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return p.wait() if wait else p


def write(folder, dockerfile, **files):
    os.makedirs(f"{T}/{folder}", exist_ok=True)
    for name, text in {"Dockerfile": dockerfile, **files}.items():
        with open(f"{T}/{folder}/{name}", "w") as f:
            f.write(text)


def builds(a):
    print("== builds")
    stamp = time.time()
    a.clicked("Builds")
    write("good", f"FROM alpine:3.23 AS tools\nRUN echo {stamp} > /when\nRUN for i in 1 2 3 4 5 6; do echo \"step line $i\"; sleep 0.5; done\nFROM alpine:3.23\nARG COLOR=red\nCOPY --from=tools /when /when\nRUN echo $COLOR {stamp}\n")
    p = build("good", f"{P}-good:v1", "--build-arg", "COLOR=blue", "--progress", "plain", wait=False)
    check("a build shows up while it runs", a.has(f"{P}-good:v1", "running · ", seconds=6), a.words())
    a.clicked(f"{P}-good:v1", "Running")
    check("with its steps", a.has("RUN echo", "Running", seconds=6), a.words())
    a.clicked("Log")
    check("and its log as it's written", a.has("step line 2", seconds=6), a.words())
    a.shot("build-running")
    p.wait()
    check("it's done by itself", until(lambda: any(re.match(r"just now · [\d.]+ s", w) for w in a.words()), 5), a.words())
    a.clicked("Steps", "Done")
    a.sizes("build")
    a.clicked("Info", f"{P}-good:v1", "COLOR", "blue")
    check("what it made leads to the image", a.at(f"{P}-good:v1") is not None)
    a.shot("build-info")
    write("bad", "FROM alpine:3.23\nWORKDIR /app\nRUN echo getting ready; \\\n    echo it breaks here >&2; exit 3\nRUN echo never\n")
    build("bad", f"{P}-bad")
    check("a failed build says so", a.has(f"{P}-bad", "failed after", seconds=6), a.words())
    a.clicked(f"{P}-bad")
    a.clicked("Steps")
    check("with the reason, the lines and what it said", a.has("ended with exit code 3", "Dockerfile", "it breaks here", "RUN echo getting ready"), a.words())
    a.sizes("build-failed")
    write("missing", "FROM alpine:3.23\nCOPY nothere.txt /\n")
    build("missing", f"{P}-missing")
    a.clicked(f"{P}-missing")
    check("a missing file is explained", a.has("isn't in the folder that's built"), a.words())
    check("the cache has a size", a.has("Build cache "))
    count = lambda: a.words().count(f"{P}-missing")
    before = count()
    a.press(LAST, a.at(f"{P}-missing")[2] + 14)
    a.wait("Delete the build of")
    a.do('click "Delete"')
    check("a build can leave the history", until(lambda: count() < before, 6), a.words())


def menu(a):
    print("== menu")
    listed = lambda: json.loads(a.do("menu"))
    top = lambda: listed()[0]
    n = len(docker("ps", "-q").split())
    check("the first row says how many run", until(lambda: top().startswith(f"{n} running"), 5), top())
    docker("run", "-d", "--name", f"{P}-menu", "alpine:3.23", "sh", "-c", "while :; do :; done")
    check("a new container is in it within 2 seconds", until(lambda: any(f"{P}-menu" in r for r in listed()) and top().startswith(f"{n + 1} running"), 2), listed())
    a.do("menu open")
    check("open, it says what's used and by whom", until(lambda: "CPU" in top() and f"mostly {P}-menu" in top(), 6), top())
    docker("rm", "-f", f"{P}-menu")
    time.sleep(1)
    check("its rows don't change while it's open", any(f"{P}-menu" in r for r in listed()))
    a.do("menu close")
    check("but once it's closed", until(lambda: not any(f"{P}-menu" in r for r in listed()), 3), listed())
    a.do("menu activity")
    check("the first row leads to Activity", a.has("Outside network", seconds=4))


PODS = """
apiVersion: apps/v1
kind: Deployment
metadata: {name: web}
spec:
  selector: {matchLabels: {app: web}}
  template:
    metadata: {labels: {app: web}}
    spec: {terminationGracePeriodSeconds: 1, containers: [{name: web, image: "nginx:alpine", imagePullPolicy: IfNotPresent}]}
---
apiVersion: v1
kind: Service
metadata: {name: front}
spec: {type: LoadBalancer, selector: {app: web}, ports: [{port: 18478, targetPort: 80}]}
---
apiVersion: v1
kind: Service
metadata: {name: inner}
spec: {selector: {app: web}, ports: [{port: 80}]}
---
apiVersion: v1
kind: Pod
metadata: {name: nope}
spec: {containers: [{name: nope, image: "mirror.gcr.io/library/there-is-no-such-image:v9"}]}
---
apiVersion: v1
kind: Namespace
metadata: {name: shop}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: crash, namespace: shop}
spec:
  selector: {matchLabels: {app: crash}}
  template:
    metadata: {labels: {app: crash}}
    spec: {terminationGracePeriodSeconds: 1, containers: [{name: crash, image: "alpine:3.23", command: [sh, -c, "echo no database at db; exit 3"]}, {name: side, image: "alpine:3.23", command: [sleep, "9999"]}]}
---
apiVersion: v1
kind: PersistentVolumeClaim
metadata: {name: orders}
spec: {accessModes: [ReadWriteOnce], resources: {requests: {storage: 1Gi}}}
"""


def kubectl(*args, stdin=None):
    r = subprocess.run([f"{ROOT}/target/release/firdock", "kubectl", *args], env=ENV, input=stdin, capture_output=True, text=True)
    return (r.stdout + r.stderr).strip()


def followers():
    """How many kubectl the app is running to follow the cluster."""
    return len(subprocess.run(["pgrep", "-P", str(app.pid), "-f", "kubectl get --raw"], capture_output=True, text=True).stdout.split())


def kubernetes(a):
    print("== kubernetes")
    if state()["k8s"] or os.path.exists(f"{HOME}/k8s/kubeconfig"):
        return print("     left out: there's a cluster already, and this would delete it")
    a.do("key cmd-7")
    check("off, it says what it is and what it costs", a.has("Images you've built are there", "85 MB", "200 MB", "Start Kubernetes"), a.words())
    a.sizes("k8s-off")
    a.clicked("Start Kubernetes")
    check("while it starts it says how far it is", a.has("Downloading Kubernetes", seconds=5), a.words())
    a.shot("k8s-starting")
    check("an empty one says what to do", a.has("Nothing in the cluster yet", "kubectl create deployment web", seconds=150), a.words())
    a.sizes("k8s-empty")
    kubectl("apply", "-f", "-", stdin=PODS)
    pod = until(lambda: next((w for w in a.words() if w.startswith("web-")), None), 30)
    check("pods show up by themselves", pod)
    check("and say in plain words how they are", a.has("Running · ", "Can't get its image", "Keeps crashing", "Only inside the cluster", "localhost:18478", seconds=60), a.words())
    a.sizes("k8s-list")
    a.clicked("nope", "There's no image with this name and tag")
    a.clicked("Logs")  # The app keeps the tab that was open last.
    check("one without an image has no log, but a reason", a.has("No log yet"), a.words())
    crash = next(w for w in a.words() if w.startswith("crash-"))
    a.clicked(crash, "no database at db")
    check("the log of one that crashes, and how it ended", a.has("ended with exit code 3"), a.words())
    a.sizes("k8s-crash")
    a.clicked("Info")
    check("its containers and what happened", a.has("Part of the deployment crash", "side", "What happened", "It ended soon after its start"), a.words())
    a.shot("k8s-crash-info")
    a.do("opened")
    a.clicked("front", "Pods behind it", pod)
    a.sizes("k8s-service")
    a.do('click "localhost:18478" 2')
    a.do("key cmd-o")
    opened = json.loads(a.do("opened"))
    check("a service opens in the browser", opened == ["http://localhost:18478"] * 2, opened)
    page = until(lambda: subprocess.run(["curl", "-s", "-m", "3", "http://localhost:18478"], capture_output=True, text=True).stdout)
    check("and answers there", "Welcome to nginx" in page, page)
    # Left goes from a pod up to its namespace, and once more folds it.
    a.do(f"click {crash}")
    a.do("key left")
    a.do("key left")
    check("a namespace folds with the keyboard", a.gone(crash, 3) and a.at("shop"), a.words())
    a.do("key right")
    check("and unfolds", a.has(crash, seconds=3))
    a.do("key cmd-k")
    a.do("type nope")
    check("the palette finds a pod", a.has("pod · can't get its image", seconds=3), a.words())
    a.do("key enter")
    a.do("key cmd-backspace")
    check("deleting asks first", a.has("Delete the pod nope?", "Nothing makes a new one", seconds=3), a.words())
    a.do("key enter")
    check("and does it", until(lambda: "nope" not in kubectl("get", "pods", "-o", "name"), 10) and a.gone("nope", 10), a.words())
    a.clicked("web-" + pod[4:])
    a.do("key cmd-backspace")
    a.wait("The deployment web makes a new one")
    a.do("key enter")
    check("one of a deployment is made anew", until(lambda: a.at(pod) is None and any(w.startswith("web-") for w in a.words()), 20), a.words())
    kubectl("scale", "deployment", "web", "--replicas=3")
    check("what kubectl does shows up", until(lambda: sum(w.startswith("web-") for w in a.words()) >= 3, 20), a.words())
    check("it's followed while it's on the screen", followers() >= 2, followers())
    a.do("key cmd-1")
    check("and not while something else is", until(lambda: followers() == 0, 5), followers())
    a.do("key cmd-7")
    a.wait("web-")
    config = f"{HOME}/no-mac/home/.kube/config"
    a.clicked("[More]", "Add to my kubectl")
    a.clicked("Add to my kubectl", "Use it with kubectl --context")
    check("it can be added to one's own kubectl", "client-certificate" in open(config).read())
    a.clicked("[More]", "Take out of my kubectl")
    a.clicked("Take out of my kubectl", "as it was before")
    check("and taken out again", "client-certificate" not in open(config).read())
    a.clicked("[More]", "Stop")
    a.clicked("Stop", "Kubernetes is stopped", seconds=40)
    check("stopped, it says that everything is kept", a.has("Everything in the cluster is kept"))
    a.shot("k8s-stopped")
    a.clicked("Start")
    check("and all of it comes back", a.has("Running · ", "localhost:18478", seconds=60), a.words())
    a.clicked("[More]", "Delete cluster…")
    a.clicked("Delete cluster…", "Delete the cluster?")
    check("deleting names what goes", a.has("Everything in it is deleted for good", "orders"), a.words())
    a.shot("k8s-delete")
    a.clicked("Delete cluster", "Start Kubernetes", seconds=60)
    check("and it's gone", not state()["k8s"] and not os.path.exists(f"{HOME}/k8s"))


def kubernetes_asleep(a):
    print("== kubernetes asleep")
    if state()["k8s"] or os.path.exists(f"{HOME}/k8s/kubeconfig"):
        return print("     left out: there's a cluster already, and this would delete it")
    a.do("key cmd-7")
    a.clicked("Start Kubernetes", "Nothing in the cluster yet", seconds=150)
    check("an empty cluster on the screen lets the VM sleep", until(lambda: state()["asleep"], 60) and a.has("Nothing runs in the cluster, so the VM is off", seconds=8), a.words())
    a.shot("k8s-asleep")
    a.do("key cmd-1")
    a.do("key cmd-7")
    time.sleep(3)
    check("looking at it doesn't wake it", state()["asleep"] and followers() == 0)
    a.clicked("Wake it up")
    check("until someone asks", a.has("Nothing in the cluster yet", seconds=30) and not state()["asleep"], a.words())
    kubectl("create", "deployment", "web", "--image", "nginx:alpine")
    check("and then it shows what's new", a.has("web-", "Running", seconds=30), a.words())
    a.clicked("[More]", "Delete cluster…")
    a.clicked("Delete cluster…", "Everything in it is deleted for good")
    a.do("key enter")
    check("deleting it leaves nothing", a.has("Start Kubernetes", seconds=60) and not state()["k8s"], a.words())


def asleep(a):
    print("== asleep")
    clean()
    for screen, said in [("Activity", "Nothing is running"), ("Networks", "made by Docker"), ("Builds", "Asleep")]:
        if state()["asleep"]:
            docker("run", "--rm", "alpine:3.23", "true")
        a.clicked(screen)
        slept = until(lambda: state()["asleep"], 60)
        check(f"the VM falls asleep with {screen} open", slept)
        check(f"{screen} says so", a.has(said, seconds=8), a.words())
        a.shot(f"asleep-{screen.lower()}")
        for other in ["Images", "Activity", "Networks", "Builds"]:
            a.clicked(other)
            time.sleep(1)
        check("looking at the others doesn't wake it", state()["asleep"])
    a.clicked("Builds")
    a.clicked("Wake it up")
    check("until someone asks", until(lambda: not state()["asleep"] and a.has("Build cache", seconds=1), 10), a.words())


clean()
app = subprocess.Popen([os.environ.get("APP", f"{ROOT}/ui/target/debug/Firdock")], env={**ENV, "FIRDOCK_UI_DRIVE": f"{T}/ui.sock"}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
try:
    a = Screen(f"{T}/ui.sock")
    a.do("size 1080 680")
    a.wait("Containers")
    for part in [activity, networks, builds, menu, kubernetes] + ([asleep, kubernetes_asleep] if os.environ.get("IDLE") else []):
        if not os.environ.get("ONLY") or part.__name__ in os.environ["ONLY"].split(","):
            part(a)
finally:
    app.kill()
    clean()
    subprocess.run(["rm", "-rf", T, f"{HOME}/no-mac"])
print(f"{passed} passed, {failed} failed")
sys.exit(failed > 0)
