# Firdock

Fast Docker on macOS, written in Rust. Runs on Apple Silicon and can run beside OrbStack or Docker Desktop.

Rust owns the VM, the guest agent, port forwarding, file events, DNS and HTTPS. Containers run on [our own build of Docker's engine](image/moby/README.md) inside a small Alpine VM with [our own Linux kernel](image/kernel/README.md).

See [docs/orbstack-feature-map.md](docs/orbstack-feature-map.md) for the full roadmap.

## Install

You need a Mac with Apple Silicon and macOS 14 or later. It's tested on macOS 26.

1. Download `Firdock-<version>.dmg` from [Releases](https://github.com/FirasLatrech/firdock/releases/latest), open it, and drag Firdock to Applications.
2. Open Firdock. It isn't signed by Apple yet, so the first time macOS says that it can't check it. Click Done.
3. Open System Settings > Privacy & Security, scroll down, click "Open Anyway" next to Firdock, and confirm with your password.

That's only once. Firdock updates itself from then on, and installs only what's signed with its own key.

## Two apps: daily and dev

Like Firkit, there are two apps that can run side by side:

| | Firdock (daily) | Firdock Dev (testing) |
| --- | --- | --- |
| Lives at | `/Applications/Firdock.app` | `Firdock Dev.app` in this repo |
| Built by | `scripts/release.sh`, installed once with `scripts/install.sh` | `scripts/build-app.sh` |
| Data | `~/.firdock` | `~/.firdock-dev` |
| Docker context | `firdock` | `firdock-dev` |
| DNS port | 15353 (`*.firdock.local`) | 15354 |
| Updates | itself, from inside the app | never; rebuild it |

The channel is fixed at build time: `FIRDOCK_CHANNEL=stable` makes the daily app, and every other build (`cargo build`, `cargo run`, `build-app.sh`) is Firdock Dev.

### Try a change

```bash
./scripts/build-image.sh   # once, and after changing the guest; needs a Docker engine. The kernel adds ten minutes the first time
./scripts/build-app.sh
open "Firdock Dev.app"
```

`target/release/firdock` is the Dev CLI too, and uses the repo's `image/out` directly.

### Ship it

```bash
./scripts/release.sh patch --notes "Fixed the logs pane scrolling."
```

`patch` is a fix, `minor` adds features, `major` is a big change, and `current` releases the version as it is (the first release). Add `--critical` to mark it important. It stops if Docker, the kernel or another part has a newer version (`scripts/versions.py`), because security fixes only reach anyone in a release. Then it bumps the version, builds the daily app, and writes to `dist/`:

- `Firdock-<v>.dmg`: the download for new users.
- `Firdock-<v>.zip` and `.sig`: the update installed apps download.
- `linux-<v>-firdock-….tar`: the source of the VM's kernel and of crun. The GPL asks for it, so publish it next to the app.
- `stable.json`: the feed installed apps check every 6 hours, and when you click the version in the sidebar.

Updates are signed with `~/.firdock-release/update-key.pem`, and the app installs only updates that match `release/update-key.pub.pem`. Keep the private key safe and backed up: without it no installed app can be updated again. Never share or commit it.

Installed apps read the feed set at build time. It's `dist/` in this repo unless you say where else:

- **GitHub Releases:** add `--github OWNER/REPO` to `release.sh`. `./scripts/publish.sh OWNER/REPO` then puts everything there as a draft that only you see, and with `--publish` it's out.
- **A server of your own:** build with `FIRDOCK_FEED=https://your-host/firdock`, and upload all of `dist/` there for every release, `stable.json` last.

First install of the daily app on this Mac (after that it updates itself, so don't run this again to update it):

```bash
./scripts/install.sh
```

An update keeps the previous version in `~/.firdock/updates/previous`, and the "updated" card offers to go back to it. Containers keep running through an update: the engine moves to the new version the next time it restarts. `Firdock --update` (`/Applications/Firdock.app/Contents/MacOS/Firdock --update`) does the same from a terminal.

The apps aren't signed by Apple. The first open from the DMG needs "Open Anyway" in System Settings > Privacy & Security, or `xattr -dr com.apple.quarantine /Applications/Firdock.app`. Updates install without asking again. With a Developer ID, add `SIGN_IDENTITY="Developer ID Application: …" NOTARY_PROFILE=<profile>` to `release.sh` to sign and notarize.

## Use

Open Firdock from Applications and follow the first sheet. It asks before each step, shows whether it worked, and Settings (⌘,) can undo all of it: the Docker context, the commands in your terminal, `*.firdock.local` with trusted HTTPS, and starting on login. Then `docker` works in every terminal. Testcontainers and other programs that only look for Docker at `/var/run/docker.sock` find it there once you've turned on "Docker's usual socket" in Settings, or with `firdock setup socket`.

Everything in the app works from the keyboard and with VoiceOver. ⌘K finds containers, images, volumes and commands, and the menus show the other shortcuts. You can pull images, start containers and Compose projects, look into volumes, follow builds, and clean up what nothing uses. Nothing is deleted without a question.

From a terminal the same setup is `firdock setup`, and `firdock setup --undo` puts everything back. The CLI is inside the app: `/Applications/Firdock.app/Contents/MacOS/firdock-cli`, and `"Firdock Dev.app/Contents/MacOS/firdock-cli"` or `target/release/firdock` for Dev, with the `firdock-dev` context.

```bash
firdock start
docker --context firdock run --rm -p 8080:80 nginx:alpine
```

`firdock status` says how it is, what's wrong and what to do. `firdock stop` shuts down cleanly, `firdock restart` starts again, and `firdock repair` repairs a damaged Docker disk and keeps the old one. `firdock version` shows which app, data folder and VM image are used.

If something goes wrong, `firdock report` writes what helps to find out why into one text file: how Firdock is, its settings and the end of its logs, without your name, passwords and addresses. Nothing is sent anywhere. `firdock uninstall` takes Firdock off your Mac and puts back everything the setup has changed, and with `--keep-data` your containers wait for the next time.

What your Mac knows works in Docker too:

- **Services on your Mac's `localhost`** are at `host.docker.internal`, over TCP and UDP, from containers, builds and machines.
- **SSH keys:** mount `/run/host-services/ssh-auth.sock` to use your Mac's SSH agent. Machines have it already.
- **Certificates** you've added to macOS, and your Mac's **proxy**, count for pulls, pushes and builds. Containers' connections to web servers go through the proxy as well. `proxies` in `daemon.json` replaces the Mac's.

`firdock debug web` opens a shell in a container, also in one that has none, like those made from `scratch` or a distroless image. It brings curl, ss, tcpdump, strace and an editor along, is in the container's network and among its processes, and has its files in `/container`. Nothing is installed in the container.

Linux machines are full distros that share your Mac folders:

```bash
firdock machine create ubuntu
firdock shell ubuntu
firdock shell ubuntu uname -a
```

To use them with `ssh`, `scp`, `rsync`, Ansible or an editor's remote mode, run `firdock setup ssh` once. It makes a key of its own and adds one line to `~/.ssh/config`, which `firdock setup --undo ssh` takes out again:

```bash
ssh ubuntu@firdock
```

- `ssh root@ubuntu@firdock` is another user, `ssh firdock` the default machine. Programs that want a host name take `ubuntu.firdock`, and editors list your machines under these names.
- Nothing has to be installed in a machine, except `rsync` for `rsync`. Port and agent forwarding work as usual.
- No server waits and no port is open. The `firdock` command asks for a server inside the machine, for that one connection.

Add `--arch amd64` for an x86 machine through Rosetta, and `--platform linux/amd64` for x86 containers. arm/v7, arm/v6, 386, ppc64le, riscv64 and s390x run through QEMU, much slower.

Kubernetes is one command, and nothing of it runs or takes memory before that:

```bash
firdock k8s start
firdock kubectl get pods -A
```

In the app it's a button (⌘7). Its page then lists the cluster's pods and services by namespace, with their logs, what happened to them and where your Mac reaches them.

It's [k3s](https://k3s.io) on Docker, so images you've built are there without a registry. Services of type `LoadBalancer`, `NodePort`s and `Ingress` answer on `localhost`. `firdock k8s kubeconfig --merge` adds it to your own kubeconfig, and `--unmerge` takes it out. The first start downloads 85 MB into the VM. An empty cluster takes about 200 MB more memory and 3 to 4% of a core. `firdock k8s stop` keeps everything, and `delete` removes it.

Copy your work from OrbStack or Docker Desktop. See the sizes first, because a selection that doesn't fit the Mac's free disk with a 5 GB margin is refused:

```bash
firdock import --dry-run
firdock import --only myproject --start
```

- `--from orbstack`, `--from docker` or `--from <socket>` picks the source. `--images`, `--volumes` and `--containers` limit the kinds, and `--only` picks containers, images, volumes or Compose projects. `--json` prints one JSON object per line.
- The source is never changed, apart from temporary helper containers that are removed afterwards, and `alpine:3.23` if it had to be pulled for them, removed too. Anything Firdock already has is skipped, so running it again is safe.
- Containers are created but not started. `--start` starts the newly imported ones that are running on the source. Files written inside a container, outside any volume, aren't copied.
- A volume in use by a running container can copy inconsistently. You get a warning, and nothing is stopped for you.

## Settings

They're in the app (⌘,), or `firdock config`. A `FIRDOCK_*` variable wins over the file, `~/.firdock/config.json`. A setting that makes no sense never keeps the VM from starting: it falls back to the default, and `firdock status` says so.

| Setting | Variable | Default |
| --- | --- | --- |
| `cpus` | `FIRDOCK_CPUS` | All cores |
| `memory_gib` (maximum) | `FIRDOCK_MEMORY_GIB` | Half of RAM, up to 8 |
| `disk_gib` (sparse, can be made bigger later) | `FIRDOCK_DISK_GIB` | 128 |
| `disk_sync` (`full` or `fsync`, see [Speed](#speed)) | `FIRDOCK_DISK_SYNC` | `full` |
| `idle_secs` (0 never sleeps) | `FIRDOCK_IDLE_SECS` | 90 |
| `network` (`auto`, addresses like `192.168.77.0`, or `shared`, see [Domains](#domains)) | `FIRDOCK_NETWORK` | `auto` |

Docker's own settings replace the built-in `image/daemon.json`. The app and `firdock config docker` check them before they count, and restart only Docker.

## Domains

| Container | Domain |
| --- | --- |
| `docker run --name web` | `web.firdock.local` |
| Compose service | `service.project.firdock.local` |
| `dev.firdock.domains=a.firdock.local,*.b.firdock.local,c.firdock.local@8080` | Custom, wildcard and fixed port |
| `dev.firdock.http-port=8080` | Forces the target port |

The CA key stays inside the VM, and the certificate is name-constrained to `firdock.local`. Web pages find the container's port by themselves, with HTTPS and without.

**Every other port works too, without `-p`**, on macOS 26 and later:

```bash
docker run -d --name db -e POSTGRES_PASSWORD=x postgres
psql -h db.firdock.local -U postgres
```

Since macOS 26 an app can have a network of its own. There Firdock gives each container and Linux machine an address, where all of its ports are open, over TCP and UDP. Only your Mac gets there: no other VM is on that network, and what comes from the Wi-Fi is turned away. A container that's made again with the same name usually keeps its address. The first addresses are from 192.168.215.0 up, whichever your Mac doesn't use. If a VPN needs those, choose others: `firdock config set network 192.168.77.0`.

On macOS 14 and 15, and with `network` set to `shared`, all VMs of all apps share one network, and names lead to web pages only.

## Test

Run the tests against Firdock Dev:

```bash
target/release/firdock start
```

```bash
./scripts/e2e.sh
```

```bash
./scripts/e2e-mac-files.py
```

```bash
./scripts/e2e-machines.sh
```

What else there is, each with what it checks in its first lines:

| Script | Looks for |
| --- | --- |
| `e2e-compat.sh` | What other tools expect of Docker: old clients, swarm, its socket by its Mac path |
| `e2e-engine.sh` | What our changes to Docker's engine could break |
| `e2e-k8s.sh` | Kubernetes. It downloads k3s into the VM the first time |
| `e2e-robust.sh` | Crashes, full disks, taken ports and damaged files. It starts VMs of its own |
| `e2e-setup.sh`, `e2e-mac-settings.sh` | Setup and undo, the Mac's proxy, certificates and SSH keys, all with stand-ins for macOS |
| `e2e-ui.sh`, `e2e-ui-actions.py`, `e2e-ui-activity.py`, `e2e-ui-voice.py` | The app, driven without a window, and what VoiceOver finds in it. Build it with `cargo build --features drive` in `ui`. `PATIENCE=4` gives a busy Mac more time |

This one builds a VM of its own, records every write to its disk, and cuts the power at 200 points:

```bash
./scripts/e2e-power-cut.sh
```

## Speed

Measured on an M2 Pro at default settings, November's build against December's, with the app closed. CPU is a share of one core. Idle and health check rows are the average of two 15-second samples with nginx, Postgres and Redis running. They were taken before the VM got its own kernel, which used slightly less in a direct comparison. The last seven rows compare the morning of December 26 with the evening of December 27.

| | Before | Now |
| --- | --- | --- |
| Docker started, no containers, CPU (one sample) | 1.14% | 0.17% |
| Idle, CPU | 1.24% | 0.92% |
| Idle, wakeups per second | 112 | 54 |
| Idle with one 5-second health check, CPU | 9.9% | 3.0% |
| Idle with the app's window open, CPU of the VM (both with the new engine, one sample) | 4.8% | 0.75% |
| Nothing running for 90 seconds | VM keeps running | VM is off |
| First Docker command from off | about 1.9 s | about 0.9 s |
| A program suddenly filling 2.5 GB | 2.9-9.3 s, frozen for up to 6 s | 0.2-0.9 s, no noticeable pause |
| VM ready | 0.5 s | 0.36 s |
| Reading from a published port | 5 Gb/s | 41 Gb/s straight to the VM (see below), 5.6 Gb/s otherwise |
| Another client's paused download | Froze Docker and every port | No effect |
| `docker run --rm alpine true` | 558 ms | 34 ms |
| `docker run -d` and `docker rm -f` | 586 ms | 89 ms |
| `docker run -p` with nginx, and `docker rm -f` | 783 ms | 99 ms |
| `docker compose up` with three services | 956 ms | 212 ms |
| `docker compose down` | 578 ms | 170 ms |
| `docker build` with four steps | 3.5 s | 0.77 s |
| Written to the disk per `docker run --rm` | 1.8 MB, 88 flushes | 80 KB, next to no flushes |

- **Sleep.** After 90 seconds with nothing running, nobody connected and no machine on, the VM stops and only the daemon stays, with about 2 MB. The next request starts it again. While asleep, `docker ps` and `docker ps -a` are answered from what's known, and an open event stream just waits. `FIRDOCK_IDLE_SECS` changes the wait, and 0 turns sleeping off.
- **Docker is never polled.** The guest follows its events, asks only about the container that changed, and pushes its state to the Mac (`crates/agent/src/state.rs`). The app reads that from the daemon (`state`, `containers`, `lists` and `watch` on the control socket). Only its Activity page and the open menu ask for CPU and memory, every 2 seconds, and only while you see them. Listing containers makes Docker read every image's manifest again, about 60 ms of CPU for four containers, so never do it on a timer.
- **containerd has its own config** (`image/containerd.toml`). Started by Docker it can't be configured, and it then wakes the VM about ten times a second for Kubernetes parts nobody uses.
- **Boot.** Every driver a start needs is part of the kernel (`image/kernel/firdock.config`), so there's no first boot stage and nothing to load. The tests check that no device is left without a driver.
- **Docker waits for the disk once per answer.** It flushes after every step of its bookkeeping, about 90 times for one `docker run`, at 4 to 5 ms each. The VM's kernel only keeps those steps in order (`image/kernel/patches/21`), and the agent holds back whatever Docker says until everything before it is on disk (`crates/agent/src/late.rs`). So what Docker has confirmed survives a power cut: in the last 400 simulated ones (`scripts/e2e-power-cut.sh`) nothing was lost. With a flush at every step it was 100 of 200, because Docker doesn't flush the folders it renames files in. What containers flush themselves is flushed right away, as before. If your own `daemon.json` opens another way to Docker (`hosts` or `containerd`), nothing is held back and every step waits again.
- **`docker run --rm` doesn't wait for what nobody will miss** (`crates/agent/src/door.rs`). Docker deletes such a container when it ends, and also when it finds one after a power cut. So answers about it don't wait for the disk, unless it can write to a volume. And the command returns when the container has ended: removing it takes some 15 ms more, and only requests that could notice wait for that.
- **Docker's engine is our own build** (`image/moby`), version 29.10.2 with 18 small patches, and containerd 2.4.4 with three. Docker asked containerd 164 things for one `docker run --rm alpine true` and did most of its work twice. That takes 15 ms and half of its CPU time off a run, and 40 MB of memory off an idle engine. Nothing in it remembers an old answer. `scripts/e2e-engine.sh` looks for what this could break.
- **crun starts the containers**, in a third of the time `runc` needs. That's about 18 ms less for a `docker run`, 10 ms less for a `docker exec`, and half the CPU for every health check. Of 105 cases compared side by side, 94 were identical and the others differed only in wording or in how `/dev` looks. We build version 1.32 ourselves (`image/Dockerfile`), because older ones gave `--pid=host` containers a process namespace of their own, and patch it so `docker run` ends with 126 and 127 when it should. `--runtime runc` still works, containers made with `runc` keep it, and so does everyone with a `daemon.json` of their own that doesn't name crun.
- **A shim is always waiting** (`crates/shim`). containerd runs one next to each container, a Go program that needs 3 ms to get going, and once more after the container's end. The spare one takes about 3.5 MB.
- **A container's network goes without a wait.** Linux waited twice, 5 to 30 ms each, until nothing could use the network device any more (`image/kernel/patches/22`).
- **`FIRDOCK_DISK_SYNC=fsync`** makes each flushed write in a container about 13 times faster, which databases notice and `docker run` hardly does. It weakens one protection: if the Mac loses power suddenly, the last flushed writes can be lost, and in the worst case the VM's disk needs repair. `full` waits for the drive every time. Lima, Kiri and Apple's container tool use `fsync`.
- **Published ports** go straight to the container over the VM's own address when macOS allows it (System Settings > Privacy & Security > Local Network), and over vsock otherwise. The VM's half is measured above with `curl`. The daemon's half hasn't been tested yet, because macOS has to be told to allow it first.
- **vsock needs `relay::tunnel`** (`common/relay.rs`). macOS serves all of a VM's vsock connections from one queue, so a connection nobody reads stops every other one.

### Mac folders

Microseconds per file for 4,000 small files in a mounted Mac folder:

| | Before | Now | macOS itself |
| --- | --- | --- | --- |
| Create and write | 327 | 179 | 69 |
| Read, first time | 216 | 110 | 22 |
| Read again | 198 | 5 | 14 |
| Read again after a pause | 211 | 10 | 22 |
| Look at (`stat`) after a pause | 46 | 3 | 5 |
| Look for a file that isn't there | 36 | 4 | 1 |
| Append | 197 | 96 | 28 |
| Save by renaming | 556 | 397 | 162 |
| Delete | 159 | 140 | 41 |

A container reads a file from the VM's memory if it has been read before, without asking the Mac. That's safe because the Mac says what changes, within about 10 ms, or some more while it's very busy with files:

- `crates/firdock/src/watch.rs` follows the folders that containers really have mounted, and passes each change on to the kernel (`image/kernel/patches`), which forgets what it had cached and tells file watchers.
- **A Docker command finds every change made before it.** Until those have been reported, the kernel trusts nothing it has cached. The same goes for a new connection to a published port, except in a constant stream of them. If the Mac is so overloaded that the VM doesn't confirm this within 5 seconds, the command goes ahead, and the log says so.
- macOS reports what's written to a file only when the file is closed. Files that a program on the Mac keeps open, like logs and databases, are found and watched one by one (`writers.rs`), so `tail -f` works.
- What can't be watched isn't trusted for longer than a second, as in Docker's own VMs: network drives, files with several hard links, containers that mount all of `/Users`, and everything while a Linux machine is running.

`scripts/e2e-mac-files.py` changes files in every way we could think of and compares what containers see.

## Memory

Measured idle on an M-series Mac, with nothing running, as the footprint macOS charges:

| Part | Memory |
| --- | --- |
| VM asleep | 0 MB |
| VM, before Docker is first used | 163 MB |
| VM, after Docker has started | 252 MB |
| VM, with nginx, Postgres and Redis running | 395 MB |
| `firdock daemon` | 14 MB, or 2 MB asleep |
| App, window open (November's build) | 74 MB |
| App, window closed (November's build) | 64 MB |

- **The VM starts small and grows when needed.** Linux boots with 384 MB. When a program would have to wait for memory, the kernel adds 128 MB or more within a few milliseconds, up to `FIRDOCK_MEMORY_GIB`. Programs are told about all of it from the start, so Java and databases size themselves as usual. Setting up all 8 GB at boot would cost 145 MB alone.
- Docker starts on its first request, which takes about 0.6 s. Containers with a restart policy bring it up at boot instead. Opening the app's window starts it only if the app doesn't know yet what there is.
- **Cold memory is compressed** (zram) instead of making the VM grow. If programs spend over half their time waiting because what they use keeps being compressed, the guest's agent adds memory too.
- **No read-ahead beyond 32 KB** on the VM's disks, so Docker's own programs aren't read into memory in full.
- macOS never takes back memory the VM has touched, even after it is freed inside Linux (saving and restoring the VM re-commits all of its RAM, which was worse). So **memory stays high after a spike until the VM stops**, which it does after 90 seconds with nothing running. If something is still connected then, it restarts instead, and the memory goes back to the idle numbers above.
- The app is optional: quit it and the engine keeps running.
- Tuning: `FIRDOCK_KERNEL_ARGS_EXTRA="mem=640M firdock.swappiness=60"` changes the memory at boot and the swappiness for one start.

## Known gaps

- **Small files in Mac folders:** creating files still takes three trips to macOS each. November's comparison had OrbStack 2.4x faster at that, and it hasn't been repeated.
- **Owners in Mac folders** last: `chown` is kept with the file. But if a file is changed with `chmod`, `ditto` or a plain `cp` on the Mac while the VM is off, its owner is lost. `ls -l` on the Mac shows a `T` on files with a stored owner.
- **Domains:** on macOS 14 and 15, HTTP and HTTPS only. There, other ports need `-p`.
- **Ports 28080 and 28443** can't be published, because Firdock's own proxy uses them in the VM.
- **Many ports:** publishing 500 at once takes about 12 seconds.
- **Kernel:** there's no fentry tracing and no `/dev/kvm`.
- **Emulation:** x86 Elasticsearch from 8.15 doesn't start under Rosetta. Use its arm64 image.
- **Machines:** NixOS isn't supported, and cloning copies every file, which takes 12 seconds and more for a machine with 80,000 files.
- **Kubernetes:** network policies aren't enforced, and there's no metrics server. Helm hasn't been tried.

What was tried with real projects is in [docs/compatibility.md](docs/compatibility.md), and what was broken on purpose in [docs/robustness.md](docs/robustness.md).

## License

[Apache-2.0](LICENSE). Some parts have other licenses, which [NOTICE](NOTICE) lists.

## Credits

The VM runs Linux (GPL-2.0-only) with patches from [Kiri](https://github.com/libracoder/kiri), whose rules for reporting file changes (Apache-2.0) `watch.rs` follows, and with our own. See [image/kernel](image/kernel/README.md). Containers are started by [crun](https://github.com/containers/crun) (GPL-2.0-or-later) with small patches. Docker's engine and containerd (Apache-2.0) are built with the changes in [image/moby](image/moby/README.md). [QEMU](https://www.qemu.org) (GPL-2.0) runs programs for other processors. [OpenSSH](https://www.openssh.org) (BSD) lets `ssh` into machines, with a small patch.

The app uses GPUI (Apache-2.0) with Firkit's fixes, Cal Sans (OFL), Solar icons (CC BY 4.0), and brand logos from SVG Logos (CC0), Devicon (MIT) and Simple Icons (CC0), regenerated with `scripts/gen-logos.py`. Brand names and logos belong to their owners. Licenses are in `ui/assets` and `ui/vendor/gpui`.
