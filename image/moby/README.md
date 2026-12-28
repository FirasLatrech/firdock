# Firdock's Docker engine

Docker Engine 29.10.2 and containerd 2.4.4, the versions Alpine 3.25 ships, built by `image/Dockerfile` with the patches here. Everything else (`docker-proxy`, `runc`, `iptables`) comes from Alpine. `docker version` shows a commit that ends in `-firdock`.

It's our own so that `docker run` is quick. Docker asked containerd 164 things for one `docker run --rm alpine true`, and did most of its work twice or for nothing.

Nothing here remembers an answer to give it again later: what Docker says about an image, it has just read.

## Patches

| Docker | What for |
| --- | --- |
| 01 | An image is found by reading its best manifest, not by asking about each one |
| 02, 03 | It's looked up, and its manifest and config are read, once per container |
| 04 | containerd's container is created without a second lease |
| 05 | A manifest or config is read with one question instead of two |
| 06 | `docker run --rm` ends when the process has ended, before its network is taken down (`crates/agent/src/door.rs`) |
| 07 | A new container's filesystem is mounted only if there's something to do in it |
| 08 | A `RUN` step no longer starts the whole of dockerd again to get its network |
| 09 | A container's network is set up while crun creates it, not afterwards |
| 10 | The containers of an image share the layer with their mount points |
| 11 | A network has one firewall rule against direct access, instead of one per container |
| 12 | A removed container's files go with the next collection, a moment later, together with all that's deleted by then |
| 13 | Rules of older Docker versions, which can't be in this VM, aren't looked for |
| 14 | The firewall's chains are set up by one process at the start, not by a hundred |
| 15 | The kernel is asked whether the other firewall backend left something, instead of running `nft` twice |
| 16 | What ended while containerd was away is found, so nothing waits for it for ever |
| 17 | A pulled, loaded or built image has its files on the disk before Docker says it's there, so a power cut can't leave it with empty ones |
| 18 | A download goes on where it stopped when its connection is lost or silent for 20 seconds. Before, a pull waited 150 seconds and then failed |

| containerd | What for |
| --- | --- |
| 01 | Reading 2 KB doesn't take a buffer of 1 MB |
| 02 | Nothing wakes the VM while there's nothing to collect |
| 03 | After a power cut at a bad moment, the first `docker run` works too |

Each file starts with what it changes and why that's safe. Most have a test, which runs with `go test` in the package it changes.

## Update

Docker's security fixes come out about once a month, and this engine only gets them if somebody builds it again. `scripts/versions.py` says when that's due, and `scripts/release.sh` asks it first.

1. Take the versions, commits and Go version that Alpine's `docker` and `containerd` packages use, and put them and the sums of the sources in `image/Dockerfile`.
2. Build. It stops if a patch no longer applies. Then it's easiest in a clone of moby: apply them to the old version with `git am`, `git rebase --onto` the new one, and write them back with `git format-patch --zero-commit --no-signature -N`.
3. Run the tests of the packages that the patches change, `scripts/e2e.sh`, `scripts/e2e-engine.sh` and `scripts/e2e-power-cut.sh`.

## License

Both are under the Apache License 2.0 (`LICENSE`, `NOTICE`), and so are the patches.
