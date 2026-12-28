<p align="center"><img src="docs/images/icon.png" width="120" height="120" alt="Firdock's logo, a ship loaded with containers"></p>
<h1 align="center">Firdock</h1>
<p align="center">Fast, light Docker for your Mac, written in Rust.</p>

<p align="center">
  <a href="https://github.com/FirasLatrech/firdock/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/FirasLatrech/firdock?label=release&color=B70326"></a>
  <a href="LICENSE"><img alt="License: Apache 2.0" src="https://img.shields.io/badge/license-Apache%202.0-B70326"></a>
  <img alt="For macOS 14 and later on Apple Silicon" src="https://img.shields.io/badge/macOS%2014%2B-Apple%20Silicon-555?logo=apple">
</p>

<p align="center">
  <a href="https://github.com/FirasLatrech/firdock/releases/latest"><b>Download</b></a> &nbsp;·&nbsp;
  <a href="https://firaslatrech.github.io/firdock/">Video in HD</a> &nbsp;·&nbsp;
  <a href="docs/guide.md">Guide</a> &nbsp;·&nbsp;
  <a href="docs/performance.md">Speed</a> &nbsp;·&nbsp;
  <a href="docs/compatibility.md">What runs on it</a> &nbsp;·&nbsp;
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

https://github.com/user-attachments/assets/9ac9b5b9-c599-4a3c-9e44-00a462210876

<p align="center"><sub>The launch video, with sound. <a href="https://firaslatrech.github.io/firdock/">Watch it in full HD</a></sub></p>

Firdock runs containers, Compose projects, Linux machines and Kubernetes in a small virtual machine, with a native Mac app around it. You keep using the `docker` command you know. When nothing runs, the virtual machine is off.

<p align="center"><img src="docs/images/containers.webp" width="860" alt="The app with two Compose projects and the logs of all services of one of them"></p>

<table>
  <tr>
    <td width="33%"><a href="docs/images/activity.webp"><img src="docs/images/activity.webp" alt="CPU, memory, network and disk of every container"></a></td>
    <td width="33%"><a href="docs/images/kubernetes.webp"><img src="docs/images/kubernetes.webp" alt="The pods and services of a cluster, with the log of one pod"></a></td>
    <td width="33%"><a href="docs/images/builds.webp"><img src="docs/images/builds.webp" alt="The steps of a build and how long each took"></a></td>
  </tr>
  <tr>
    <td align="center">What each container uses, live</td>
    <td align="center">Kubernetes, one click away</td>
    <td align="center">Every step of every build</td>
  </tr>
</table>

## What you get

- **Docker as you know it.** Docker's own engine, Compose and Buildx. The `docker` command comes with the app if you don't have it.
- **An address for every container.** On macOS 26 `psql -h db.firdock.local` works without `-p`, and `https://web.firdock.local` opens with a trusted certificate.
- **Linux machines.** Ubuntu, Debian, Fedora, Arch and Alpine, with `ssh`, `rsync` and your editor's remote mode.
- **Kubernetes** when you want it, and nothing of it before.
- **Images for Intel** run through Rosetta.
- **Your Mac inside your containers:** folders that tell file watchers about changes, services on `localhost`, SSH keys, certificates and proxies.
- **Works from the keyboard and with VoiceOver.** ⌘K finds everything.
- **Moves in from OrbStack or Docker Desktop:** `firdock import` copies images, volumes and containers.

## Speed

| | On an M2 Pro |
| --- | --- |
| `docker run --rm alpine true` | 34 ms |
| `docker compose up` with three services | 212 ms |
| `docker build` with four steps | 0.77 s |
| First Docker command while it's asleep | about 0.9 s |
| Memory of the VM with Docker started | 252 MB |
| Memory of the VM asleep | 0 MB |

The Mac had nothing else to do. There's no comparison with other apps here, because apart from one test in November (small files in Mac folders, where OrbStack was faster) nobody has measured them side by side. [How fast it is, and why](docs/performance.md) has the rest.

It doesn't get there by skipping the disk: in 400 simulated power cuts, nothing that Docker had confirmed was lost.

## Install

You need a Mac with Apple Silicon and macOS 14 or later. It's tested on macOS 26.

1. Download `Firdock-<version>.dmg` from [Releases](https://github.com/FirasLatrech/firdock/releases/latest), open it, and drag Firdock to Applications.
2. Open Firdock. It isn't signed by Apple yet, so the first time macOS says that it can't check it. Click Done.
3. Open System Settings > Privacy & Security, scroll down, click "Open Anyway" next to Firdock, and confirm with your password.

That's only once. Firdock updates itself from then on, and installs only what's signed with its own key.

The first sheet asks what it may set up: the Docker context, the commands in your terminal, domains with HTTPS, and starting on login. All of it can be undone in Settings, and `firdock uninstall` puts your Mac back as it was.

## Try it

```bash
docker run -d --name web -p 8080:80 nginx:alpine   # http://localhost:8080 and https://web.firdock.local
firdock debug web                                  # a shell with tools, in any container
firdock machine create ubuntu                      # a Linux machine
firdock shell ubuntu
firdock k8s start                                  # Kubernetes
firdock import --dry-run                           # what could move in from OrbStack or Docker Desktop
```

The [guide](docs/guide.md) explains all of this, the settings and the domains.

## What doesn't work yet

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

## Help

- **Something's wrong?** `firdock status` often says what and what to do. Otherwise [open an issue](https://github.com/FirasLatrech/firdock/issues/new/choose) with what `firdock report` writes. It leaves out your name, passwords and addresses.
- **A security problem?** Please [report it in private](SECURITY.md).
- **Want to change something?** [CONTRIBUTING.md](CONTRIBUTING.md) says how to start, and [docs/development.md](docs/development.md) how to build, test and release.

## License

[Apache-2.0](LICENSE). Some parts have other licenses, which [NOTICE](NOTICE) lists.

## Credits

The VM runs Linux (GPL-2.0-only) with patches from [Kiri](https://github.com/libracoder/kiri), whose rules for reporting file changes (Apache-2.0) `watch.rs` follows, and with our own. See [image/kernel](image/kernel/README.md). Containers are started by [crun](https://github.com/containers/crun) (GPL-2.0-or-later) with small patches. Docker's engine and containerd (Apache-2.0) are built with the changes in [image/moby](image/moby/README.md). [QEMU](https://www.qemu.org) (GPL-2.0) runs programs for other processors. [OpenSSH](https://www.openssh.org) (BSD) lets `ssh` into machines, with a small patch.

The app uses GPUI (Apache-2.0) with a few fixes, Cal Sans (OFL), Solar icons (CC BY 4.0), and brand logos from SVG Logos (CC0), Devicon (MIT) and Simple Icons (CC0), regenerated with `scripts/gen-logos.py`. Brand names and logos belong to their owners. Licenses are in `ui/assets` and `ui/vendor/gpui`.
