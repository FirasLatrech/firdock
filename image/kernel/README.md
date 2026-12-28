# Firdock's kernel

The Linux kernel that Firdock's virtual machine runs: Alpine's `virt` configuration with the changes in `firdock.config`, and the patches in `patches/`.

It's our own for four things no stock kernel does:

- **Mac folders are fast.** What a container has looked at once is served from the VM's memory, because the Mac reports every change (`crates/firdock/src/watch.rs`).
- **File watchers work.** A change made on the Mac raises the inotify events that Linux raises for its own changes.
- **It starts small.** It boots with 384 MB and adds memory when it's needed.
- **Docker waits for the disk once per answer**, not after every step of its bookkeeping (`crates/agent/src/late.rs`).

It also starts without a first boot stage, because the drivers every start needs are built in.

## Build

```bash
scripts/build-kernel.sh
```

This needs a running Docker, takes about ten minutes the first time, and writes to `image/kernel/out`. `scripts/build-image.sh` runs it when something here has changed.

## Update

Security fixes come out about once a week on [kernel.org](https://www.kernel.org), and this kernel only gets them if somebody builds it again.

1. Put the new 6.18 version and its sum in `version`.
2. Build. It stops if a patch no longer applies, or if a line in `firdock.config` isn't taken over.
3. Run all of the tests in the main [README](../../docs/development.md#test), `scripts/e2e-power-cut.sh` included.

For a new series (6.19 and up), take `alpine-virt.config` from Alpine's kernel of that series first: `/boot/config-*-virt` in the `linux-virt` package.

## Patches

| | From | What for |
| --- | --- | --- |
| 01 | Kiri | Devices reset in microseconds instead of a millisecond each, which starts the VM faster |
| 02 | Kiri | Large packets from the Mac stay in one piece on their way into containers |
| 03 | Kiri | Creating a file its owner can't read works in Mac folders |
| 04, 06 | Kiri | x86 programs run under Rosetta on macOS 14 and 15 |
| 05, 10, 14, 15 | Kiri | inotify events for changes made on the Mac |
| 07, 08, 12, 17 | Kiri | Files in Mac folders belong to whoever looks, until `chown` changes that |
| 09, 11, 13 | Kiri | Truncating and listing work the way Apple's server needs |
| 16 | Kiri | Fewer questions to the Mac, and the lease that lets the VM trust its cache |
| 18 | Firdock | Nothing out of date is ever seen under the lease |
| 19 | Firdock | Cached files open without asking the Mac |
| 20 | Firdock | Memory is added when it's needed |
| 21 | Firdock | What Docker writes stays in order without a flush after every step, and is flushed before it answers |
| 22 | Firdock | A container's network device is deleted without a wait, and created with the one queue it keeps |
| 23 | Firdock | Only threads that run x86 programs pay for x86's order of memory. Before, the first x86 program slowed the whole VM down |
| 24 | Firdock | Containers find the cache of what Rosetta has translated |
| 25 | Firdock | Where Rosetta can't run, QEMU takes over, and a machine that starts doesn't delete the emulators of the others |
| 26 | Firdock | `chown` in Mac folders lasts, moves are told as moves, and large files are read ahead |

Each file starts with where it's from and why it's there. `/proc/kiri-fsnotify` keeps Kiri's name.

## License

Linux and everything in `patches/` are under the GNU General Public License, version 2 only. Whoever gets the kernel must be able to get its source, so `scripts/release.sh` puts it next to the app (`scripts/kernel-source.sh`).
