#!/usr/bin/env python3
"""Writes down the licenses of all Rust libraries that are part of Firdock, with their texts, which most of them ask
for wherever a program with them is handed out. scripts/build-app.sh puts the file into the app.

  scripts/licenses.py FILE
"""
import collections, json, os, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# Programs for the Mac, and the ones in its virtual machine.
PARTS = [("ui", "aarch64-apple-darwin"), (".", "aarch64-apple-darwin"), (".", "aarch64-unknown-linux-musl")]
NAMES = ("LICENSE", "LICENCE", "COPYING", "UNLICENSE", "COPYRIGHT", "NOTICE")
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""

libraries = {}
for folder, target in PARTS:
    out = subprocess.run(["cargo", "metadata", "--format-version", "1", "--offline", "--locked", "--filter-platform", target], cwd=os.path.join(ROOT, folder), capture_output=True, text=True)
    if out.returncode:
        sys.exit(f"cargo metadata in {folder}: {out.stderr.strip()}")
    meta = json.loads(out.stdout)
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    # From our own programs through everything that ends up in them. What only builds or tests them stays out.
    todo, seen = [p for p in meta["workspace_members"]], set()
    while todo:
        i = todo.pop()
        if i not in seen:
            seen.add(i)
            todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    for p in meta["packages"]:
        if p["id"] in seen and p["source"]:
            libraries[p["name"], p["version"]] = p

texts, unknown = collections.defaultdict(list), []
for (name, version), p in sorted(libraries.items()):
    folder = os.path.dirname(p["manifest_path"])
    files = sorted(f for f in os.listdir(folder) if f.upper().startswith(NAMES) and os.path.isfile(os.path.join(folder, f)))
    if p.get("license_file") and p["license_file"] not in files and os.path.isfile(os.path.join(folder, p["license_file"])):
        files.append(p["license_file"])
    for f in files:
        texts[open(os.path.join(folder, f), errors="replace").read().strip()].append(f"{name} {version}")
    if not files:
        if "MIT" in (p["license"] or ""):
            texts[f"MIT License\n\nCopyright (c) {', '.join(p['authors']) or 'the authors of ' + name}\n\n{MIT}"].append(f"{name} {version}")
        elif not any(ok in (p["license"] or "") for ok in ("Apache-2.0", "CC0-1.0")):
            unknown.append(name)
if unknown:
    sys.exit(f"No license text for: {', '.join(unknown)}")

with open(sys.argv[1], "w") as out:
    out.write(f"Firdock contains these {len(libraries)} Rust libraries. Their source is on https://crates.io. Where there's a choice of\nlicenses, Firdock uses Apache-2.0 or MIT. The texts are below, and that of Apache-2.0 is in firdock-LICENSE.txt too.\n\n")
    for (name, version), p in sorted(libraries.items()):
        out.write(f"{name} {version}  {p['license'] or 'see below'}  {p['repository'] or ''}\n".rstrip() + "\n")
    for text, names in sorted(texts.items(), key=lambda t: t[1]):
        out.write(f"\n{'=' * 100}\n{', '.join(names)}\n{'=' * 100}\n\n{text}\n")
print(f"{len(libraries)} libraries, {len(texts)} texts")
