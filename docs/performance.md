# How fast it is, and why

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

- **Sleep.** Once idle, a VM with a macOS memory footprint of 1 GiB or more sleeps after 10 seconds. Smaller VMs and those whose footprint is unknown wait 90 seconds. Only the daemon stays, with about 2 MB. While asleep, `docker ps` and `docker ps -a` use the saved lists and an open event stream waits. The next request that needs the VM starts it again. Setting `idle_secs` or `FIRDOCK_IDLE_SECS` chooses a fixed wait, and 0 turns sleep off.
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
- **Memory can stay high after a spike.** Activity shows the VM's macOS memory footprint, which can include compressed memory and pages freed inside Linux. The VM gives this memory back when it stops. If a client stays connected after doing work, the idle VM can restart to release memory. Docker applies its restart policies when the engine starts.
- The app is optional: quit it and the engine keeps running.
- Tuning: `FIRDOCK_KERNEL_ARGS_EXTRA="mem=640M firdock.swappiness=60"` changes the memory at boot and the swappiness for one start.
