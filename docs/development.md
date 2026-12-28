# Building, testing and releasing Firdock

To build it you need a Mac with Apple Silicon, Rust, Xcode, and any running Docker for the VM's image.

## Two apps: daily and dev

There are two apps that can run side by side:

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
