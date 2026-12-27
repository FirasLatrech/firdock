#!/usr/bin/env python3
"""How fast are Mac folders in containers? Times what developers do in one, in a Docker volume and on the Mac itself.

Needs a running VM and, on the Mac, node, npm, tsc, git and cargo. Set FIRDOCK_HOME to test a private one.
  ROUNDS (3)   how often everything is done. The table has the medians.
  STEPS        only steps whose name has one of these words in it, with | between them. What they need is done, too.
  PLACES       mac-folder|volume|native
  JSON         a file to write all times to
The project is generated, so it's the same every time and nothing is downloaded: npm packages, a TypeScript
program, a git repository with two branches, and a Rust workspace. "First" means that the VM has nothing of it in
memory. The Mac still does, so this is about the way to the files and not about the disk."""
import io, json, os, random, shutil, statistics, subprocess, sys, tarfile, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
IMAGE, RUST = "firdock-bench-files", "rust:alpine"
DOCKERFILE = "FROM node:24-alpine\nARG TSC\nRUN apk add --no-cache git python3 tar && npm install -g typescript@$TSC >/dev/null\n"
PACKAGES, FILES_EACH, MODULES, SOURCES, CRATES = 120, 24, 800, 4000, 8


def size(rnd):
    """Like what's in node_modules: most files are small, a few are not."""
    return min(int(rnd.lognormvariate(7.2, 1.3)) + 40, 200_000)


def text(rnd, n):
    line = "export const v%d = (a, b) => a + b * %d; // %s\n"
    out = []
    while n > 0:
        out.append(line % (rnd.randrange(10**6), rnd.randrange(1000), "abcdefghij"[: rnd.randrange(10)]))
        n -= len(out[-1])
    return "".join(out)


def put(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(data)


def generate(base):
    """Everything the steps start from, in `base`."""
    rnd = random.Random(1)
    os.makedirs(base + "/tarballs")
    names = [f"pkg-{i:03}" for i in range(PACKAGES)]
    for i, name in enumerate(names):
        with tarfile.open(f"{base}/tarballs/{name}.tgz", "w:gz", compresslevel=1) as t:
            def add(path, data):
                info = tarfile.TarInfo("package/" + path)
                info.size, info.mode = len(data), 0o644
                t.addfile(info, io.BytesIO(data.encode()))
            add("package.json", json.dumps({"name": name, "version": "1.0.0", "main": "lib/index.js", "types": "lib/index.d.ts"}))
            add("lib/index.d.ts", "".join(f"export declare function f{k}(a: number): number;\n" for k in range(40)))
            add("README.md", text(rnd, 3000))
            for k in range(FILES_EACH - 3):
                add(f"lib/{'' if k % 3 else 'deep/'}{'index' if k == 1 else f'm{k}'}.js", text(rnd, size(rnd)))
    put(base + "/npm/package.json", json.dumps({"name": "bench", "version": "1.0.0", "dependencies": {n: f"file:../tarballs/{n}.tgz" for n in names}}))
    # A program of many modules that import each other and the packages.
    for i in range(MODULES):
        others = sorted({rnd.randrange(i) for _ in range(4)}) if i else []
        imports = "".join(f'import {{ g{j} }} from "../d{j % 30}/m{j}";\n' for j in others) + f'import {{ f{i % 40} }} from "{rnd.choice(names)}";\n'
        put(f"{base}/ts/src/d{i % 30}/m{i}.ts", f"{imports}export function g{i}(a: number): number {{ return f{i % 40}(a){''.join(f' + g{j}(1)' for j in others)}; }}\n")
    put(base + "/ts/tsconfig.json", json.dumps({"compilerOptions": {"module": "esnext", "moduleResolution": "bundler", "strict": True, "noEmit": True, "types": []}, "include": ["src"]}))
    for c in range(CRATES):
        deps = "".join(f'c{d} = {{ path = "../c{d}" }}\n' for d in range(max(0, c - 2), c))
        put(f"{base}/rust/c{c}/Cargo.toml", f'[package]\nname = "c{c}"\nversion = "0.1.0"\nedition = "2021"\n[dependencies]\n{deps}')
        for m in range(12):
            put(f"{base}/rust/c{c}/src/m{m}.rs", "".join(f"pub fn f{k}(a: u64) -> u64 {{ a.wrapping_mul({k + m}) ^ (a >> {k % 60}) }}\n" for k in range(60)))
        put(f"{base}/rust/c{c}/src/lib.rs", "".join(f"pub mod m{m};\n" for m in range(12)))
    put(base + "/rust/Cargo.toml", "[workspace]\nresolver = \"2\"\nmembers = [" + ", ".join(f'"c{c}"' for c in range(CRATES)) + "]\n")
    # The repository: a second branch changes a quarter of the files, adds some and deletes some.
    repo, git = base + "/repo", lambda *a: subprocess.run(["git", "-c", "user.name=b", "-c", "user.email=b@b", "-c", "commit.gpgsign=false", *a], cwd=base + "/repo", check=True, capture_output=True)
    paths = [f"src/a{i % 23}/b{i % 11}/f{i}.js" for i in range(SOURCES)]
    for p in paths:
        put(f"{repo}/{p}", text(rnd, size(rnd) // 2))
    git("init", "-q", "-b", "main"), git("add", "-A"), git("commit", "-qm", "main")
    git("checkout", "-qb", "other")
    for i, p in enumerate(paths):
        if i % 4 == 0:
            put(f"{repo}/{p}", text(rnd, size(rnd) // 2))
        elif i % 50 == 1:
            os.unlink(f"{repo}/{p}")
    for i in range(300):
        put(f"{repo}/new/n{i}.js", text(rnd, size(rnd)))
    git("add", "-A"), git("commit", "-qm", "other"), git("checkout", "-q", "main")
    git("gc", "-q")
    for d in ("npm", "ts", "rust", "repo"):
        with tarfile.open(f"{base}/{d}.tar", "w") as t:
            t.add(f"{base}/{d}", d)
        shutil.rmtree(f"{base}/{d}")


# Like a bundler: looks for each file under several names, and reads the one that's there.
READ = r"""
const fs = require("fs"), path = require("path"); let n = 0, bytes = 0;
const walk = d => { for (const e of fs.readdirSync(d, { withFileTypes: true })) { const p = path.join(d, e.name); if (e.isDirectory()) walk(p); else if (e.name.endsWith(".js")) files.push(p.slice(0, -3)); } };
const files = []; walk("npm/node_modules"); files.sort();
for (const f of files) for (const x of ["", ".ts", ".tsx", ".js"]) { let s; try { s = fs.statSync(f + x); } catch { continue; } if (s.isFile()) { bytes += fs.readFileSync(f + x).length; n++; break; } }
console.log(n, bytes);
"""

# Name, command, whether the VM's memory is emptied before, and which image. S is where the tarballs are.
STEPS = [
    ("tar x: the npm project", "tar xf $S/npm.tar && cp -R $S/tarballs .", False, IMAGE),
    (f"npm install, {PACKAGES} packages", "cd npm && npm install --offline --no-audit --no-fund --loglevel=error --cache $C/npm", False, IMAGE),
    (f"read {PACKAGES * (FILES_EACH - 3)} modules, first", "node $S/read.js", True, IMAGE),
    ("read them again", "node $S/read.js", False, IMAGE),
    (f"tar x: {MODULES} TypeScript files", "tar xf $S/ts.tar && mv npm/node_modules ts/", False, IMAGE),
    ("tsc, first", "tsc -p ts", True, IMAGE),
    ("tsc again", "tsc -p ts", False, IMAGE),
    ("rm -rf node_modules", "rm -rf ts/node_modules", False, IMAGE),
    ("tar x: a git repository", "tar xf $S/repo.tar", False, IMAGE),
    ("git status, first", "cd repo && git -c safe.directory='*' status --short", True, IMAGE),
    ("git status again", "cd repo && git -c safe.directory='*' status --short", False, IMAGE),
    (f"git checkout, {SOURCES // 4 + SOURCES // 50 + 300} files differ", "cd repo && git -c safe.directory='*' checkout -q other", False, IMAGE),
    ("git checkout back", "cd repo && git -c safe.directory='*' checkout -q main", False, IMAGE),
    ("tar x: a Rust workspace", "tar xf $S/rust.tar", False, RUST),
    (f"cargo build, {CRATES} crates", "cd rust && cargo build --offline -q", False, RUST),
    ("cargo build, one file changed", "cd rust && echo 'pub fn more() {}' >> c0/src/m0.rs && cargo build --offline -q", False, RUST),
]
PREPARES = ("tar x", "npm install")


def main():
    home = os.environ.get("FIRDOCK_HOME", os.path.expanduser("~/.firdock-dev"))
    env = dict(os.environ, DOCKER_HOST=f"unix://{home}/run/docker.sock", BUILDX_BUILDER="default", GIT_CONFIG_GLOBAL="/dev/null", GIT_OPTIONAL_LOCKS="1")
    env.pop("DOCKER_CONTEXT", None)
    rounds = int(os.environ.get("ROUNDS", 3))
    wanted = os.environ.get("STEPS", "").split("|")
    places = [p for p in ("mac-folder", "volume", "native") if p in os.environ.get("PLACES", "mac-folder|volume|native").split("|")]
    base = os.path.realpath(tempfile.mkdtemp(prefix="firdock-bench.", dir="/tmp"))
    times = {}

    def docker(*a, **k):
        r = subprocess.run(["docker", *a], env=env, capture_output=True, text=True, **k)
        if r.returncode:
            raise SystemExit(f"docker {' '.join(a)[:200]}:\n{r.stderr or r.stdout}")
        return r.stdout.strip()

    def clean():
        subprocess.run("docker rm -f -v bench-node bench-rust; docker volume rm bench-files bench-files-in", shell=True, env=env, capture_output=True)

    clean()
    try:
        generate(base + "/in")
        put(base + "/in/read.js", READ)
        if set(places) - {"native"}:
            tsc = subprocess.run(["tsc", "--version"], capture_output=True, text=True).stdout.split()[-1]  # the same compiler everywhere
            docker("build", "-q", "-t", IMAGE, "--build-arg", "TSC=" + tsc, "-", input=DOCKERFILE)
            docker("volume", "create", "bench-files"), docker("volume", "create", "bench-files-in")
            os.makedirs(base + "/mac")
            for name, image in (("bench-node", IMAGE), ("bench-rust", RUST)):
                docker("run", "-d", "--privileged", "--name", name, "-v", base + "/mac:/mac", "-v", "bench-files:/vol", "-v", "bench-files-in:/in", image, "sleep", "100000")
            # What the steps read their input from is on the VM's own disk, or it would count as well.
            p = subprocess.Popen(["tar", "-C", base + "/in", "-cf", "-", "."], stdout=subprocess.PIPE, env=dict(env, COPYFILE_DISABLE="1"))
            subprocess.run(["docker", "exec", "-i", "bench-node", "tar", "-C", "/in", "-xf", "-"], stdin=p.stdout, env=env, check=True)
        for r in range(rounds):
            for place in places if r % 2 == 0 else places[::-1]:
                native = place == "native"
                root = {"native": base + "/native", "mac-folder": "/mac", "volume": "/vol"}[place] + f"/{r}"
                dirs = {"S": base + "/in", "C": base + "/cache"} if native else {"S": "/in", "C": "/tmp"}
                for name, command, cold, image in STEPS:
                    if not (any(w in name for w in wanted) or name.startswith(PREPARES)):
                        continue
                    # The time is taken inside, so how long Docker needs doesn't count.
                    script = f"mkdir -p {root} && cd {root} && sync" + ("; echo 3 > /proc/sys/vm/drop_caches; sleep .3" if cold and not native else "")
                    code = f"import subprocess,time,sys\nsubprocess.run({script!r},shell=True,check=True)\nt=time.time(); r=subprocess.run({command!r},shell=True,cwd={root!r},capture_output=True,text=True)\nprint(time.time()-t) if r.returncode==0 else sys.exit(r.stderr[-1500:] or r.stdout[-1500:])"
                    if native:
                        x = subprocess.run([sys.executable, "-c", code], env=dict(env, **dirs), capture_output=True, text=True)
                    elif image == IMAGE:
                        x = subprocess.run(["docker", "exec", *[f"-e{k}={v}" for k, v in dirs.items()], "bench-node", "python3", "-c", code], env=env, capture_output=True, text=True)
                    else:  # No Python there. Its shell has a clock, in hundredths of a second, which is enough for a build.
                        sh = f'{script}; cut -d" " -f1 /proc/uptime; {{ {command}; }} >&2 && cut -d" " -f1 /proc/uptime'
                        x = subprocess.run(["docker", "exec", *[f"-e{k}={v}" for k, v in dirs.items()], "bench-rust", "sh", "-c", sh], env=env, capture_output=True, text=True)
                        if x.returncode == 0:
                            a, b = map(float, x.stdout.split())
                            x.stdout = str(b - a)
                    if x.returncode:
                        raise SystemExit(f"{place}: {name} failed:\n{x.stderr or x.stdout}")
                    times.setdefault(name, {}).setdefault(place, []).append(float(x.stdout))
                if native:
                    shutil.rmtree(root)
                else:
                    docker("exec", "bench-node", "rm", "-rf", root)
        print(f"{'seconds, median of ' + str(rounds):36}" + "".join(f"{p:>12}" for p in places) + (f"{'folder/Mac':>12}" if {"native", "mac-folder"} <= set(places) else ""))
        for name, _, _, _ in STEPS:
            if name in times:
                m = {p: statistics.median(t) for p, t in times[name].items()}
                print(f"{name:36}" + "".join(f"{m[p]:12.2f}" for p in places) + (f"{m['mac-folder'] / m['native']:11.1f}x" if {"native", "mac-folder"} <= set(m) else ""))
        if os.environ.get("JSON"):
            put(os.path.abspath(os.environ["JSON"]), json.dumps(times, indent=1))
    finally:
        clean()
        shutil.rmtree(base, ignore_errors=True)


if __name__ == "__main__":
    main()
