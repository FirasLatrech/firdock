"""What VoiceOver is told about the app, for e2e-ui.sh, which starts it and makes the containers these look at.

It asks the real window through the methods macOS calls for VoiceOver, from within the app (`voice` in ui/src/drive.rs),
so VoiceOver stays off and macOS asks for no permission.
"""
import json, os, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ui

app = ui.App(sys.argv[1])
passed = failed = 0
CONTROLS = ("Button", "RadioButton", "CheckBox", "Slider", "TextField", "TextArea", "MenuItem", "List", "TabGroup", "RadioGroup", "Menu", "Group", "ProgressIndicator")


class Thing:
    def __init__(self, n):
        self.depth, self.role, self.name, self.value, self.state, self.x, self.y, self.w, self.h = n

    def __repr__(self):
        return f"{self.role} {self.name!r} = {self.value!r} ({self.state}) at {self.x:.0f} {self.y:.0f} {self.w:.0f} {self.h:.0f}"


def check(name, ok, got=""):
    global passed, failed
    passed, failed = passed + bool(ok), failed + (not ok)
    print("ok  " if ok else "FAIL", name, "" if ok or got == "" else f"got: {str(got)[:400]}")


def voice(what=""):
    try:
        return app.do(("voice " + what).strip())
    except SystemExit as e:
        return str(e)


def told():
    return [Thing(n) for n in json.loads(voice())]


def find(name, role="", among=None):
    """The first thing whose name begins like this, or else holds it."""
    all = [t for t in (told() if among is None else among) if t.role.startswith(role)]
    return next((t for t in all if t.name == name), None) or next((t for t in all if t.name.startswith(name)), None) or next((t for t in all if name and name in t.name), None)


def until(what, seconds=8.0):
    end = time.time() + seconds * ui.PATIENCE
    while time.time() < end:
        r = what()
        if r:
            return r
        time.sleep(0.1)
    return what()


def press(name, role="", n=None):
    t = until(lambda: find(name, role))
    if not t:
        return check(f"there's a {role or 'thing'} called {name}", False, [x.name for x in told()])
    same = [x for x in told() if x.name == t.name]
    k = next((i for i, x in enumerate(same) if (x.role, x.x, x.y) == (t.role, t.x, t.y)), 0)
    r = voice(f'press "{t.name}" {k + 1}')
    if r != "ok":
        check(f"{name} can be pressed", False, r)


def said(words):
    """Waits for something to be said out loud."""
    heard = []

    def look():
        heard.extend(json.loads(voice("news")))
        return any(h.startswith("said") and words in h for h in heard)

    return until(look) or heard


def nameless(all):
    return [t for t in all if t.role.split("/")[0] in CONTROLS and not t.name.strip()]


def focused():
    return Thing([0] + json.loads(voice("focused")))


print("== VoiceOver")
app.wait("Containers")
frames = app.do("frames")
time.sleep(1)
check("nothing is collected while nobody asks", voice("wanted") == "false")
all = told()
check("the first question gets the whole answer", find("Sections", "TabGroup", all) and find("e2e-ui-web", "Group", all), all)
check("and the window collects from then on", voice("wanted") == "true")
app.do("key cmd-1")
app.do("key escape")

sections = [t for t in told() if t.role == "RadioButton/TabButton" and t.depth == 1 and t.x < 205]
check("the sections are tabs, and one is on", len(sections) >= 9 and [t.value for t in sections].count("1") == 1, sections)
web = until(lambda: find("e2e-ui-web", "Group"))
check("a container says its name and that it runs", web and web.name == "e2e-ui-web, running, nginx:alpine", web)
# Its name is also the title of its page, further to the right.
x, y, w, h = min(t[1:] for t in app.texts() if t[0] == "e2e-ui-web")
check("it's where it's seen", web and web.x <= x and web.y <= y and x + w <= web.x + web.w and y + h <= web.y + web.h, (web, x, y, w, h))
hit = json.loads(voice(f"at {x + 5} {y + 5}"))
check("what's under the pointer is found", hit[1] == web.name, hit)
plain, custom = json.loads(voice(f'actions "{web.name}"'))
check("a row offers its buttons and its menu", {"Stop", "Delete container"} <= set(custom) and {"AXPress", "AXShowMenu", "AXScrollToVisible"} <= set(plain), (plain, custom))

print("== pressing")
voice("news")
app.do("size 1500 900")
press("e2e-ui-log")
until(lambda: focused().name.startswith("e2e-ui-log"))
now = focused()
check("pressing a row opens it, and the keyboard is on it", now.name.startswith("e2e-ui-log") and "selected" in now.state, now)
press("Logs", "RadioButton/TabButton")
until(lambda: focused().role == "TextArea")
app.do("key home")
log = until(lambda: next((t for t in told() if t.role == "TextArea" and "ERROR no route" in t.value), None))
check("the log is read as it's seen", log and any(t.role == "StaticText" and t.value == "ERROR no route" for t in told()), log)
check("its lines can be asked for one by one", "ERROR no route\n" in json.loads(voice('lines "Log"')), voice('lines "Log"'))
def wraps():
    t = find("Wrap", "CheckBox/Switch")
    return t and t.value


was = until(wraps)
press("Wrap", "CheckBox/Switch")
check("a switch says that it's on or off", was and until(lambda: wraps() != was), was)
press("Wrap", "CheckBox/Switch")
until(lambda: wraps() == was)
app.do("size 1080 680")

print("== typing")
check("a field takes a text", voice('write "Filter" e2e-ui-l👍') == "ok" and until(lambda: find("Filter", "TextField/SearchField").value == "e2e-ui-l👍"), find("Filter"))
voice('write "Filter" e2e-ui-li')
check("and does what typing would", until(lambda: not find("e2e-ui-web", "Group") and find("e2e-ui-live", "Group")))
voice("news")
voice('focus "Filter"')
app.do("type e2e-ui-we")
heard = until(lambda: focused().value == "e2e-ui-we") and json.loads(voice("news"))
check("what's typed is told, and where the cursor is", heard and "value: Filter" in heard and "selection: Filter" in heard, (focused(), heard))
voice('write "Filter"  ')
app.do("key cmd-a")
app.do("key backspace")
until(lambda: find("e2e-ui-web", "Group"))

print("== dialogs")
voice("news")
press("e2e-ui-tty")
app.do("key cmd-backspace")
dialog = until(lambda: find("Delete", "Group/Dialog"))
check("a question is a dialog, named by what it asks", dialog, told())
check("nothing behind it can be reached", not find("Sections", "TabGroup"))
heard = said("e2e-ui-tty")
check("it's said out loud", heard is True, heard)
check("the keyboard is on Cancel, and that's told", focused().name == "Cancel", focused())
app.do("key enter")
check("so Return doesn't delete anything", until(lambda: not find("Delete", "Group/Dialog")) and find("e2e-ui-tty", "Group"), told())
voice("news")
app.do("key cmd-k")
check("the palette has a field and its results", until(lambda: find("Results", "List")) and focused().role == "TextField", focused())
app.do("type images")
heard = said("Go to Images")
check("what Return would do is said", heard is True, heard)
app.do("key enter")
until(lambda: find("Images", "RadioButton/TabButton").value == "1")
check("a menu has the keyboard on what the arrows are on", until(lambda: find("nginx", "Group")) and voice(f'menu "{find("nginx", "Group").name}"') == "ok" and until(lambda: find("Menu", "Menu")) and app.do("key down") == "ok" and until(lambda: focused().role == "MenuItem"), focused())
app.do("key escape")

print("== everywhere")
for section in ["Containers", "Images", "Volumes", "Networks", "Builds", "Machines", "Kubernetes", "Activity", "Clean up", "Settings"]:
    press(section, "RadioButton/TabButton")
    until(lambda: find(section, "RadioButton/TabButton").value == "1")
    time.sleep(0.5)
    pages = ["Resources", "Docker engine", "Updates", "Reset", "General"] if section == "Settings" else [""]
    for page in pages:
        if page:
            press(page, "RadioButton/TabButton")
            time.sleep(0.4)
        all = told()
        check(f"everything in {section}{' > ' + page if page else ''} has a name", len(all) > 12 and not nameless(all), nameless(all))
for name in ["New machine", "New network"]:
    press("Machines" if "machine" in name else "Networks", "RadioButton/TabButton")
    press(name, "Button")
    until(lambda: find(name, "Group/Dialog"))
    all = told()
    check(f"everything in the sheet {name} has a name", find("Name", "TextField", all) and not nameless(all), nameless(all))
    app.do("key escape")
    until(lambda: not find(name, "Group/Dialog"))

press("Containers", "RadioButton/TabButton")
app.do("key escape")
press("e2e-ui-tty")
press("Info", "RadioButton/TabButton")
until(lambda: find("Copy", "Button"))
time.sleep(1)
frames = int(app.do("frames"))
[told() for _ in range(5)]
time.sleep(2)
drawn = int(app.do("frames")) - frames
check("being asked draws nothing, and neither does waiting", drawn <= 1, drawn)
# As e2e-ui.py left it, for what it looks at next.
press("e2e-ui-web")
press("Info", "RadioButton/TabButton")
time.sleep(1.5)
print(f"{passed} passed, {failed} failed")
sys.exit(1 if failed else 0)
