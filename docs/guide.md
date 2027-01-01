# Using Firdock

## First steps

Open Firdock from Applications and follow the first sheet. It asks before each step, shows whether it worked, and Settings (⌘,) can undo all of it: the Docker context, the commands in your terminal, `*.firdock.local` with trusted HTTPS, and starting on login. Then `docker` works in every terminal. Testcontainers and other programs that only look for Docker at `/var/run/docker.sock` find it there once you've turned on "Docker's usual socket" in Settings, or with `firdock setup socket`.

Everything in the app works from the keyboard and with VoiceOver. ⌘K finds containers, images, volumes and commands, and the menus show the other shortcuts. You can pull images, start containers and Compose projects, look into volumes, follow builds, and clean up what nothing uses. Nothing is deleted without a question.

From a terminal the same setup is `firdock setup`, and `firdock setup --undo` puts everything back. The CLI is inside the app: `/Applications/Firdock.app/Contents/MacOS/firdock-cli`, and `"Firdock Dev.app/Contents/MacOS/firdock-cli"` or `target/release/firdock` for Dev, with the `firdock-dev` context.

```bash
firdock start
docker --context firdock run --rm -p 8080:80 nginx:alpine
```

`firdock status` says how it is, what's wrong and what to do. `firdock stop` shuts down cleanly, `firdock restart` starts again, and `firdock repair` repairs a damaged Docker disk and keeps the old one. `firdock version` shows which app, data folder and VM image are used.

### Stop on close

Turn on **Settings → General → Stop on close** or run `firdock config set stop_on_close on`. Closing the last window waits for app jobs to finish, then shuts down the VM and all its containers. Quitting also shuts them down. Minimize or hide the window to leave them running. Updates keep the engine running. This setting is off by default. Use `firdock start` to start the engine again.

## When something goes wrong

If something goes wrong, `firdock report` writes what helps to find out why into one text file: how Firdock is, its settings and the end of its logs, without your name, passwords and addresses. Nothing is sent anywhere. `firdock uninstall` takes Firdock off your Mac and puts back everything the setup has changed, and with `--keep-data` your containers wait for the next time.

## Your Mac, from inside

What your Mac knows works in Docker too:

- **Services on your Mac's `localhost`** are at `host.docker.internal`, over TCP and UDP, from containers, builds and machines.
- **SSH keys:** mount `/run/host-services/ssh-auth.sock` to use your Mac's SSH agent. Machines have it already.
- **Certificates** you've added to macOS, and your Mac's **proxy**, count for pulls, pushes and builds. Containers' connections to web servers go through the proxy as well. `proxies` in `daemon.json` replaces the Mac's.

## A shell in any container

`firdock debug web` opens a shell in a container, also in one that has none, like those made from `scratch` or a distroless image. It brings curl, ss, tcpdump, strace and an editor along, is in the container's network and among its processes, and has its files in `/container`. Nothing is installed in the container.

## Linux machines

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

## Kubernetes

Kubernetes is one command, and nothing of it runs or takes memory before that:

```bash
firdock k8s start
firdock kubectl get pods -A
```

In the app it's a button (⌘7). Its page then lists the cluster's pods and services by namespace, with their logs, what happened to them and where your Mac reaches them.

It's [k3s](https://k3s.io) on Docker, so images you've built are there without a registry. Services of type `LoadBalancer`, `NodePort`s and `Ingress` answer on `localhost`. `firdock k8s kubeconfig --merge` adds it to your own kubeconfig, and `--unmerge` takes it out. The first start downloads 85 MB into the VM. An empty cluster takes about 200 MB more memory and 3 to 4% of a core. `firdock k8s stop` keeps everything, and `delete` removes it.

## Moving in from OrbStack or Docker Desktop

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
| `disk_sync` (`full` or `fsync`, see [Speed](performance.md#speed)) | `FIRDOCK_DISK_SYNC` | `full` |
| `idle_secs` (0 never sleeps) | `FIRDOCK_IDLE_SECS` | Auto, 10 seconds at or above 1 GiB of VM memory, otherwise 90 seconds |
| `network` (`auto`, addresses like `192.168.77.0`, or `shared`, see [Domains](#domains)) | `FIRDOCK_NETWORK` | `auto` |

An explicit sleep time always takes priority. Choose **Auto** or run `firdock config reset idle_secs` to return to automatic timing. The timer starts once the VM is idle. It leaves running containers, machines and builds alone.

While Docker sleeps you can browse the saved lists and Compose services. **Wake Docker** loads logs or details that need the engine. Docker also wakes for commands that need it. With [Docker's restart policies](https://docs.docker.com/engine/containers/start-containers-automatically/), `restart: always` starts a service again on the next engine startup, even after a manual stop. Use `restart: unless-stopped` for services that should stay stopped until you start them again.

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
