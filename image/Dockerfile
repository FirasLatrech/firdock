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

# ssh, scp, rsync and editors get into machines through this server, which is started inside the machine for one
# connection (crates/agent/src/ssh.rs). It has to run in any distribution, so it's linked statically, and it does
# without OpenSSL: every ssh of the last ten years knows the ciphers it brings itself.
# Watch https://www.openssh.org/security.html for security fixes.
FROM alpine:3.23 AS openssh
RUN apk add --no-cache build-base linux-headers patch
ADD --checksum=sha256:9ae44872090cf2f06b3cf9ff147e7f16f309671340763ed2f99248398ae29d5b https://cdn.openbsd.org/pub/OpenBSD/OpenSSH/portable/openssh-10.6p2.tar.gz /
COPY image/openssh-*.patch /
RUN tar -xzf /openssh-10.6p2.tar.gz && cd /openssh-10.6p2 && cat /openssh-*.patch | patch -p1 \
    && ./configure --without-openssl --without-zlib --without-shadow --with-privsep-user=nobody --with-privsep-path=/opt/firdock/ssh/empty \
        --prefix=/opt/firdock/ssh --sysconfdir=/opt/firdock/ssh --libexecdir=/opt/firdock/ssh --with-xauth=/usr/bin/xauth \
        --with-default-path=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
        --disable-lastlog --disable-utmp --disable-utmpx --disable-wtmp --disable-wtmpx \
        --with-cflags="-O2 -include stdlib.h" --with-ldflags=-static >/dev/null \
    && make -s -j"$(nproc)" sshd sshd-session sshd-auth >/dev/null && strip sshd sshd-session sshd-auth \
    && mkdir -p /ssh/empty /ssh/keys && cp sshd sshd-session sshd-auth LICENCE /ssh/

FROM alpine:3.23 AS rootfs
# runc stays for containers that were made with it, and for machines.
RUN apk add --no-cache docker-engine containerd runc json-c dnsmasq curl coreutils tar iptables ip6tables e2fsprogs \
      git iproute2 util-linux ca-certificates kmod pigz xz \
    && mkdir -p /mnt/mac /mnt/firdock /mnt/rosetta /opt/firdock/bin /data /Users /Volumes /private /var/lib/docker /var/lib/containerd /etc/docker \
    && ln -s /private/var/folders /var/folders \
    && rm -rf /var/log /var/tmp /var/cache/apk/* \
    && mkdir -p /var/log /var/tmp
COPY --from=crun /crun-1.32/crun /usr/bin/crun
COPY image/daemon.json /etc/docker/daemon.json
COPY image/containerd.toml /etc/containerd/config.toml
COPY --chmod=755 image/udhcpc.script /usr/share/udhcpc/firdock.script
COPY --chmod=755 image/firdock-init /sbin/firdock-init
COPY --chmod=755 target/guest/release/firdock-agent /opt/firdock/bin/firdock-agent
COPY --from=openssh /ssh /opt/firdock/ssh
COPY --chmod=644 image/sshd_config /opt/firdock/ssh/sshd_config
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
