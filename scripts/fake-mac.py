#!/usr/bin/env python3
"""A throwaway Mac in a folder, for testing `firdock setup` and the app's setup without changing the real one.

  scripts/fake-mac.py /tmp/x            makes it, with an empty home
  FIRDOCK_ROOT=/tmp/x firdock setup …   uses it (see crates/firdock/src/setup/mac.rs)

/tmp/x/home is the user's home and /tmp/x/etc is /etc. Programs that would ask for a password, or change what
the Mac trusts or starts on login, are played by this script. It writes down what it was asked in /tmp/x/calls,
one JSON list per line, and keeps the outcome in files:

  trust.plist   what the user trusts       keychain/   certificates in the login keychain
  login         on, off or blocked         cancel      if this file exists, every password dialog is cancelled
  address       what names lead to while a resolver file is there (default: ask the server it names)
"""
import json, os, plistlib, re, stat, subprocess, sys
from pathlib import Path

PLAYED = {
    "osascript": "usr/bin/osascript",
    "sudo": "usr/bin/sudo",
    "security": "usr/bin/security",
    "dscacheutil": "usr/bin/dscacheutil",
    "Firdock": "Applications/Firdock.app/Contents/MacOS/Firdock",
}


def make(root):
    for d in ["home/Library/Keychains", "etc", "var/run", "keychain"]:
        (root / d).mkdir(parents=True, exist_ok=True)
    (root / "login").write_text("off")
    for name, path in PLAYED.items():
        f = root / path
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(f"#!/bin/sh\nexec /usr/bin/python3 '{Path(__file__).resolve()}' --play {name} '{root}' \"$@\"\n")
        f.chmod(f.stat().st_mode | stat.S_IXUSR)


def fail(message, code=1):
    print(message, file=sys.stderr)
    sys.exit(code)


def osascript(root, args):
    # The real one reads and runs the script, but without the part that asks for a password.
    if args[0] != "-e" or not args[1].endswith(" with administrator privileges"):
        fail("fake osascript: not what was expected")
    if (root / "cancel").exists():
        fail("0:91: execution error: User canceled. (-128)")
    script = re.sub(r' with prompt "(?:[^"\\]|\\.)*" with administrator privileges$', "", args[1], flags=re.S)
    if "administrator" in script.split('"')[-1] or not script.startswith("do shell script "):
        fail("fake osascript: not what was expected")
    sys.exit(subprocess.run(["/usr/bin/osascript", "-e", script]).returncode)


def sudo(root, args):
    if (root / "cancel").exists():
        fail("sudo: 3 incorrect password attempts")
    if args[0] != "-p":
        fail("fake sudo: not what was expected")
    sys.exit(subprocess.run(args[2:]).returncode)


def sha1(file):
    out = subprocess.run(["/usr/bin/openssl", "x509", "-in", file, "-noout", "-fingerprint", "-sha1"], capture_output=True, text=True, check=True).stdout
    return out.split("=")[1].strip().replace(":", "")


def security(root, args):
    trust, verb = root / "trust.plist", args[0]
    known = plistlib.loads(trust.read_bytes()) if trust.exists() else {"trustList": {}, "trustVersion": 1}
    if verb == "trust-settings-export":
        if "-d" in args or not known["trustList"]:
            fail("SecTrustSettingsCreateExternalRepresentation: No Trust Settings were found.")
        Path(args[-1]).write_bytes(trust.read_bytes())
    elif verb == "add-trusted-cert":
        if args[1:-1] != ["-r", "trustRoot", "-p", "ssl", "-p", "basic", "-k", str(root / "home/Library/Keychains/login.keychain-db")]:
            fail(f"fake security: {args}")
        (root / "keychain" / sha1(args[-1])).write_text(Path(args[-1]).read_text())
        if (root / "cancel").exists():
            fail("SecTrustSettingsSetTrustSettings: The authorization was canceled by the user.")
        known["trustList"][sha1(args[-1])] = {"trustSettings": [{"kSecTrustSettingsPolicyName": p, "kSecTrustSettingsResult": 1} for p in ("sslServer", "basicX509")]}
        trust.write_bytes(plistlib.dumps(known))
    elif verb == "remove-trusted-cert":
        if (root / "cancel").exists():
            fail("SecTrustSettingsRemoveTrustSettings: The authorization was canceled by the user.")
        if known["trustList"].pop(sha1(args[-1]), None) is None:
            fail("SecTrustSettingsRemoveTrustSettings: The specified item could not be found in the keychain.")
        trust.write_bytes(plistlib.dumps(known))
    elif verb == "delete-certificate":
        (root / "keychain" / args[2]).unlink(missing_ok=True)
    else:
        fail(f"fake security: {args}")


def dscacheutil(root, args):
    name = args[-1]
    for resolver in (root / "etc/resolver").glob("*"):
        port = re.search(r"^port (\d+)$", resolver.read_text(), re.M)
        if name.endswith(resolver.name) and port:
            told = root / "address"
            found = told.read_text().strip() if told.exists() else subprocess.run(["/usr/bin/dig", "@127.0.0.1", "-p", port[1], name, "+short", "+time=1", "+tries=1"], capture_output=True, text=True).stdout.strip()
            if re.fullmatch(r"[\d.]+", found):
                print(f"name: {name}\nip_address: {found}\n")


def Firdock(root, args):
    state = root / "login"
    if args[0] != "--login-item":
        fail(f"fake Firdock: {args}")
    if args[1] in ("on", "off"):
        state.write_text(args[1])
    print(state.read_text())


if __name__ == "__main__":
    if len(sys.argv) == 2 and not sys.argv[1].startswith("-"):
        Path(sys.argv[1]).mkdir(parents=True, exist_ok=True)
        make(Path(sys.argv[1]).resolve())
    elif len(sys.argv) > 4 and sys.argv[1] == "--play":
        root = Path(sys.argv[3])
        with open(root / "calls", "a") as calls:
            calls.write(json.dumps(sys.argv[2:3] + sys.argv[4:]) + "\n")
        globals()[sys.argv[2]](root, sys.argv[4:])
    else:
        sys.exit(__doc__)
