# Contributing to Firdock

Bug reports, ideas and pull requests are all welcome.

## Reporting a bug

Open an [issue](https://github.com/FirasLatrech/firdock/issues/new/choose) and add what `firdock report` writes. It has the versions, the settings and the end of the logs, without your name, passwords and addresses. Look through it before you post it all the same. Security problems go [somewhere else](SECURITY.md).

## Changing something

You need a Mac with Apple Silicon, Rust, Xcode, and any running Docker, which builds the image of the VM.

```bash
./scripts/build-image.sh   # once, and after changing something in the VM. The first time takes a while
./scripts/build-app.sh     # makes "Firdock Dev.app" in this folder
```

Firdock Dev has data, ports and a Docker context of its own, so it runs next to Firdock and leaves it alone. [docs/development.md](docs/development.md) has the details.

Where things are:

| Folder | What's in it |
| --- | --- |
| `crates/firdock` | The daemon and the command: the VM, ports, Mac folders, setup |
| `crates/agent` | What runs in the VM and looks after Docker, domains, machines and Kubernetes |
| `ui` | The app |
| `image` | The VM: its kernel, Docker's engine with our patches, and what's installed |
| `scripts` | Building, testing and releasing |

## Testing

```bash
cargo test -p firdock
```

The tests of whole features need a running VM. Give it a folder of its own, so your containers stay out of it:

```bash
export FIRDOCK_HOME=/tmp/firdock-test
target/release/firdock start
./scripts/e2e.sh
```

[docs/development.md](docs/development.md#test) lists the other suites and what each looks for.

## Pull requests

- One change each, with a sentence on why.
- Say what you tested, and on which macOS.
- A fix comes with a test that fails without it, if that's possible.
- Anything that could weaken what survives a power cut has to say so plainly. Safe is the default here, also when it's slower.

By contributing you agree that your work is under the [Apache License 2.0](LICENSE), like the rest. Patches to Linux and crun are under the licenses of those projects.
