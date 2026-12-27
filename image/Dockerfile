# Produces the VM's root disk, rootfs.img. Run through scripts/build-image.sh.

# crun starts containers in a third of runc's time. Before 1.32, which Alpine doesn't have yet, it gave containers
# with --pid=host a process namespace of their own. The patches make `docker run` end with 126 or 127 like with runc,
# and try again when the kernel has no memory at the moment, instead of failing.
# Watch https://github.com/containers/crun/releases for security fixes.
FROM alpine:3.23 AS crun
RUN apk add --no-cache build-base json-c-dev libcap-dev libseccomp-dev argp-standalone linux-headers patch pkgconf python3
ADD --checksum=sha256:7ee9404fddd0def1ad6d2e9de9db0e0afb998a14919d9320447122611386b2bb https://github.com/containers/crun/releases/download/1.32/crun-1.32.tar.gz /
COPY image/crun-*.patch /
RUN tar -xzf /crun-1.32.tar.gz && cd /crun-1.32 && cat /crun-*.patch | patch -p1 \
    && ./configure --disable-systemd --disable-dl --enable-embedded-blake3 CFLAGS=-O2 >/dev/null && make -s -j"$(nproc)" >/dev/null && strip crun

FROM alpine:3.23 AS rootfs
# runc stays for containers that were made with it, and for machines.
RUN apk add --no-cache docker-engine containerd runc json-c dnsmasq curl coreutils tar iptables ip6tables nftables e2fsprogs \
      git iproute2 util-linux ca-certificates kmod pigz xz \
    && mkdir -p /mnt/mac /mnt/firdock /mnt/rosetta /opt/firdock/bin /data /Users /Volumes /private /var/lib/docker /var/lib/containerd /etc/docker \
    && ln -s /private/var/folders /var/folders && ln -s /run/firdock/certs.d /etc/docker/certs.d \
    && rm -rf /var/log /var/tmp /var/cache/apk/* \
    && mkdir -p /var/log /var/tmp
# Runs programs for other processors, see crates/agent/src/emulators.rs. x86_64 is for Macs without Rosetta.
RUN apk add --no-cache qemu-arm qemu-i386 qemu-ppc64le qemu-riscv64 qemu-s390x qemu-x86_64
COPY --from=crun /crun-1.32/crun /usr/bin/crun
COPY image/daemon.json /etc/docker/daemon.json
COPY image/containerd.toml /etc/containerd/config.toml
COPY --chmod=755 image/udhcpc.script /usr/share/udhcpc/firdock.script
COPY --chmod=755 image/firdock-init /sbin/firdock-init
COPY --chmod=755 target/guest/release/firdock-agent /opt/firdock/bin/firdock-agent
# Ours stands in front of containerd's shim, see crates/shim.
RUN mkdir -p /usr/libexec && mv /usr/bin/containerd-shim-runc-v2 /usr/libexec/
COPY --chmod=755 target/guest/release/firdock-shim /usr/bin/containerd-shim-runc-v2
RUN ln -s /opt/firdock/bin/firdock-agent /sbin/firdock-agent

FROM alpine:3.23 AS pack
RUN apk add --no-cache e2fsprogs
COPY --from=rootfs / /rootfs
# The kernel's drivers, from scripts/build-kernel.sh.
ADD image/kernel/out/modules.tar /rootfs/
RUN set -e; mkdir /out; \
    rm -f /rootfs/etc/resolv.conf; ln -s /run/resolv.conf /rootfs/etc/resolv.conf; \
    size=$(( $(du -sm /rootfs | cut -f1) * 13 / 10 + 64 )); \
    mke2fs -q -t ext4 -L firdock-root -d /rootfs -m 0 /out/rootfs.img "${size}M"

FROM scratch
COPY --from=pack /out /
