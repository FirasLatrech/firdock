# OrbStack feature map

Source: https://docs.orbstack.dev/release-notes, read 2026-11-03, covering v2.2.5 back to v0.1.6.
The page was read through a condensing fetch, so check the original before relying on an exact wording.
This map comes from public release notes only. No OrbStack code, assets or branding are reused.

Each phase depends on the ones above it.

## Phase 0: VM foundation

| Feature | Introduced | Likely approach |
| --- | --- | --- |
| Lightweight Linux VM on Apple Silicon | v0.1 | Virtualization.framework from Rust (`objc2-virtualization`) |
| Fast start and stop, clean shutdown, power-loss safety | v0.13 | Guest agent over vsock, journaling filesystem |
| Dynamic disk, reflected in `df` | v0.4 | Sparse disk image, btrfs in the guest |
| Dynamic memory, returned to macOS | v1.7 | The kernel adds memory when needed. It goes back when the VM sleeps |
| CPU and memory limits | v0.6 | VM configuration |
| Move data to an external drive | v0.13 | Configurable data path |
| Time sync after sleep | v1.11.2 | Guest agent resync on wake |

## Phase 1: Docker compatibility

| Feature | Introduced | Likely approach |
| --- | --- | --- |
| `docker.sock` on macOS, Docker context | v0.1 | Host socket proxied to the guest over vsock |
| Compose and buildx | v0.1.8 | Stock client plugins |
| Bind mounts with file watching | v0.8 | Virtio-fs, plus forwarded file events |
| Automatic `localhost` port forwards | v0.1 | Watch Docker events, listen on the host |
| TCP, UDP and IPv6 forwards, specific bind IPs | v0.10.2, v2.1.0 | Port forwarder in Rust |
| `host.docker.internal`, `host-gateway` | v0.1.9, v0.6 | Guest DNS and routing |
| SSH agent forwarding | v0.1.9 | Socket proxy |
| HTTP, HTTPS and SOCKS proxy passthrough | v0.6 | Read macOS proxy settings |
| macOS certificate store in the guest | v0.6.1 | Export and sync CA certificates |
| Engine config editing | v0.6 | `daemon.json` management |
| Volume import, export and cloning | v1.11, v2.0.2 | Host CLI over the Docker API |
| Migration from Docker Desktop | v0.15 | Import through the Docker API |
| Automatic build cache cleanup | v0.15.1 | Scheduled prune |

## Phase 2: Networking and domains

| Feature | Introduced | Likely approach |
| --- | --- | --- |
| Reach containers by IP from macOS | v0.12 | Routed host network |
| `name.orb.local` style domains, wildcards, custom labels | v0.16, v1.4 | Local DNS resolver via `/etc/resolver` |
| Compose domains, per-domain ports | v1.4, v2.2.4 | Docker label watcher |
| Automatic HTTPS with a trusted local CA | v1.1 | Rust TLS proxy (`rustls`, `rcgen`) |
| Container-to-container HTTPS, trust inside containers | v1.8, v1.9 | Inject CA into containers |
| Port forward firewall settings | v2.0.2 | Host listener rules |
| Custom IP range, VPN conflict handling | v0.13, v2.0 | Configurable subnets |

## Phase 3: Linux machines

| Feature | Introduced | Likely approach |
| --- | --- | --- |
| Create and run multiple distros | v0.1 | System containers in the guest, distro image catalog |
| `orb` shell, `-s`, `-w`, `orb run` | v0.1, v0.11.1, v1.5 | Rust CLI and PTY over vsock |
| Built-in SSH server, `machine.orb.local` | v0.5.1, v1.11 | Rust SSH proxy |
| macOS commands from Linux, `macctl`, binfmt | v0.7 | Agent bridge |
| `orb push` and `orb pull` | v0.1 | File transfer through the agent |
| Cloud-init | v1.3 | Pass user data on first boot |
| Rename, clone, import, export | v0.14, v1.10 | Btrfs snapshots and tar |
| Per-machine CPU, memory and disk limits | v2.2.0 | Cgroups and btrfs quotas |
| Isolated machines with no host integration | v2.1.0 | Disable mounts and host routes |

## Phase 4: Files and emulation

| Feature | Introduced | Likely approach |
| --- | --- | --- |
| `~/OrbStack` access from Finder | v0.3, v1.2 | Local NFS export (no FUSE needed) |
| Container, image and volume files from macOS | v0.16.1, v1.2 | Same export, with overlay paths |
| x86 under Rosetta | v0.1 | `VZLinuxRosettaDirectoryShare` and binfmt |
| Other architectures | v1.2 | QEMU user mode via binfmt |

## Phase 5: Kubernetes

| Feature | Introduced | Likely approach |
| --- | --- | --- |
| One-switch cluster with kubeconfig | v0.17 | k3s in the guest |
| Direct access to pods, ClusterIPs and Ingress | v0.17 | Routes through the guest |
| `*.k8s.orb.local`, `cluster.local`, ingress HTTPS | v0.17, v1.3, v1.8.1 | Extends the Phase 2 DNS and proxy |
| Custom kubelet config and API server SANs | v2.0.1, v2.2.0 | k3s configuration |

## Phase 6: Desktop app

| Feature | Introduced | Likely approach |
| --- | --- | --- |
| Containers, Compose groups, images, volumes, networks | v0.5 to v2.0 | Native SwiftUI over a local Rust API |
| Menu bar app, start on login, hide from Dock | v0.11 | `MenuBarExtra`, `SMAppService` |
| Log viewer with search, filter, JSON highlighting | v0.16 to v2.2.4 | Native list view |
| Integrated terminal | v2.0 | Embedded terminal library |
| File manager | v2.0 | Native view over the agent |
| Activity Monitor and `orb top` | v1.11, v2.1.2 | Cgroup stats from the agent, Rust TUI |
| Builds tab | v2.2.3 | BuildKit history API |
| Kubernetes views, context switching | v0.17, v2.2.4 | Kubernetes API client |
| Custom icons and labels | v2.0.2 | Our own `dev.<name>.*` labels |

## Phase 7: Advanced

| Feature | Introduced | Note |
| --- | --- | --- |
| Debug Shell for distroless and stopped containers | v1.5, v1.8 | Nix-style tool mount into the container namespace |
| Sound playback and recording | v2.2.0 | `VZVirtioSoundDevice` |
| USB passthrough | v2.2.0 | Hard: needs a USB/IP style stack over IOKit |
| Containerd image store, CRIU, gVisor | v2.2.0, v1.5 | Engine and kernel config |
| Kernel feature coverage (eBPF, CAN, SCTP, WireGuard, NVMe-oF and others) | ongoing | Custom kernel config |
| Auto-update | v0.1 | Sparkle or similar |
| Shell completions | v1.4, v1.11.3 | `clap_complete` |

## Hard limits

- **Performance parity is not guaranteed.** OrbStack shipped a "new virtualization engine" and a custom file system path in v1.6 (2-10x file system gain). Virtualization.framework and virtio-fs are the realistic start, and they will be slower on heavy bind-mount I/O until tuned.
- **Three years of compatibility fixes are not features.** Much of the changelog is fixes for MongoDB, Elasticsearch, Rosetta edge cases and macOS betas. These can only be found by running the same workloads.
- **Not copied:** licensing and sign-in, MDM, Intel Mac support, and the `orb` and `OrbStack` names and `orb.local` domain, which need our own equivalents.
