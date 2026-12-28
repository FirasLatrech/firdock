#!/usr/bin/env python3
"""Makes, changes and tidies things in the app as a person would, and checks with `docker` what came of it:
pulling, running, Compose projects, containers, volumes, images as tars, and cleaning up.

It deletes things, so it needs an engine of its own with no containers in it, and refuses any other:

  cargo build --manifest-path ui/Cargo.toml --features drive
  FIRDOCK_HOME=/tmp/x target/release/firdock start
  FIRDOCK_HOME=/tmp/x scripts/e2e-ui-actions.py [--shots FOLDER] [PART...]

PART is one of: pull run compose container volume image clean. Without any, all of them run, in about a minute.
--shots saves a picture of every sheet and page at three window sizes. The app has no window meanwhile, and neither
the Mac's clipboard nor its browser is touched. Needs a network for the pulls, and `docker` with Compose.
"""
import json, os, re, subprocess, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from ui import App  # noqa: E402

SIZES = [(760, 460), (1080, 680), (1600, 1000)]
SMALL = "alpine:3.23"
failed = []


def check(name, ok, more=""):
    print(f"  {'ok  ' if ok else 'FAIL'} {name}{'' if ok else f'  {more}'}", flush=True)
    if not ok:
        failed.append(name)


class Window(App):
    """The app, with what a person would look for: a text, or an icon beside a text."""

    def __init__(self, path, shots):
        super().__init__(path)
        self.shots, self.taken = shots, 0

    def has(self, text):
        return any(text in t[0] for t in self.texts())

    def until(self, what, seconds=10.0, gone=False):
        """Waits for a text, or until a function says yes."""
        end = time.time() + seconds * float(os.environ.get("PATIENCE", 1))
        while time.time() < end:
            if (what() if callable(what) else self.has(what) != gone):
                return True
            time.sleep(0.05)
        return False

    def need(self, text, seconds=10.0):
        if not self.until(text, seconds):
            picture = f"{self.shots or tempfile.gettempdir()}/not-there.png"
            self.do(f"shot {picture}")
            sys.exit(f"'{text}' didn't show up within {seconds} s, see {picture}. On the screen: {[t[0] for t in self.texts()]}")

    def click(self, text, beside=None, last=False, verb="click", exact=False):
        """Clicks a text. An icon is a text in brackets, and `beside` picks the one in the same row as another text."""
        if exact and not self.until(lambda: any(t[0] == text for t in self.texts())):
            sys.exit(f"'{text}' isn't on the screen: {[t[0] for t in self.texts()]}")
        self.need(text)
        all_ = self.texts()
        hits = [t for t in all_ if t[0] == text] or [t for t in all_ if text in t[0]]
        if beside:
            rows = [t for t in all_ if t[0] == beside] or [t for t in all_ if beside in t[0]]
            if not rows:
                sys.exit(f"'{beside}' isn't on the screen")
            y = rows[0][2]
            hits = sorted(hits, key=lambda t: (abs(t[2] - y) > 24, t[1] < rows[0][1], abs(t[2] - y)))
        _, x, y, w, h = hits[-1 if last else 0]
        self.do(f"{verb} {x + w / 2} {y + h / 2}")

    def shot(self, name):
        if self.shots:
            for w, h in SIZES:
                self.do(f"size {w} {h}")
                time.sleep(0.12)
                self.do(f"shot {self.shots}/{name}-{w}.png")
            self.do("size 1080 680")
            time.sleep(0.12)
            self.taken += 1

    def copied(self):
        return json.loads(self.do("clipboard")) or ""

    def opened(self):
        return json.loads(self.do("opened"))

    def section(self, name):
        self.do(f'click "{name}"')


def docker(*args, stdin=None):
    r = subprocess.run(["docker", *args], capture_output=True, text=True, input=stdin)
    return r.stdout.strip()


def inspect(name):
    out = docker("inspect", name)
    return (json.loads(out) or [{}])[0] if out else {}


def names(kind):
    args = {"containers": ["ps", "-a", "--format", "{{.Names}}"], "images": ["images", "--format", "{{.Repository}}:{{.Tag}}"], "volumes": ["volume", "ls", "-q"]}[kind]
    return docker(*args).split()


def files(volume, what):
    """Every file in a volume, as `stat` tells it."""
    return docker("run", "--rm", "-v", f"{volume}:/v:ro", SMALL, "sh", "-c", f"cd /v && find . -exec stat -c '{what}' {{}} + | sort")


def disk():
    """What the VM's disk takes on the Mac."""
    return os.stat(f"{HOME}/data.img").st_blocks * 512


def pull(app):
    docker("rmi", "busybox:1.37")
    app.section("Images")
    app.click("[New]")
    app.shot("images-new-menu")
    app.click("Pull an image…")
    app.need("Processor")
    app.click("Pull", last=True)
    app.do("type busybox:")
    app.do("key enter")
    check("a name that can't be is refused before anything is asked", app.until("A tag has only"))
    app.shot("pull-sheet-wrong")
    app.do("key cmd-a")
    app.do("type docker pull busybox:1.37")
    app.shot("pull-sheet")
    app.do("key enter")
    check("a small image is pulled", app.until(lambda: "busybox:1.37" in names("images"), 40), names("images"))
    check("and selected in the list", app.until("Layers ·", 15))

    # A big one, stopped half way.
    start_pull(app, "rust:1.91")
    check("a pull says how far it is", app.until("MB/s", 40))
    app.shot("pull-running")
    app.section("Containers")
    time.sleep(0.5)
    check("leaving the screen doesn't stop it", app.has("Pulling rust:1.91"))
    app.click("Pulling rust:1.91")
    app.need("Running work")
    app.shot("work-list")
    app.click("[Cancel]")
    check("it can be canceled", app.until("Canceled"))
    app.do("key escape")
    app.do("click 900 300")
    time.sleep(1.5)
    before = disk()
    time.sleep(2)
    check("and Docker stops downloading", disk() - before < 2_000_000 and "rust:1.91" not in names("images"), disk() - before)

    start_pull(app, "nginx:no-such-tag")
    check("a missing tag is named", app.until("nginx has no tag “no-such-tag”", 20))
    app.shot("pull-no-tag")
    app.click("See its tags")
    check("with a way to its tags", app.opened() == ["https://hub.docker.com/_/nginx/tags"])
    start_pull(app, "firdock-no-such-image")
    check("a missing image is named", app.until("There's no firdock-no-such-image on Docker Hub", 20))
    app.shot("pull-no-image")
    start_pull(app, "no-such-registry.example/app")
    check("so is a registry that can't be reached", app.until("Can't reach no-such-registry.example", 20))
    for name in ("nginx", "firdock-no-such-image", "no-such-registry.example/app"):
        app.click("[Take off the list]", beside="Not pulled")


def start_pull(app, name):
    app.section("Images")
    app.click("[New]")
    app.click("Pull an image…")
    app.need("Processor")
    app.do(f"type {name}")
    app.do("key enter")


def run(app):
    app.section("Containers")
    app.click("[New]")
    app.click("Run an image…")
    app.need("Add a port")
    app.shot("run-empty")
    app.do("type postgres:16-alpine")
    app.need("POSTGRES_PASSWORD")
    app.click("Run", last=True)
    check("a variable the image needs is asked for", app.until("The image doesn't start without POSTGRES_PASSWORD."))
    app.shot("run-needs")
    app.do("key escape")

    app.section("Images")
    app.click("[Run]", beside="nginx")
    app.need("nginx.firdock.local")
    fields = [t for t in app.texts() if t[0] == "nginx"]
    app.do(f"click {fields[-1][1] + 60} {fields[-1][2] + 10}")
    app.do("key cmd-a")
    app.do("type t-web")
    app.click("Add a variable")
    app.do("type MODE")
    app.do("key tab")
    app.do("type a b")
    app.click("Unless stopped")
    app.shot("run-sheet")
    app.do("size 1600 1000")
    time.sleep(0.2)
    app.click("[Copy]", beside="docker run -d")
    command = app.copied()
    app.do("size 1080 680")
    app.do("key enter")
    check("an image runs", app.until(lambda: inspect("t-web").get("State", {}).get("Running"), 15), names("containers"))
    c = inspect("t-web")
    port = next(iter(c.get("HostConfig", {}).get("PortBindings", {}).get("80/tcp") or [{}])).get("HostPort")
    check("with a free port, the variable and the restart policy", port and "MODE=a b" in c["Config"]["Env"] and c["HostConfig"]["RestartPolicy"]["Name"] == "unless-stopped", (port, c.get("Config", {}).get("Env")))
    served = lambda: "nginx" in subprocess.run(["curl", "-s", "-m", "5", f"http://localhost:{port}"], capture_output=True, text=True).stdout
    check("and answers on the Mac", app.until(served))
    # The command that was offered makes the same container.
    text = command.replace("\\\n", " ").replace("t-web", "t-same").replace("docker run -d", "docker create")
    subprocess.run(text, shell=True, capture_output=True)
    same = inspect("t-same")
    alike = same and sorted(same["Config"]["Env"]) == sorted(c["Config"]["Env"]) and all(same["Config"][k] == c["Config"][k] for k in ("Cmd", "Image")) and same["HostConfig"]["PortBindings"] == c["HostConfig"]["PortBindings"] and same["HostConfig"]["RestartPolicy"] == c["HostConfig"]["RestartPolicy"]
    check("the docker run command it shows does the same", bool(alike), command)
    docker("rm", "t-same")

    app.section("Images")
    app.click("[Run]", beside="nginx")
    app.need("nginx.firdock.local")
    fields = [t for t in app.texts() if t[0] == "nginx"]
    app.do(f"click {fields[-1][1] + 60} {fields[-1][2] + 10}")
    app.do("key cmd-a")
    app.do("type t-web")
    check("a name that's taken is said while typing", app.until("There's already a container called t-web."))
    app.do("key cmd-a")
    app.do("type t-two")
    shown = [t for t in app.texts() if t[0].isdigit() and t[0] != "80" and t[2] > 200]
    app.do(f"click {shown[0][1] + 5} {shown[0][2] + 10}")
    app.do("key cmd-a")
    app.do(f"type {port}")
    check("so is a port that's taken, and by what", app.until(f"t-web already uses port {port}."))
    app.shot("run-port-taken")
    app.do("key escape")


def compose(app, tmp):
    folder = tmp / "t-shop"
    folder.mkdir()
    port = free_port()
    # A volume without a name, and someone's own that the project uses under its name. Compose's `down --volumes`
    # deletes the first, before version 5 the second too, and says so only afterwards.
    docker("volume", "create", "t-mine")
    text = (
        f"services:\n  web:\n    image: nginx:alpine\n    ports: ['{port}:80']\n  worker:\n    image: {SMALL}\n"
        "    command: ['sh', '-c', 'trap exit TERM; while true; do echo tick; sleep 1 & wait; done']\n    volumes: ['data:/data', 'mine:/mine', '/unnamed']\n"
        "volumes:\n  data:\n  mine:\n    name: t-mine\n"
    )
    (folder / "compose.yaml").write_text(text)
    bad = tmp / "bad.yaml"
    bad.write_text("services:\n  a:\n    imag: x\n")
    app.section("Containers")
    app.do(f"pick {bad}")
    app.click("[New]")
    app.shot("containers-new-menu")
    app.click("Open a Compose file…")
    check("a file that isn't right says so", app.until("bad.yaml isn't a Compose file that works", 15))
    app.do(f"pick {folder / 'compose.yaml'}")
    app.click("[New]")
    app.click("Open a Compose file…")
    check("a Compose file opens as a project with its services", app.until("Bring up", 15) and app.until("worker", 10))
    app.shot("project-down")
    app.click("Bring up", exact=True)
    up = lambda: len(docker("ps", "-q", "--filter", "label=com.docker.compose.project=t-shop").split()) == 2
    check("it comes up", app.until(up, 40), names("containers"))
    served = lambda: "nginx" in subprocess.run(["curl", "-s", "-m", "2", f"http://localhost:{port}"], capture_output=True, text=True).stdout
    check("and answers", app.until(served, 10))
    app.until("2 of 2 running")
    app.shot("project-services")
    app.click("Logs")
    check("its logs are one", app.until("tick", 10) and app.until("nginx", 10))
    app.shot("project-logs")
    # More of one than the file says, which Compose would delete again without a word.
    subprocess.run(["docker", "compose", "-f", folder / "compose.yaml", "up", "-d", "--no-recreate", "--scale", "worker=3"], capture_output=True)
    on = lambda: sorted(docker("ps", "--format", "{{.Names}}", "--filter", "label=com.docker.compose.project=t-shop").split())
    app.until("4 of 4 running")
    app.click("Filter")
    app.do("type worker")
    app.do("key down")
    app.do("key cmd-a")
    app.need("3 containers picked")
    app.shot("picked-by-filter")
    app.click("Stop", exact=True)
    check("what the filter hides isn't stopped with the others", app.until(lambda: len(on()) < 4, 15) and app.until(lambda: len(on()) == 1, 15) and on() == ["t-shop-web-1"], on())
    app.do("key escape")
    app.click("[Clear]")
    app.click("[Stop all]", beside="t-shop")
    check("it stops", app.until(lambda: not on(), 30))
    # The file has changed meanwhile. Starting may not make the containers again, which would delete these ones.
    ids = lambda: set(docker("ps", "-aq", "--no-trunc", "--filter", "label=com.docker.compose.project=t-shop").split())
    was = ids()
    (folder / "compose.yaml").write_text(text.replace("    ports:", "    environment: {NEW: '1'}\n    ports:"))
    app.click("t-shop")
    app.until("0 of 4 running")
    app.click("Start", exact=True)
    check("and starts again, with the same containers", app.until(lambda: len(on()) == 4, 30) and ids() == was, (names("containers"), ids() == was))

    app.click("[More]")
    app.shot("project-menu")
    app.click("Open its folder")
    check("its folder opens", app.opened()[-1:] == [str(folder)])
    app.click("[More]")
    app.click("Take down…")
    app.need("Take t-shop down?")
    volume_shown = app.has("t-shop_data")
    app.shot("project-ask-down")
    app.click("Take down", last=True)
    gone = lambda: not docker("ps", "-aq", "--filter", "label=com.docker.compose.project=t-shop")
    check("it goes down, and its volume stays", app.until(gone, 40) and "t-shop_data" in names("volumes") and volume_shown)
    check("the project is still there to bring up", app.until("Bring up", 10))
    app.until(lambda: not app.has("Taking t-shop down"), 10)
    app.click("Bring up", exact=True)
    check("and comes up again", app.until(up, 40))
    app.until("2 of 2 running")
    app.until(lambda: not app.has("Bringing t-shop up"), 10)
    app.click("[More]")
    app.click("Take down…")
    app.click("Delete its volume too")
    check("deleting its data is a choice of its own", app.until("Their data can't be brought back."))
    shown = {t[0].split(" (")[0] for t in app.texts() if t[0].startswith("t-shop_")}
    app.shot("project-ask-down-volumes")
    before = set(names("volumes"))
    app.click("Take down and delete data")
    app.until(lambda: gone() and "t-shop_data" not in names("volumes"), 40)
    time.sleep(1)
    lost = before - set(names("volumes"))
    check("then exactly the volumes that were named are deleted", lost == shown == {"t-shop_data"}, (lost, shown))
    check("and not someone's own, nor one without a name", "t-mine" in names("volumes") and any(len(v) == 64 for v in names("volumes")), names("volumes"))
    docker("volume", "rm", "t-mine")


def update(app, name):
    """Asks for the newest image for a container that was just made, and says yes."""
    app.until(name)
    # Until its page is about this one, and not one that had the name before.
    time.sleep(1.5)
    app.click(name)
    app.click("[More]")
    app.click("Update to the newest image…")
    app.need(f"Update {name}?")
    app.click("Update", last=True)


def container(app):
    docker("pull", "-q", "busybox:1.37")
    # nginx under an older name for its image, so there's a newer one to update to.
    docker("run", "-d", "--name", "t-old", "--label", "team=blue", "-e", "KEEP=me", "-e", "MY_TOKEN=hush", "-v", "t-keep:/data", "--health-cmd", "echo looked; exit 1", "--health-interval", "1s", "--health-retries", "1", SMALL, "sleep", "100000")
    docker("run", "--name", "t-crash", SMALL, "sh", "-c", "exit 137")
    docker("run", "-d", "--name", "t-stubborn", SMALL, "sh", "-c", "trap '' TERM; while true; do sleep 1; done")
    app.section("Containers")
    app.click("t-crash")
    app.click("Info")
    check("an exit code is explained", app.until("Exit code") and app.until("It was killed."))
    app.shot("container-exited")
    app.click("t-old")
    app.until("Starts again")
    app.until(lambda: inspect("t-old")["State"].get("Health", {}).get("Status") == "unhealthy", 15)
    # The notice about it takes room at the bottom, and what the check said is somewhere below the graphs.
    app.until("Fails its health check", 15)
    said = lambda: any(t[0].strip() == "looked" for t in app.texts())
    for _ in range(20):
        if app.until(said, 0.3):
            break
        app.do("scroll 800 500 -120")
    check("a failing health check shows what it said", app.has("Unhealthy") and said(), [t[0] for t in app.texts()][-30:])
    app.shot("container-details")
    check("a password is hidden", not app.has("hush"))
    app.click("JSON")
    field = next(t for t in app.texts() if t[0] == "Search")
    app.do(f"click {field[1] + 4} {field[2] + 8}")
    app.do("type maskedpaths")
    check("Docker's own answer can be searched", app.until("1 of 1"))
    app.shot("container-json")
    app.do("key escape")
    app.click("Details")

    app.click("[More]")
    app.shot("container-menu")
    app.click("Copy as docker run")
    app.until("Copied the docker run command")
    command = app.copied()
    text = command.replace("\\\n", " ").replace("t-old", "t-same").replace("docker run -d", "docker create")
    made = subprocess.run(text, shell=True, capture_output=True, text=True)
    a, b = inspect("t-old"), inspect("t-same")
    # Docker doesn't keep the order of the variables.
    alike = b and sorted(a["Config"]["Env"]) == sorted(b["Config"]["Env"]) and all(a["Config"][k] == b["Config"][k] for k in ("Cmd", "Labels", "Healthcheck", "Image")) and a["HostConfig"]["Binds"] == b["HostConfig"]["Binds"]
    check("copied as docker run, it makes the same container", bool(alike), [(a["Config"][k], b.get("Config", {}).get(k)) for k in ("Env", "Cmd", "Labels", "Healthcheck", "Image")] + [made.stderr])
    docker("rm", "t-same")

    app.click("[More]")
    app.click("Rename…")
    app.need("Rename t-old")
    app.do("type t-crash")
    check("a name that's taken is refused", app.until("There's already a container called t-crash."))
    app.shot("rename")
    app.do("key cmd-a")
    app.do("type t-new")
    app.do("key enter")
    check("a container is renamed", app.until(lambda: "t-new" in names("containers")))

    app.click("[More]")
    app.click("Pause")
    check("paused", app.until(lambda: inspect("t-new")["State"]["Paused"]))
    app.until("Paused")
    app.click("[More]")
    app.click("Go on")
    check("and going on", app.until(lambda: not inspect("t-new")["State"]["Paused"]))

    # The image's name leads to another image now, as after a new version came out.
    docker("exec", "t-new", "sh", "-c", "echo data > /data/f")
    docker("tag", "busybox:1.37", SMALL)
    check("a newer image is noticed", app.until("There's a newer version of its image on this Mac", 10))
    app.shot("container-newer")
    docker("rmi", SMALL)
    old = inspect("t-new")["Id"]
    app.click("[More]")
    app.click("Update to the newest image…")
    app.need("Update t-new?")
    app.shot("update-ask")
    app.click("Update", last=True)
    check("the newest image is fetched, and here it's the one it has", app.until("already runs the newest", 40), [t[0] for t in app.texts()][-3:])
    check("so nothing was touched", inspect("t-new")["Id"] == old)
    # Now really: the container is made from another image than the name leads to.
    docker("rm", "-f", "t-new")
    docker("tag", "busybox:1.37", SMALL)
    docker("run", "-d", "--name", "t-new", "--label", "team=blue", "-e", "KEEP=me", "-v", "t-keep:/data", "-v", "/anon", "--mount", "type=volume,target=/db", SMALL, "sleep", "100000")
    docker("exec", "t-new", "sh", "-c", "echo here > /anon/f; echo there > /db/f")
    was = inspect("t-new")
    # The one before had the same name, so its row looks the same until the list is fresh.
    time.sleep(1.5)
    app.click("t-new")
    app.until("Running")
    app.click("[More]")
    app.click("Update to the newest image…")
    app.need("Update t-new?")
    app.click("Update", last=True)
    done = lambda: (lambda c: c.get("Id") not in (None, was["Id"]) and c["State"]["Running"] and "t-new-before-update" not in names("containers"))(inspect("t-new"))
    check("it's made again from the newer one", app.until(done, 60), names("containers"))
    now = inspect("t-new")
    kept = docker("exec", "t-new", "cat", "/data/f", "/anon/f", "/db/f").split()
    check("with its settings and all its volumes", now["Image"] != was["Image"] and "KEEP=me" in now["Config"]["Env"] and now["Config"]["Labels"].get("team") == "blue" and kept == ["data", "here", "there"], kept)
    # One for Intel processors stays one.
    docker("pull", "-q", "--platform", "linux/amd64", "busybox:1.37")
    docker("tag", "busybox:1.37", SMALL)
    docker("run", "-d", "--platform", "linux/amd64", "--name", "t-intel", SMALL, "sleep", "100000")
    was = inspect("t-intel")
    update(app, "t-intel")
    check("one for Intel is made again for Intel", app.until(lambda: inspect("t-intel").get("Id") not in (None, was["Id"]) and "t-intel-before-update" not in names("containers"), 60) and docker("exec", "t-intel", "uname", "-m") == "x86_64", docker("exec", "t-intel", "uname", "-m"))
    docker("rm", "-f", "t-intel")

    # The newest version ends after a moment, but its restart policy starts it again, so it runs when it's looked at.
    docker("pull", "-q", "busybox:1.37")
    docker("tag", "busybox:1.37", SMALL)
    docker("run", "-d", "--name", "t-loop", "--restart", "always", SMALL, "sh", "-c", "if [ -e /etc/alpine-release ]; then sleep 1.5; exit 1; fi; sleep 100000")
    was = inspect("t-loop")["Id"]
    update(app, "t-loop")
    check("an update that keeps crashing is undone", app.until("Couldn't make t-loop again", 60) and inspect("t-loop").get("Id") == was and inspect("t-loop")["State"]["Running"], names("containers"))
    docker("rm", "-f", "t-loop")

    # Canceled while it's being stopped, which Docker goes on with.
    docker("tag", "busybox:1.37", SMALL)
    docker("run", "-d", "--name", "t-slow", "--stop-timeout", "4", SMALL, "sh", "-c", "trap '' TERM; while true; do sleep 1; done")
    was = inspect("t-slow")
    update(app, "t-slow")
    app.need("Stopping t-slow", 40)
    app.click("Updating t-slow")
    app.need("Running work")
    app.click("[Cancel]")
    began = time.time()

    def again():
        c = inspect("t-slow")
        # Docker had stopped it and it was started again, or it never came to that. After ten seconds it won't any more.
        return c["Id"] == was["Id"] and c["State"]["Running"] and (c["State"]["StartedAt"] != was["State"]["StartedAt"] or time.time() - began > 10)

    check("one that's canceled while the container stops leaves it running", app.until(again, 20), inspect("t-slow").get("State"))
    app.do("click 900 300")
    docker("rm", "-f", "t-slow")
    docker("pull", "-q", SMALL)

    # The newest version hasn't got the program that this one runs. The old one has to come back as it was.
    docker("tag", "nginx:alpine", SMALL)
    docker("run", "-d", "--name", "t-back", SMALL, "nginx", "-g", "daemon off;")
    docker("exec", "t-back", "sh", "-c", "echo mine > /kept")
    was = inspect("t-back")["Id"]
    app.until("t-back")
    time.sleep(1)
    app.click("t-back")
    app.click("[More]")
    app.click("Update to the newest image…")
    app.need("Update t-back?")
    app.click("Update", last=True)
    check("an update that doesn't start is undone", app.until("Couldn't make t-back again", 60))
    app.shot("update-undone")
    now = inspect("t-back")
    check("and the old container runs again, with its own files", now.get("Id") == was and now["State"]["Running"] and docker("exec", "t-back", "cat", "/kept") == "mine" and not [n for n in names("containers") if "before-update" in n], names("containers"))
    app.section("Containers")
    # The list may move just when it's clicked, so this looks at what is open then.
    app.until(lambda: app.click("t-stubborn") or app.until(lambda: any(t[0] == "t-stubborn" and t[1] > 500 and t[2] < 60 for t in app.texts()), 1))
    app.click("[Stop]", beside="t-stubborn")
    check("a container that won't stop is noticed", app.until("isn't stopping", 8))
    app.shot("container-hangs")
    begin = time.time()
    app.click("Kill now")
    check("and can be killed at once", app.until(lambda: not inspect("t-stubborn")["State"]["Running"], 5), time.time() - begin)

    app.click("t-stubborn")
    app.click("[More]")
    app.click("Delete…")
    app.need("Delete t-stubborn?")
    app.shot("container-ask-delete")
    app.click("Delete", last=True)
    check("a container is deleted, and only that one", app.until(lambda: "t-stubborn" not in names("containers")) and "t-crash" in names("containers"))
    docker("rm", "-f", "t-back", "t-new", "t-crash")
    docker("volume", "rm", "t-keep")


def volume(app, tmp):
    app.section("Volumes")
    app.click("[New]")
    app.shot("volumes-new-menu")
    app.click("New volume…")
    app.need("Create")
    app.do("type t-vol")
    app.shot("volume-new")
    app.do("key enter")
    check("a volume is created", app.until(lambda: "t-vol" in names("volumes")))
    docker("run", "--rm", "-v", "t-vol:/v", SMALL, "sh", "-c", "chown 70:71 /v; echo one > /v/one.txt; ln /v/one.txt /v/two.txt; mkdir /v/dir; ln -s ../one.txt /v/dir/link")
    a, b = tmp / "in a.txt", tmp / "in-folder"
    a.write_text("from the mac")
    b.mkdir()
    (b / "x.sh").write_text("#!/bin/sh\n")
    (b / "x.sh").chmod(0o755)
    app.until("t-vol")
    app.click("t-vol")
    app.do(f"pick {a}|{b}")
    app.click("[More]")
    app.shot("volume-menu")
    app.click("Copy files in…")
    look = lambda: files("t-vol", "%n %u:%g %a")
    check("files and folders of the Mac are copied in", app.until(lambda: "in-folder/x.sh" in look(), 15), look())
    check("they belong to whoever has the folder", "./in a.txt 70:71 644" in look() and "./in-folder/x.sh 70:71 755" in look() and "._" not in look(), look())
    app.click("Files")
    check("and show up in the list", app.until("in a.txt"))
    app.shot("volume-files")
    a.write_text("changed")
    app.do(f"pick {a}")
    app.click("[More]")
    app.click("Copy files in…")
    check("replacing a file is asked about", app.until("Replace in a.txt?"))
    app.shot("volume-ask-replace")
    app.click("Cancel")
    check("and not done without a yes", docker("run", "--rm", "-v", "t-vol:/v:ro", SMALL, "cat", "/v/in a.txt") == "from the mac")

    tar = tmp / "vol.tar"
    app.do(f"pick {tar}")
    app.click("[More]")
    app.click("Export as a tar…")
    check("it's exported", app.until(tar.exists, 15) and "one.txt" in subprocess.run(["tar", "-tf", tar], capture_output=True, text=True).stdout)
    app.click("[More]")
    app.click("Clone…")
    app.need("Clone t-vol")
    app.shot("volume-clone")
    app.do("key enter")
    check("cloned", app.until(lambda: "t-vol-copy" in names("volumes"), 15))
    app.until("Cloned t-vol", 15)
    app.do(f"pick {tar}")
    app.click("[New]")
    app.click("New volume from a tar…")
    app.need("Unpacks vol.tar")
    app.do("key cmd-a")
    app.do("type t-imported")
    app.shot("volume-import")
    app.do("key enter")
    check("and imported", app.until("Imported t-imported", 15) and "t-imported" in names("volumes"))
    states = [files(v, "%n %u:%g %a %h %s %F %N") for v in ("t-vol", "t-vol-copy", "t-imported")]
    check("both have the same files, owners, rights and links", "./dir/link" in states[0] and "./two.txt 0:0 644 2" in states[0] and states[0] == states[1] == states[2], states)
    broken = tmp / "broken.tar"
    broken.write_bytes(tar.read_bytes()[:700] + b"nonsense" * 200)
    app.do(f"pick {broken}")
    app.click("[New]")
    app.click("New volume from a tar…")
    app.need("Unpacks broken.tar")
    app.do("key enter")
    check("a damaged tar leaves no volume behind", app.until("Couldn't import broken.tar", 15) and "broken" not in names("volumes"), names("volumes"))
    check("and no helper", not docker("ps", "-aq", "--filter", "label=dev.firdock.helper") and not any("firdock-helper" in i for i in names("images")))

    app.click("t-vol-copy")
    app.click("[More]")
    app.click("Delete…")
    # So the row is on the screen however many volumes there are.
    app.do("size 1600 1000")
    app.need("Delete t-vol-copy?")
    app.shot("volume-ask-delete")
    app.click("Delete", last=True)
    check("a volume is deleted, and only that one", app.until(lambda: "t-vol-copy" not in names("volumes")) and "t-vol" in names("volumes"))
    docker("volume", "rm", "t-vol", "t-imported")


def image(app, tmp):
    docker("pull", "-q", "busybox:1.37")
    docker("tag", "busybox:1.37", "t-img:1")
    docker("tag", "busybox:1.37", "t-img:2")
    app.section("Images")
    app.click("nginx")
    check("an image shows its layers", app.until("Layers ·"))
    app.shot("image")
    app.click("[More]")
    app.shot("image-menu")
    tar = tmp / "nginx.tar"
    app.do(f"pick {tar}")
    app.click("Export as a tar…")
    check("an image is exported", app.until("Exported nginx:alpine", 30) and tar.exists())
    docker("rmi", "nginx:alpine")
    app.until("nginx", gone=True)
    app.do(f"pick {tar}")
    app.click("[New]")
    app.click("Import from a tar…")
    check("and imported again", app.until(lambda: "nginx:alpine" in names("images"), 30), names("images"))
    wrong = tmp / "x.tar"
    subprocess.run(["tar", "-cf", wrong, "-C", tmp, "bad.yaml"] if (tmp / "bad.yaml").exists() else ["tar", "-cf", wrong, "-T", "/dev/null"])
    app.do(f"pick {wrong}")
    app.click("[New]")
    app.click("Import from a tar…")
    check("a tar without an image says so", app.until("Couldn't import x.tar", 15))
    docker("rmi", "busybox:1.37")
    app.until("t-img")
    app.click("t-img")
    app.click("[More]")
    app.click("Delete…")
    app.need("under all its names?")
    app.shot("image-ask-delete")
    app.click("Delete", last=True)
    check("an image goes with all its names", app.until(lambda: not any("t-img" in i for i in names("images"))), names("images"))


def clean(app, tmp):
    build = tmp / "build"
    build.mkdir()
    for n in (1, 2):
        (build / "Dockerfile").write_text(f"FROM {SMALL}\nRUN dd if=/dev/urandom of=/base bs=1M count=30\nRUN echo {n} > /n; dd if=/dev/urandom of=/own bs=1M count=20\n")
        docker("build", "-q", "-t", "t-built", str(build))
    docker("run", "--name", "t-done", SMALL, "sh", "-c", "dd if=/dev/urandom of=/f bs=1M count=20")
    docker("run", "--name", "t-kept", SMALL, "true")
    docker("run", "-d", "--name", "t-up", SMALL, "sleep", "100000")
    docker("run", "--rm", "-v", "t-data:/v", SMALL, "sh", "-c", "dd if=/dev/urandom of=/v/f bs=1M count=20")
    before = {k: set(names(k)) for k in ("containers", "images", "volumes")}
    app.section("Clean up")
    app.need("What can go", 20)
    app.until("Frees about", 20)
    picked = [t[0] for t in app.texts() if t[0].startswith("Frees about")]
    check("volumes and containers aren't picked beforehand", picked and "volume" not in picked[0] and "container" not in picked[0], picked)
    app.shot("clean")
    app.click("Stopped containers")
    app.need("t-done")
    app.click("t-done")
    app.shot("clean-containers")
    promised = next(t[0] for t in app.texts() if t[0].startswith("Frees about"))
    # An error message lies in the corner where the button is, and may not take its clicks.
    wrong = tmp / "wrong.tar"
    subprocess.run(["tar", "-cf", wrong, "-T", "/dev/null"])
    app.section("Images")
    app.do(f"pick {wrong}")
    app.click("[New]")
    app.click("Import from a tar…")
    app.need("Couldn't import wrong.tar", 15)
    app.section("Clean up")
    app.need("Frees about", 20)
    app.click("Clean up…")
    check("an error message doesn't lie over the button", app.has("Couldn't import wrong.tar") and app.until("Delete this and free"))
    app.need("Delete this and free")
    # What's written after the question's title is in it. What comes before lies behind it.
    asked = [t[0] for t in app.texts()]
    asked = asked[next(i for i, t in enumerate(asked) if t.startswith("Delete this and free")) :]
    check("what goes is named", "t-done" in asked and "The build cache" in asked and "t-kept" not in asked, asked)
    there = lambda: {k: set(docker(*a).split()) for k, a in {"containers": ["ps", "-a", "--format", "{{.Names}}"], "images": ["images", "-aq"], "volumes": ["volume", "ls", "-q"]}.items()}
    had = there()
    app.shot("clean-ask")
    full = disk()
    app.click("Delete", last=True)
    app.until("Cleaning", 1)
    said = app.until("Your Mac got", 40)
    back = full - disk()
    app.shot("clean-done")
    words = next((t[0] for t in app.texts() if "Your Mac got" in t[0]), "")
    check("the Mac gets the space back", said and back > 60_000_000, (words, back))
    # "1.4 GB" is anything from 1.35 to 1.45.
    check("as much as it says", abs(megabytes(words) - back / 1e6) <= 12 + (50 if "GB" in words else 0), (words, back))
    # Docker's figures leave out what still waits to be collected, so it can only promise about as much.
    check("and about as much as it promised", abs(megabytes(promised) - back / 1e6) <= back / 1e6 * 0.25, (promised, back))
    after = {k: set(names(k)) for k in before}
    has = there()
    gone = {k: had[k] - has[k] for k in had}
    named = set(asked)
    check("exactly what was named is gone, and nothing else", gone["containers"] == {"t-done"} and not gone["volumes"] and gone["images"] <= named and before["images"] - after["images"] <= {"<none>:<none>"}, (gone, asked))
    check("the build cache is empty", "0B" in docker("system", "df", "--format", "{{.Type}} {{.Size}}").split("Build Cache")[1])

    app.do("size 1600 1000")
    app.click("Volumes nobody uses")
    app.click("t-data")
    app.click("Clean up…")
    check("deleting data says so", app.until("Data in volumes can't be brought back."))
    app.shot("clean-ask-volume")
    had = there()
    app.click("Delete", last=True)
    app.until(lambda: "t-data" not in names("volumes"), 20)
    has = there()
    check("only the volume that was picked goes", {k: had[k] - has[k] for k in had} == {"containers": set(), "images": set(), "volumes": {"t-data"}}, (had, has))


def leave(app, process):
    """⌘Q while a volume is being cloned and a container updated."""
    app.do("size 1600 1000")
    docker("run", "--rm", "-v", "t-big:/v", SMALL, "dd", "if=/dev/zero", "of=/v/f", "bs=1M", "count=1500")
    docker("pull", "-q", "busybox:1.37")
    docker("tag", "busybox:1.37", SMALL)
    docker("run", "-d", "--name", "t-slow", "--stop-timeout", "6", SMALL, "sh", "-c", "trap '' TERM; while true; do sleep 1; done")
    was = inspect("t-slow")["Id"]
    app.section("Containers")
    update(app, "t-slow")
    app.need("Stopping t-slow", 40)
    app.section("Volumes")
    app.click("t-big")
    app.click("[More]")
    app.click("Clone…")
    app.need("Clone t-big")
    app.do("key enter")
    app.until(lambda: "t-big-copy" in names("volumes"))
    app.do("key cmd-q")
    app.need("Stop and quit")
    asked = [t[0] for t in app.texts()]
    asked = asked[next(i for i, t in enumerate(asked) if t.startswith("Quit ") and t.endswith(" now?")) :]
    check("quitting asks first, and names what runs", "Updating t-slow" in asked and any("t-big" in t for t in asked) and process.poll() is None, asked)
    app.shot("quit")
    app.click("Stop and quit")
    began = time.time()
    while process.poll() is None and time.time() < began + 30 * float(os.environ.get("PATIENCE", 1)):
        time.sleep(0.1)
    now = inspect("t-slow")
    check("then the app quits", process.poll() is not None, f"not after {time.time() - began:.0f} s, on the screen: {[t[0] for t in app.texts()] if process.poll() is None else ''}")
    check("the half copied volume is gone", "t-big-copy" not in names("volumes") and "t-big" in names("volumes"), names("volumes"))
    check("and the container runs again under its own name", now.get("Id") == was and now["State"]["Running"], names("containers"))
    docker("rm", "-f", "t-slow")
    docker("volume", "rm", "t-big")
    docker("pull", "-q", SMALL)


def megabytes(text):
    m = re.search(r"([\d.]+) (KB|MB|GB)", text)
    return float(m[1]) * {"KB": 0.001, "MB": 1, "GB": 1000}[m[2]] if m else 0


def free_port():
    import socket

    with socket.socket() as s:
        s.bind(("", 0))
        return s.getsockname()[1]


def main():
    global HOME
    args = sys.argv[1:]
    shots = None
    if "--shots" in args:
        i = args.index("--shots")
        shots = str(Path(args[i + 1]).resolve())
        Path(shots).mkdir(parents=True, exist_ok=True)
        del args[i : i + 2]
    HOME = os.environ.get("FIRDOCK_HOME", "")
    if not HOME or Path(HOME).resolve() in [Path.home() / ".firdock", Path.home() / ".firdock-dev"]:
        sys.exit("Set FIRDOCK_HOME to the folder of a test engine. " + __doc__)
    tmp = Path(tempfile.mkdtemp(prefix="firdock-ui-"))
    # No context, no saved logins and no keychain: only this engine.
    for v in ("DOCKER_CONTEXT", "DOCKER_TLS_VERIFY", "DOCKER_CERT_PATH"):
        os.environ.pop(v, None)
    config = tmp / "docker"
    (config / "cli-plugins").mkdir(parents=True)
    own = Path(os.environ.get("DOCKER_CONFIG", Path.home() / ".docker")) / "cli-plugins"
    for p in own.glob("docker-*") if own.is_dir() else []:
        (config / "cli-plugins" / p.name).symlink_to(p.resolve())
    os.environ.update(DOCKER_HOST=f"unix://{HOME}/run/docker.sock", BUILDX_BUILDER="default", DOCKER_CONFIG=str(config))
    if docker("ps", "-aq"):
        sys.exit("That engine has containers. This script deletes things, so it only takes an engine without any.")
    if not docker("version", "--format", "{{.Server.Version}}"):
        sys.exit(f"Docker doesn't answer at {HOME}/run/docker.sock. Start it with: FIRDOCK_HOME={HOME} firdock start")
    # Pulled even if they're there: a run that was broken off may have given their names to other images.
    for i in (SMALL, "nginx:alpine", "postgres:16-alpine"):
        docker("pull", "-q", i)

    binary = os.environ.get("APP", HERE.parent / "ui/target/debug/Firdock")
    log = open(tmp / "app.log", "w")
    process = subprocess.Popen([binary], env={**os.environ, "FIRDOCK_UI_DRIVE": str(tmp / "ui.sock")}, stdin=subprocess.DEVNULL, stdout=log, stderr=log)
    begin = time.time()
    try:
        app = Window(str(tmp / "ui.sock"), shots)
        app.need("Containers", 20)
        app.until("Connecting…", 10, gone=True)
        parts = {"pull": lambda: pull(app), "run": lambda: run(app), "compose": lambda: compose(app, tmp), "container": lambda: container(app), "volume": lambda: volume(app, tmp), "image": lambda: image(app, tmp), "clean": lambda: clean(app, tmp), "quit": lambda: leave(app, process)}
        for name in args or parts:
            print(name, flush=True)
            parts[name]()
            if process.poll() is not None:
                break
    finally:
        if "quit" not in (args or parts):
            check("the app is still running", process.poll() is None, (tmp / "app.log").read_text()[-600:])
        process.terminate()
        left = docker("ps", "-aq").split()
        if left:
            docker("rm", "-f", *left)
    print(f"\n{'All fine' if not failed else f'{len(failed)} failed: ' + ', '.join(failed)}, {time.time() - begin:.0f} s" + (f", {app.taken} screens at {len(SIZES)} sizes in {shots}" if shots else ""))
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
