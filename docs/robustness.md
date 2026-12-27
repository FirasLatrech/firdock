# What a developer's Mac does to Firdock

Tried on December 27, 2026, on an M2 Pro with 16 GB, each in a VM of its own, first with the build of that morning ("before") and then with the changes ("now"). `scripts/e2e-robust.sh` repeats most of it in about five minutes. The Mac's full disk was a small disk image that stood in for it.

## Data

| Tried | Before | Now |
| --- | --- | --- |
| The Mac's disk runs full while containers save | Docker's disk went read-only and stayed so when there was space again, until a manual stop and start. `firdock status` said "running". **In 5 of 7 rounds, files whose saving had been confirmed were full of zeros afterwards.** ext4 trims what was deleted (`discard`), also when the deletion never reached the disk | Containers hear "no space left on device" before the Mac's disk is full, and go on when there's space again. `status` says what's wrong. If another program takes the last byte, Docker's disk still goes read-only, but Docker starts again by itself when there's space. Nothing confirmed was lost in 6 rounds. The agent does the trimming now, each time after a commit that worked |
| Linux in the VM panics in the first session of a new data folder | It started over, still with the order to format its disk. mkfs asked whether it should, and nobody could answer. Docker commands hung for ever | A disk with something on it is never formatted. A new VM is there within seconds, with everything on it |
| The drive is pulled right after `docker load` said "Loaded image" | The image was listed, but its programs were empty files ("exec format error"), 3 of 3 times | **The same.** See "Not solved" |
| Docker's own disk is full | Programs got the error, Docker could still clean up. Nobody was told, and the size was fixed at the first start | `status` tells. `FIRDOCK_DISK_GIB` with a larger number makes the disk larger, without a new one |
| A damaged data disk | "VM stopped during boot" | "Docker's disk is damaged ... To repair it: firdock repair", which keeps the old one. Tried with a destroyed first block and with damaged file tables |
| Deleted images and volumes | Space went back to the Mac | Still does, within about a second. After deleting a container it can take 30 seconds |

## Crashes

| `kill -9` of | Before | Now |
| --- | --- | --- |
| the VM's process, or the VM ends | Firdock was off until somebody noticed | Containers with a restart policy are back after 4 seconds. `status` says when and why. After 3 times in 10 minutes it stays off and says so |
| Linux in the VM (panic, forced restart) | `status` said "running", open commands hung for ever, ports stayed as they were | As above, noticed with the next command or within 30 seconds |
| the daemon | Off, `firdock start` works, data is there | The same |
| dockerd | Containers with `unless-stopped` stayed stopped (Docker takes them for stopped by hand) | They come back |
| containerd | A container that ended meanwhile stayed "Up", and who waited for it waited for ever | It ends after 15 seconds |
| a container's shim | The container ends, and its restart policy applies | The same |
| the agent | As for the VM | As for the VM |
| the VM's DHCP client and dnsmasq | Gone until the next start. The VM's address runs out after an hour | Started again after 2 seconds |

## Commands and files

| Tried | Before | Now |
| --- | --- | --- |
| Two `firdock start` at once | The second failed: "another Firdock daemon is already running" | Both succeed |
| `start` during a `stop` | "Already running", and then it was off | It runs |
| The sockets are deleted while it runs | `status`: "stopped", `stop`: "Not running", and the VM ran on | `status` says so, and `stop` works |
| A mistake in `daemon.json` | Every Docker command hung without a word (given up after 90 seconds) | The command fails within 2 seconds and names the file and the mistake. It works again as soon as that's corrected |
| An empty `mac` file or disk file, as a start on a full disk leaves them | It never started again | They're replaced |
| VM files missing, cut off or damaged | "Internal Virtualization error" and the like | Which file, and to reinstall the app |
| A data folder with too long a path, not writable, a file, on exFAT, or on a drive that isn't connected | Raw errors | What's wrong and what to do |
| The drive with the data folder is unplugged | The daemon and the VM ran on, unreachable | Both end, and it starts when the drive is back |
| Two data folders with the same disk | macOS refuses it, with a message nobody understands | The same, in plain words |
| Data from November's version, also with the app swapped under a running daemon | Works | Works |
| Back to November's version | Containers made by the newer one don't start, because they name `crun`. All else works | The same |

## Ports

| Tried | Before | Now |
| --- | --- | --- |
| `docker run -p` with a port another program on the Mac has | It succeeded, and `localhost` led to the other program | It fails at once and names the program, with `--rm`, with `-d` and with Compose too |
| A container that starts by itself with such a port | The same, without a word | `status` names the port and the program. It gets the port 2 seconds after it's free |
| 500 published ports | 12 seconds to publish, 15 to 20 to remove. dockerd runs `iptables` for each one | The same |

## Sleep and long use

| Tried | Result now |
| --- | --- |
| The VM frozen for 40 seconds, with idle connections open | All of them go on. A request from meanwhile is answered at once. After about a minute macOS ends such a VM, and Firdock starts a new one |
| The VM's clock behind, as after the Mac's sleep | Right again at once, and the address is asked for again. Before, it took up to 30 seconds. A real sleep of the Mac couldn't be tried |
| Requests that arrive just while the VM goes to sleep | 8 of 8 answered |
| 2,000 container runs, 200 Compose projects up and down, 300 open connections nobody reads, 1 GB of logs with a reader that's stuck | No failure, and no growth in memory, open files, threads, mounts or network rules, neither on the Mac nor in the VM |
| 2,000 stopped containers and 1,000 images | `docker ps -a` takes 4 seconds, Docker's start 7. That's Docker itself |
| Logs on the Mac | They had no limit and no times. Now each is put aside at 2 MB, and the last VM's console log is kept |

`docker run` (51 and 53 ms at best) and the start (593 and 587 ms, median of 20) are as fast as before.

## Not solved

- ext4 in the VM's kernel (6.18.71, and Linux in general) trims deleted blocks even when the deletion couldn't be written. The agent goes around that. The proper fix is one line in `ext4_process_freed_data()` (`fs/ext4/mballoc.c`): `if (test_opt(sb, DISCARD) && !is_journal_aborted(sbi->s_journal))`. Until then the data disk must not be mounted with `discard`.
- **An image Docker has just confirmed can lose its files in a power cut** (tried by pulling the drive; seen with the old build too). The likely reason is that Docker unpacks images without waiting for the disk. Flushing the disk before Docker's last word about a load didn't help in 3 tries, so that isn't in, and the reason isn't proven. Removing the image and pulling it again repairs it.
- Publishing and removing hundreds of ports is slow, because dockerd runs `iptables` for each one.
