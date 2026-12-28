# What runs on Firdock

Tried on 27 December 2026 on an M2 Pro with macOS 26, Docker Engine 29.5.2 and Firdock's kernel 6.18.71. Firdock has Docker Engine 29.10.2 since the 28th, and all of its own tests ran again with that. 69 entries work, and only what was really tried is listed.

Databases and other services were written to, restarted and read again, not just started. Tools did their job through Docker's socket. Where nothing else is said, the data was in a Docker volume. When something failed, the same was tried with `--runtime runc` or with stock Docker (`docker:dind`) on the same kernel, to find out whose fault it is.

`scripts/e2e-compat.sh` checks what was fixed.

## Databases, brokers and other services

"In a Mac folder too" means that it also ran with its data in a mounted folder on the Mac.

| Service | Version | Result |
| --- | --- | --- |
| MySQL | 9.7.4.1 | Works |
| MySQL | 8.0.46 | Works |
| MariaDB | 12.3.4 | Works |
| PostgreSQL with pg_stat_statements and uuid-ossp | 18.7 | Works |
| PostgreSQL with pgvector | 17.12 | Works |
| MongoDB | 8.3.18 | Works |
| MongoDB as a replica set, with a transaction | 8.3.18 | Works |
| MongoDB, old | 4.4.30 | Works |
| Redis with append-only file | 8.12.2 | Works, in a Mac folder too |
| Valkey | 8.1.13 | Works, in a Mac folder too |
| Memcached | 1.6.47 | Works |
| Elasticsearch | 8.19.0 | Works |
| Elasticsearch | 7.17.28 | Works |
| Cassandra | 5.0.9 | Works |
| CockroachDB | 25.3 | Works |
| Kafka | 4.1.0 | Works |
| Redpanda | latest | Works |
| RabbitMQ with management | 4.4.2 | Works |
| NATS with JetStream | 2.15.4 | Works |
| ZooKeeper | 3.9 | Works |
| etcd | 3.6.4 | Works, in a Mac folder too |
| Consul | 2.1.1 | Works |
| Vault | 1.13.3 | Works |
| InfluxDB | 2.10.3 | Works |
| DynamoDB Local | latest | Works |
| Qdrant | 1.21.0 | Works, in a Mac folder too |
| Meilisearch | 1.15 | Works |
| Keycloak | 26.4.7 | Works |
| Prometheus | latest | Works |
| Gitea | 1 | Works |

## Tools that use Docker

| Tool | Version | Result |
| --- | --- | --- |
| Testcontainers for Python, as a Mac program would use it | 4.16.0 | Works. **Fixed:** it mounts Docker's socket by its Mac path, which failed |
| Testcontainers for Python, inside a container | 4.16.0 | Works, on the default network and on one of its own. **Fixed:** published ports were refused at 172.17.0.1 |
| Testcontainers for Node, both ways | 12.2.4 | Works: waits for HTTP, logs and health, networks, images built on the spot. Its cleaner leaves nothing behind |
| Dev containers CLI with the Docker feature | 0.93.0 | Works, with a volume, the user's ID and Docker from inside |
| Traefik with the Docker provider | 3.6, 3.5.0 and 2.11 | Work |
| Watchtower | latest | Works: it replaced a container whose image had changed |
| Portainer | 2.45.6 | Works |
| Dozzle | 11.6.7 | Works |
| cAdvisor | 0.62.0 | Works |
| act | 0.2.99 | Works: checkout, a service, outputs, a job in a container |
| Docker-in-Docker | 29.10.2 | Works: networks, ports, memory limits, builds |
| Docker-in-Docker, old | 20.10.24 | Works too, with the old iptables it comes with |
| Loki logging plugin | 3.3.2 | Works |
| buildx with a builder in a container | 0.38.1 | Works: two platforms, push, cache in a registry, OCI folder |
| k3d, with k3s 1.31.5 | 5.8.3 | A cluster with two nodes came up and was ready. Nothing was run in it |

## Docker's own features

| What | Tried |
| --- | --- |
| Terminals | window size from the first moment and after resizing, Ctrl-C, detach keys, attaching again, two terminals at once, pasting 200 KB |
| `docker exec` | input, exit codes 126, 127 and 255, user, folder, environment, `--privileged`, detached, in a paused container |
| Files | `docker cp` both ways with files, folders, tar streams and 300 MB; `commit`, `export` and `import`, `save` and `load`, `diff` |
| Logs | following through log rotation without losing a line, `--since`, `--tail`, drivers `local`, `none` and `syslog`, non-blocking mode |
| Events and statistics | a container's whole life, networks, exit codes, out of memory, `stats` as a stream |
| Lifecycle | restart policies, health checks with start interval, `--init`, stop signals, `update`, `rename`, `wait`, port ranges, `-P` |
| Rights | `--cap-add` and `--cap-drop`, seccomp profiles, `no-new-privileges`, `--read-only`, user namespaces inside, `--device`, `--group-add`, FUSE, TUN, WireGuard, `strace`, eBPF |
| Limits | memory, swap, CPUs, `--cpuset-cpus`, processes, disk speed, `--ulimit`, `--sysctl`, `--shm-size`, locked memory, real-time priority |
| Mounts | volumes with a subpath, volumes that are a folder or a tmpfs, `--mount type=image`, tmpfs options, volumes from another container |
| Networks | IPv6 with and without IPv4, macvlan with and without a parent and on a VLAN, ipvlan L2 and L3, internal, static addresses, aliases, `container:`, MTU, routed mode |
| Firewalls in a container | nftables, `iptables` in both variants, traffic control |
| Filesystems in a privileged container | overlay, ext4, xfs, btrfs and squashfs from an image file |
| Builds | secrets, SSH, cache, bind and tmpfs mounts, heredocs, `--network`, git sources, bake, two platforms, output as folder and tar, cache in a folder, the classic builder, cancelling |
| Compose | `depends_on` with health and completion, `--wait`, secrets, configs, profiles, `include`, `scale`, `watch`, `network_mode: service:`, limits, `run`, `cp`, `events`, `down -v` |
| Swarm | `docker swarm init`, services with replicas, ports in both modes, updates, coming back after a restart. **Fixed:** init needed an address, and ports didn't reach the Mac |
| systemd images | Debian 13, privileged, also with the host's cgroups as Molecule does. Loading kernel modules fails inside, with runc too |

## Hot reload in a Mac folder

From saving a file on the Mac until the server in the container answers with the change, half the saves in place and half by replacing the file.

| Server | Time |
| --- | --- |
| `node --watch`, nodemon, Vite | 0.1 to 0.7 s |
| Next.js, `next dev` | 0.2 to 1.0 s |
| Flask in debug mode, `uvicorn --reload` | 0.5 to 0.9 s |
| PHP | under 0.1 s, 0.8 s the first time |

## What languages see of their limits

| Language | Sees |
| --- | --- |
| Java 21 | half of 512 MB as its heap with `MaxRAMPercentage=50`, and 2 processors with `--cpus 2` |
| Node 24 | the 512 MB limit, and 2 processors |
| Go 1.25 | 2 processors with `--cpus 2` |
| Python 3.13 | wheels like numpy's install and run on Alpine |

## Fixed on the way

| What | Before |
| --- | --- |
| Mounting Docker's socket by its Mac path, which is what `DOCKER_HOST` says | failed: "operation not supported" |
| Programs with an API older than 1.40 | were refused |
| Input for `exec` and `attach` from programs that don't ask for an `Upgrade` | never arrived, so they hung |
| A port published with plain `-p` on the default network, from another container at the gateway | was refused. One published to 127.0.0.1 stays closed, and so does everything for other machines on the Mac's virtual network |
| `docker swarm init` without an address, and the ports of swarm services on the Mac | failed, and didn't answer |
| Publishing port 53, as Pi-hole and AdGuard Home do | failed: Firdock's own DNS server held it |
| Ports of containers on a network without IPv4 | didn't answer on the Mac |
| `host-gateway` | led to the VM instead of the Mac |
| A port that another program on the Mac already has | led to that program, and only the daemon's log said so. Now `docker run` is refused, with the program's name |
| Publishing an SCTP port | the container didn't start. It does now, and the port answers inside the VM. macOS has no SCTP |
| The older `iptables`, which images up to Alpine 3.18 have | found no tables |
| A program for another processor, or a script with Windows line ends | gave JSON and status 1. Now the usual text and 255 |
| Following a container's statistics | wrote four errors a second into the log |

## Still open

| What | Why |
| --- | --- |
| Swarm with `"firewall-backend": "nftables"` in `daemon.json` | Docker refuses it. With the default backend it works |
| Ports 28080 and 28443 | Firdock's own proxy uses them in the VM |
| Sockets made by a Mac program in a mounted folder, like git's file monitor makes | `chown -R`, `chmod -R` and `rm -rf` fail on them in a container, because macOS's file server refuses. `chmod` on a socket that a container made fails too |

## Not settled

| What | Why |
| --- | --- |
| ScyllaDB 6.2 | Started and took data. After a restart it wasn't ready within four minutes, while the Mac was overloaded. Not tried again |
| SQL Server, OpenSearch, ClickHouse, kind, LocalStack, Rails, Laravel, .NET, GitLab runner, Playwright | Not tried |

## Not Firdock's fault

| What | Why |
| --- | --- |
| `docker image prune` stops every pull that is running | Docker 29.5.2 deletes their leases |
| `docker build --no-cache` starts with empty cache mounts | The same in `docker:dind` |
| `RUN --security=insecure` is refused | Docker's default. `builder.entitlements` in `daemon.json` allows it |
| `docker stats` can't be stopped from a script | Docker's command 27.4.1. 29.10.2 is fine |
| MariaDB doesn't use io_uring | Docker's default seccomp profile blocks it |
