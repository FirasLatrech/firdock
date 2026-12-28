"""The checks of e2e-ui.sh, which starts the app and makes the containers these look at."""
import json, os, re, socket, subprocess, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ui

app = ui.App(sys.argv[1])
passed = failed = 0
last = time.time()
PICTURES = os.environ.get("PICTURES")


def docker(*args):
    r = subprocess.run(["docker", *args], capture_output=True, text=True, errors="replace")
    return r.stdout + r.stderr


def do(*actions):
    for a in actions:
        try:
            app.do(a)
        except SystemExit as e:
            check(str(e), False)


def texts():
    return [t[0] for t in app.texts()]


def seen(text, whole=False):
    return any(t == text if whole else text in t for t in texts())


def until(what, seconds=10.0):
    """Waits for something to become true. The app draws by itself meanwhile, as a window on the screen would."""
    end = time.time() + seconds * ui.PATIENCE
    while time.time() < end:
        r = what()
        if r:
            return r
        time.sleep(0.05)
    return what()


def place(text, n=0, whole=True):
    hits = [t for t in app.texts() if (t[0] == text if whole else text in t[0])]
    return hits[n][1:] if len(hits) > n else None


def middle(text, n=0, whole=True):
    x, y, w, h = place(text, n, whole)
    return f"{x + w / 2:.0f} {y + h / 2:.0f}"


def copied():
    return json.loads(app.do("clipboard")) or ""


def check(name, ok, got=""):
    global passed, failed, last
    took, last = time.time() - last, time.time()
    if took > 5:
        name += f" ({took:.0f} s)"
    if ok:
        passed += 1
        print("ok  ", name)
    else:
        failed += 1
        print("FAIL", name, f"got: {str(got)[:300]!r}" if got != "" else "", "\n     on the screen:", " | ".join(texts())[:600])
    if PICTURES:
        os.makedirs(PICTURES, exist_ok=True)
        app.do(f"shot {PICTURES}/{passed + failed:02d}-{re.sub('[^a-z0-9]+', '-', name.lower())[:50]}.png")


def asks_nothing(seconds=2.5):
    """Whether the app leaves Docker alone for a while. Other work in the same VM is news, so it gets a few tries."""
    for _ in range(4):
        time.sleep(0.5)
        app.do("asked")
        time.sleep(seconds)
        asked = json.loads(app.do("asked"))
        if not asked:
            break
    return asked


def open_container(name):
    """By its full name, through the filter, wherever it is in the list."""
    do("key cmd-1", "key cmd-f")
    if not in_list_filter():
        do("key cmd-f")
    do("key cmd-a", f"type {name}")
    until(lambda: place(name) or place(name.removeprefix("e2e-ui-")))
    do("key enter")


def in_list_filter():
    # The field of the list is on the left, the one of the log on the right. What has the keyboard is found by typing.
    do("key cmd-a", "type zqz")
    p = place("zqz")
    do("key cmd-a", "key backspace")
    return p is not None and p[0] < 420


def expected(name):
    """What `docker logs` prints, as a terminal would show it."""
    r = subprocess.run(f"docker logs {name} 2>&1", shell=True, capture_output=True)
    text = re.sub(r"\x1b\[[0-9;]*m", "", r.stdout.decode()).replace("\r\n", "\n")
    return "\n".join(l.split("\r")[-1] for l in text.split("\n"))


def first_time():
    print("== lists and keys")
    check("the first key works, whatever the app is still doing", do("key cmd-2") is None and until(lambda: seen("Images", True) and seen("alpine", True)))
    do("key cmd-1")
    check("the containers are there", until(lambda: seen("e2e-ui-shop", True)) and seen("one", True) and seen("two", True))
    check("a container that failed says so in the list", until(lambda: seen("Failed with exit code 3")))
    do("key cmd-f", "type E2E-UI-WEB")
    check("the filter finds by name, in any case", until(lambda: seen("e2e-ui-web", True) and not seen("e2e-ui-shop", True)))
    do("key cmd-a", "type nothing-has-this-name")
    check("and says when there's nothing", until(lambda: seen("No matches")))
    do("key escape")
    check("Escape empties it", until(lambda: seen("e2e-ui-shop", True)))
    do("key escape", "key home", "key cmd-down", "key cmd-up")
    first = texts()
    do("key down", "key down")
    check("the arrows go through the list and open what they're on", until(lambda: texts() != first))
    do("type e2e-ui-li")
    check("letters typed in the list start the filter", until(lambda: seen("e2e-ui-live", True) and not seen("e2e-ui-web", True)))
    do("key escape")

    print("== logs")
    for name, how in [("e2e-ui-log", ""), ("e2e-ui-tty", ", with a terminal")]:
        open_container(name)
        until(lambda: seen("without a newline"))
        do("key enter", "key cmd-a", "key cmd-c")
        want, got = expected(name), copied()
        check(f"all of it is copied exactly as docker logs prints it{how}", got == want, f"{len(got)} letters instead of {len(want)}, different from {next((i for i, (a, b) in enumerate(zip(got, want)) if a != b), min(len(got), len(want)))}")
    open_container("e2e-ui-log")
    until(lambda: seen("without a newline"))
    do("key enter", "key home")
    check("terminal colors don't show as text", until(lambda: seen("red plain bold", True)))
    check("errors are counted and marked", seen("ERR", True) and seen("2", True) and seen("Errors", True))
    do("click Errors")
    check("only errors, with the stack trace that belongs to one", until(lambda: seen("ERROR no route", True) and seen("at somewhere", True) and not seen("first", True)))
    do('click "All"')
    until(lambda: seen("to stderr", True) or True)
    do("key enter", "key home", "key alt-cmd-down")
    x, y, w, h = until(lambda: place("first", whole=True)) or (600, 100, 30, 17)
    do(f"drag {x + 1:.0f} {y + 8:.0f} {x + w / 5 * 2.1:.0f} {y + 28:.0f}", "key cmd-c")
    check("text is selected over several lines", re.fullmatch(r"first\n\S\S ?", copied()), copied())
    do(f"double {x + 8:.0f} {y + 8:.0f}", "key cmd-c")
    check("a double click takes a word", copied() == "first", copied())
    do("key cmd-f")
    do("type BROKE")
    check("the log's filter", until(lambda: seen("1", True) and seen("of 11", True)))
    do("key escape")
    open_container("e2e-ui-many")
    check("a long log shows its end", until(lambda: seen("line 200000 of many")))
    do("key enter", "key cmd-up")
    check("scrolling to its beginning loads what came before", until(lambda: seen("20,000"), 15) or seen("200,000"))
    for _ in range(3):
        do("key cmd-up")
        time.sleep(1.0)
    check("back to the very first of 200,000 lines", until(lambda: seen("line 1 of many", True), 20))
    began = time.time()
    x, y = 900, 400
    for i in range(40):
        do(f"scroll {x} {y} {-4000 if i % 2 else -9000}")
    check("which scroll smoothly", time.time() - began < 6, f"{(time.time() - began) / 40 * 1000:.0f} ms for each step")
    check("and it doesn't follow then", seen("Jump to the latest"))
    do("click Jump to the latest")
    check("until told to", until(lambda: seen("line 200000 of many") and not seen("Jump to the latest")))
    open_container("e2e-ui-live")
    now = lambda: max([int(t.split()[1]) for t in texts() if re.fullmatch(r"tick \d+", t)] or [0])
    a = until(now)
    check("new lines show up by themselves", until(lambda: now() > a + 3), f"{a} to {now()}")
    do("key enter", "key pageup", "key pageup")
    if seen("Jump to the latest"):
        before = [t for t in texts() if t.startswith("tick")]
        time.sleep(1.2)
        check("scrolled up, what's read stays where it is", [t for t in texts() if t.startswith("tick")] == before)
    docker("stop", "-t", "0", "e2e-ui-live")
    until(lambda: not seen("Up "))
    docker("start", "e2e-ui-live")
    do("key end")
    check("the log goes on when the container starts again", until(lambda: seen("tick 1", True) or 0 < now() < 60, 15))
    open_container("e2e-ui-broken")
    check("a container that stopped with an error says so, and why", until(lambda: seen("Stopped with an error") and seen("exit code 3).") and seen("Start again")))
    do("key escape")
    check("Escape in the list shows everything again", until(lambda: place("e2e-ui-shop")))
    do("click e2e-ui-shop")
    check("a project shows the logs of all its containers", until(lambda: seen("from one", True) and seen("from two", True)))

    print("== terminal")
    open_container("e2e-ui-web")
    do("key cmd-t")
    check("a terminal opens with its shortcut", until(lambda: seen("#", True)))
    # BusyBox's shell throws away what comes while it's still setting up its line.
    time.sleep(0.3)
    do("type echo $((40+2))x", "key enter")
    check("and takes what's typed", until(lambda: seen("42x", True)))
    do("key ctrl-shift-tab", "key ctrl-tab", "type echo back$((1+1))", "key enter")
    check("also after a look at another tab", until(lambda: seen("back2", True)))
    do("type echo gone; echo $((50+5))y", "key cmd-backspace", "type echo $((60+6))z", "key enter")
    check("⌘⌫ there deletes the line, not the container", until(lambda: seen("66z", True)) and not seen("55y", True) and not seen("Delete e2e-ui-web?"))
    do("type sleep 500", "key enter")
    time.sleep(0.3)
    do("key cmd-.", "key shift-cmd-r", "type echo $((70+7))w", "key enter")
    check("⌘. interrupts what runs in it, and nothing stops the container", until(lambda: seen("77w", True)) and docker("ps", "--filter", "name=e2e-ui-web", "--format", "{{.Names}}").strip() == "e2e-ui-web")
    open_container("e2e-ui-noshell")
    check("a container without a shell is explained in a few words", until(lambda: seen("There's no shell in this container")) and max(len(t) for t in texts()) < 200)
    do("click Details")
    check("with what was really said on request", until(lambda: seen("sh") and seen("Close", True)))
    do("key escape")

    print("== keys while typing")
    open_container("e2e-ui-live")
    up = lambda: docker("inspect", "-f", "{{.State.Running}} {{.State.StartedAt}}", "e2e-ui-live")
    was = up()
    for tab, field in [("Logs", "Filter logs"), ("Info", "Search"), ("Info", "Filter")]:
        do(f"click {tab}")
        if field == "Filter":  # It still has the name in it.
            do("key cmd-f", "key cmd-a", "key backspace")
        until(lambda: place(field))
        do(f'click "{field}"', "type one two", "key alt-left", "key cmd-backspace")
        kept = until(lambda: seen("two", True) and not seen("one two", True))
        do("key cmd-right", "key cmd-backspace", "key cmd-backspace")
        check(f"⌘⌫ in “{field}” deletes what's before the cursor, and then nothing", kept and until(lambda: place(field)) and not seen("Delete e2e-ui-live?"))
        do("key cmd-.", "key shift-cmd-r", *(["key up", "key down"] if field != "Filter" else []))
        check("and no key there stops, restarts or leaves the container", up() == was and place(field) and any(t[0] == "e2e-ui-live" and t[2] < 40 for t in app.texts()), up())
        do("key escape")
    do("click Logs")

    print("== files")
    do("key cmd-3")
    until(lambda: seen("e2e-ui-vol", True))
    do("click e2e-ui-vol")
    until(lambda: seen("deep", True))
    do("click deep")
    until(lambda: seen("er", True))
    do("click er")
    check("folders open", until(lambda: seen("numbers.txt", True)))
    do("click numbers.txt")
    until(lambda: seen("500", True) or seen("1", True) and seen("Save to Downloads"))
    if os.environ["FIRDOCK_HOME"].startswith("/Users/"):  # Nothing is written anywhere else on the Mac.
        do(f"click {middle('Save to Downloads')}")
        check("a file is saved", until(lambda: seen("Saved to Downloads")))
    do("click 900 300", "key cmd-a", "key cmd-c")
    check("a file is shown and can be copied", copied().split("\n")[:500] == [str(i) for i in range(1, 501)], copied()[:80])
    # The first Escape is for what's selected.
    do("key escape", "key escape")
    check("Escape goes back to the folder", until(lambda: seen("binary", True)))
    do("key up", "key enter")
    check("and Return opens a file", until(lambda: seen("Not a text file")))
    do("key escape", "key left", "key left")
    check("the left arrow goes up", until(lambda: seen("empty", True)))
    do("click empty")
    check("an empty folder says so", until(lambda: seen("Empty folder")))

    print("== dialogs, menus and the palette")
    do("key cmd-backspace")
    check("what's in use can't be deleted, and it says why", until(lambda: seen("e2e-ui-vol is used by e2e-ui-web. Delete that container first.")))
    open_container("e2e-ui-live")
    do("key cmd-backspace")
    check("deleting asks, and names what would go", until(lambda: seen("Delete e2e-ui-live?")))
    do("key space", "type ls -la")
    check("a space doesn't press the red button", seen("Delete e2e-ui-live?") and "e2e-ui-live" in docker("ps", "--format", "{{.Names}}"))
    do("key tab", "key shift-tab", "key space")
    check("once Tab has gone to Cancel, it presses that", until(lambda: not seen("Delete e2e-ui-live?")) and "e2e-ui-live" in docker("ps", "--format", "{{.Names}}"))
    do("key cmd-backspace")
    until(lambda: seen("Delete e2e-ui-live?"))
    do("key tab", "key shift-tab", "key enter")
    check("and so does Return", until(lambda: not seen("Delete e2e-ui-live?")) and "e2e-ui-live" in docker("ps", "--format", "{{.Names}}"))
    do("key cmd-backspace")
    until(lambda: seen("Delete e2e-ui-live?"))
    for _ in range(5):
        do("key tab")
    do("key escape")
    check("Escape says no", until(lambda: not seen("Delete e2e-ui-live?")) and "e2e-ui-live" in docker("ps", "--format", "{{.Names}}"))
    # A program on this Mac has the port of a container that's to start.
    with socket.create_server(("127.0.0.1", 0)) as mine:
        port = mine.getsockname()[1]
        docker("create", "--name", "e2e-ui-taken", "-p", f"{port}:80", "nginx:alpine")
        open_container("e2e-ui-taken")
        do("key cmd-.")
        check("an error is short, and says what to do", until(lambda: seen(f"Port {port}")), [t for t in texts() if str(port) in t])
        do("click Details")
        check("and has the details", until(lambda: seen("address already in use")))
    do("key escape", "key escape")
    open_container("e2e-ui-broken")
    do("key cmd-backspace")
    until(lambda: seen("Delete e2e-ui-broken?"))
    do("key enter")
    check("Return says yes", until(lambda: "e2e-ui-broken" not in docker("ps", "-a", "--format", "{{.Names}}")))
    do("key cmd-k", "type stop e2e-ui-live")
    check("the palette finds what to do", until(lambda: seen("Stop e2e-ui-live", True)))
    do("key enter")
    check("and does it", until(lambda: "Exited" in docker("ps", "-a", "--filter", "name=e2e-ui-live", "--format", "{{.Status}}"), 20))
    do("key cmd-k", "type e2e-ui-vol", "key enter")
    check("it opens things in other sections", until(lambda: seen("used by e2e-ui-web") and (seen("In use", True) or seen("deep", True))))
    open_container("e2e-ui-web")
    do(f"right {middle('e2e-ui-web', 1)}")
    check("a right click has a menu", until(lambda: seen("Copy its ID", True) and seen("Delete…", True)))
    do("click Copy its name")
    check("that works", until(lambda: copied() == "e2e-ui-web"), copied())
    do("key cmd-o")
    check("a shortcut opens the browser", until(lambda: "http://localhost:" in app.do("opened")))

    print("== the window")
    for w, h in [(760, 460), (1080, 680), (1600, 1000)]:
        do(f"size {w} {h}")
        time.sleep(0.4)
        for tab in ("Logs", "Terminal", "Files", "Info"):
            do(f"click {tab}")
            time.sleep(0.3)
            out = [t for t in app.texts() if t[1] + min(t[3], 1) > w or t[2] > h or t[1] < 0]
            check(f"nothing is out of reach at {w}x{h} in {tab}", not out and all(seen(t, True) for t in ("Logs", "Terminal", "Files", "Info")), out)
    do("size 1080 680")
    time.sleep(0.4)
    was = place("Info")
    do("drag 528 400 448 400")
    check("the list can be made narrower", until(lambda: any(t[0] == "e2e-ui-web" and t[2] < 40 and t[1] < 480 for t in app.texts())), app.texts()[12:20])
    do("key cmd-1")
    open_container("e2e-ui-web")
    do("click Info")
    time.sleep(1.2)


def second_time():
    print("== the next time")
    check("what was open is open again", until(lambda: seen("e2e-ui-web", True) and seen("Addresses", True), 15))
    title = [t for t in app.texts() if t[0] == "e2e-ui-web" and t[2] < 40]
    check("and the list is as wide as it was made", title and title[0][1] < 480, title)

    print("== the VM is left alone")  # This time the app looks again every second, and not once a minute.
    sizes = "GET /system/df?type=volume"
    app.do("asked")
    do("key cmd-3")
    until(lambda: seen("e2e-ui-vol", True))
    time.sleep(0.5)
    asked = json.loads(app.do("asked"))
    check("volumes are measured when they're opened", asked.count(sizes) == 1, asked)
    docker("volume", "create", "e2e-ui-new")
    check("and when there's news", until(lambda: sizes in json.loads(app.do("asked"))) and until(lambda: seen("e2e-ui-new", True)))
    docker("volume", "rm", "e2e-ui-new")
    for i, section in [(3, "Volumes"), (8, "Clean up"), (2, "Images"), (4, "Networks"), (5, "Builds"), (1, "Containers")]:
        do(f"key cmd-{i}")
        asked = asks_nothing()
        check(f"nothing is asked just because {section} is open", asked == [], asked)
    app.do("key cmd-w")

    def closed():
        try:
            app.do("text")
        except SystemExit as e:
            return "no window" in str(e)

    ok = until(closed, 3)
    print("ok  " if ok else "FAIL", "the window closes with its key")
    global passed, failed
    passed, failed = passed + bool(ok), failed + (not ok)


if __name__ == "__main__":
    first_time() if sys.argv[2] == "first" else second_time()
    print(f"{passed} passed, {failed} failed")
    sys.exit(1 if failed else 0)
