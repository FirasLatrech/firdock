#!/usr/bin/env python3
"""Uses the app from a script, without a window on the screen.

  cargo build --manifest-path ui/Cargo.toml --features drive
  FIRDOCK_HOME=/tmp/x FIRDOCK_UI_DRIVE=/tmp/x/ui.sock ui/target/debug/Firdock &
  scripts/ui.py /tmp/x/ui.sock 'click Images' 'shot /tmp/x/images.png' text

The actions are listed at the top of ui/src/drive.rs. `wait "text" [seconds]` waits for a text to show
up, `sleep S` just waits, and `text` is printed as one line per text: x y width height text. `voice` is printed the
same way, with the role, the name, the value and the state of everything VoiceOver is told.
"""
import json, os, socket, sys, time

# The app's tests wait this many times longer for what should show up. PATIENCE=4 is for a busy Mac.
PATIENCE = float(os.environ.get("PATIENCE", 1))


class App:
    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX)
        for _ in range(100):
            try:
                self.s.connect(path)
                break
            except OSError:
                time.sleep(0.1)
        else:
            sys.exit(f"the app isn't listening on {path}")
        self.f = self.s.makefile("rw")

    def do(self, action):
        self.f.write(action + "\n")
        self.f.flush()
        answer = self.f.readline().rstrip("\n")
        if answer.startswith("error"):
            sys.exit(f"{action}: {answer}")
        return answer

    def texts(self):
        return json.loads(self.do("text"))

    def wait(self, text, seconds=10.0):
        end = time.time() + seconds * PATIENCE
        while time.time() < end:
            if any(text in t[0] for t in self.texts()):
                return
            time.sleep(0.1)
        sys.exit(f"'{text}' didn't show up within {seconds} s")


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    app = App(sys.argv[1])
    for action in sys.argv[2:]:
        verb, _, rest = action.partition(" ")
        if verb == "wait":
            text, _, seconds = rest[1:].partition('"') if rest.startswith('"') else (rest, "", "")
            app.wait(text, float(seconds or 10))
        elif verb == "sleep":
            time.sleep(float(rest))
        elif verb == "text":
            for t, x, y, w, h in app.texts():
                print(f"{x:5.0f} {y:5.0f} {w:5.0f} {h:4.0f}  {t}")
        elif verb == "voice":
            # What VoiceOver is told, one line for each thing, deeper ones further to the right.
            answer = app.do(action)
            for n in json.loads(answer) if not rest else []:
                print(f"{n[5]:5.0f} {n[6]:5.0f} {n[7]:5.0f} {n[8]:4.0f}  {'  ' * n[0]}{n[1]}: {n[2]!r}" + (f" = {n[3]!r}" if n[3] else "") + (f"  ({n[4]})" if n[4] else ""))
            if rest:
                print(answer)
        elif verb == "frames":
            print(app.do(action))
        else:
            app.do(action)
