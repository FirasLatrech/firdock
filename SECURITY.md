# Security

## Reporting a problem

Please don't open an issue for it. Use [Report a vulnerability](https://github.com/FirasLatrech/firdock/security/advisories/new) instead, which only the maintainers can read. Say which version you use, what someone could do, and how to see it for ourselves.

Fixes go into the newest version only. The app offers it by itself.

## What matters most

- Something in a container or a Linux machine that gets to files, keys or programs of the Mac that nobody gave it.
- Another computer, or another app's virtual machine, that reaches containers which weren't published for it.
- An update that installs without being signed with Firdock's key.
- What `firdock setup` does with an administrator's password.

A container started with `--privileged`, or with Docker's socket, controls the whole VM. That's how Docker works, and not a flaw in Firdock.

## What's inside

Firdock comes with Linux, Docker's engine, containerd, crun, OpenSSH and packages of Alpine Linux. Their fixes reach you with an update of Firdock. The release script compares them with what's current, and stops if one is behind.
