# Produces the VM's root disk, rootfs.img. Run through scripts/build-image.sh.

# crun starts containers in a third of runc's time. Before 1.32, which Alpine doesn't have yet, it gave containers
# with --pid=host a process namespace of their own. The patches make `docker run` end with 126 or 127 like with runc,
# and try again when the kernel has no memory at the moment, instead of failing.
# Watch https://github.com/containers/crun/releases for security fixes.
FROM alpine:3.25 AS crun
RUN apk add --no-cache build-base json-c-dev libcap-dev libseccomp-dev argp-standalone linux-headers patch pkgconf python3
ADD --checksum=sha256:7ee9404fddd0def1ad6d2e9de9db0e0afb998a14919d9320447122611386b2bb https://github.com/containers/crun/releases/download/1.32/crun-1.32.tar.gz /
COPY image/crun-*.patch /
RUN tar -xzf /crun-1.32.tar.gz && cd /crun-1.32 && cat /crun-*.patch | patch -p1 \
    && ./configure --disable-systemd --disable-dl --enable-embedded-blake3 CFLAGS=-O2 >/dev/null && make -s -j"$(nproc)" >/dev/null && strip crun

# Docker's engine and containerd, built like Alpine builds them apart from three things: they have the patches in
# image/moby, they leave out drivers that can't work here and Kubernetes, and they aren't position-independent. That
# would cost some 30 MB, because the loader writes to every page with an address in it, 400,000 times for dockerd.
# Keep the versions the same as Alpine's, whose packages everything else comes from, and watch
# https://github.com/moby/moby/releases and https://github.com/containerd/containerd/releases for security fixes.
FROM golang:1.27.5-alpine3.25 AS moby
RUN apk add --no-cache build-base linux-headers nftables-dev patch pkgconf
ADD --checksum=sha256:caf374d29b3436b06a77c6878d305df061aab2c5fbac493f28ca4a5b257f5e5b https://github.com/moby/moby/archive/refs/tags/docker-v29.10.2.tar.gz /moby.tar.gz
ADD --checksum=sha256:2b0627201f26aae996f7b38497be1b1468b15f686a1222be3fd9f6cf1e7fe4f0 https://github.com/containerd/containerd/archive/refs/tags/v2.4.4.tar.gz /containerd.tar.gz
COPY image/moby/docker /patches/docker
COPY image/moby/containerd /patches/containerd
RUN for n in moby containerd; do mkdir /$n && tar -xzf /$n.tar.gz -C /$n --strip-components=1 || exit 1; done \
    && cat /patches/docker/*.patch | patch -d /moby -p1 -F0 -s && cat /patches/containerd/*.patch | patch -d /containerd -p1 -F0 -s
RUN --mount=type=cache,target=/root/.cache/go-build cd /moby && V=github.com/moby/moby/v2/dockerversion \
    && go build -mod=vendor -trimpath -tags "seccomp nri_no_wasm exclude_graphdriver_btrfs exclude_graphdriver_fuseoverlayfs exclude_graphdriver_zfs" \
      -ldflags "-s -w -X $V.Version=29.10.2 -X $V.GitCommit=d47b4722349508a1cdad9fe684a649feedec33de-firdock -X $V.BuildTime=2026-12-10T00:00:00.000000000+00:00" \
      -o /out/dockerd ./cmd/dockerd
RUN --mount=type=cache,target=/root/.cache/go-build cd /containerd && V=github.com/containerd/containerd/v2/version \
    && CGO_ENABLED=0 go build -mod=vendor -trimpath -tags "urfave_cli_no_docs no_cri no_tracing no_btrfs no_devmapper no_zfs" \
      -ldflags "-s -w -X $V.Version=v2.4.4 -X $V.Revision=575b6ec1f834632945ce544c157809932e75af95-firdock -X $V.Package=github.com/containerd/containerd/v2" \
      -o /out/containerd ./cmd/containerd

# ssh, scp, rsync and editors get into machines through this server, which is started inside the machine for one
# connection (crates/agent/src/ssh.rs). It has to run in any distribution, so it's linked statically, and it does
# without OpenSSL: every ssh of the last ten years knows the ciphers it brings itself.
# Watch https://www.openssh.org/security.html for security fixes.
FROM alpine:3.25 AS openssh
RUN apk add --no-cache build-base linux-headers patch
ADD --checksum=sha256:16f91007ae0b9730bafaa2d5f2ecf085e03e815d2c4283c325b4bfbb20d12460 https://cdn.openbsd.org/pub/OpenBSD/OpenSSH/portable/openssh-10.7p1.tar.gz /
COPY image/openssh-*.patch /
# -F0: the patch decides who logs in, so it mustn't end up a few lines off when their code moves.
RUN tar -xzf /openssh-10.7p1.tar.gz && cd /openssh-10.7p1 && cat /openssh-*.patch | patch -p1 -F0 \
    && ./configure --without-openssl --without-zlib --without-shadow --with-privsep-user=nobody --with-privsep-path=/opt/firdock/ssh/empty \
        --prefix=/opt/firdock/ssh --sysconfdir=/opt/firdock/ssh --libexecdir=/opt/firdock/ssh --with-xauth=/usr/bin/xauth \
        --with-default-path=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
        --disable-lastlog --disable-utmp --disable-utmpx --disable-wtmp --disable-wtmpx \
        --with-cflags=-O2 --with-cflags-after="-include stdlib.h" --with-ldflags=-static >/dev/null \
    && make -s -j"$(nproc)" sshd sshd-session sshd-auth >/dev/null && strip sshd sshd-session sshd-auth \
    && mkdir -p /ssh/empty /ssh/keys && cp sshd sshd-session sshd-auth LICENCE /ssh/

FROM alpine:3.25 AS rootfs
# runc stays for containers that were made with it, and for machines.
RUN apk add --no-cache docker-engine containerd runc json-c dnsmasq curl coreutils tar iptables ip6tables nftables e2fsprogs \
      git iproute2 util-linux ca-certificates kmod pigz xz strace tcpdump \
    && mkdir -p /container /mnt/mac /mnt/firdock /mnt/rosetta /opt/firdock/bin /data /Users /Volumes /private /var/lib/docker /var/lib/containerd /etc/docker \
    && ln -s /private/var/folders /var/folders && ln -s /run/firdock/certs.d /etc/docker/certs.d \
    && rm -rf /var/log /var/tmp /var/cache/apk/* \
    && mkdir -p /var/log /var/tmp
# Runs programs for other processors, see crates/agent/src/emulators.rs. x86_64 is for Macs without Rosetta.
RUN apk add --no-cache qemu-arm qemu-i386 qemu-ppc64le qemu-riscv64 qemu-s390x qemu-x86_64
COPY --from=crun /crun-1.32/crun /usr/bin/crun
COPY --from=moby /out/ /usr/bin/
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
# Where Kubernetes insists on having its files (crates/agent/src/k8s.rs). They lead nowhere until there's a cluster.
RUN ln -s /data/k8s/etc /etc/rancher && ln -s /data/k8s/kubelet /var/lib/kubelet && ln -s /run/cni /var/lib/cni \
    && ln -s /data/k8s/cni /etc/cni && ln -s /data/k8s/cni /opt/cni

FROM alpine:3.25 AS pack
RUN apk add --no-cache e2fsprogs
COPY --from=rootfs / /rootfs
# The kernel's drivers, from scripts/build-kernel.sh.
ADD image/kernel/out/modules.tar /rootfs/
RUN set -e; mkdir /out; \
    rm -f /rootfs/etc/resolv.conf; ln -s /run/resolv.conf /rootfs/etc/resolv.conf; \
    size=$(( $(du -sm /rootfs | cut -f1) * 13 / 10 + 64 )); \
    mke2fs -q -t ext4 -L firdock-root -d /rootfs -m 0 /out/rootfs.img "${size}M"
# What's in it from Alpine, with the licenses and where the source is. scripts/build-app.sh puts this into the app.
RUN set -e; db=/rootfs/lib/apk/db/installed; [ -f $db ] || db=/rootfs/usr/lib/apk/db/installed; . /etc/os-release; { \
    echo "The virtual machine contains these packages of Alpine Linux ${VERSION_ID%.*}: name, version, license, and the package and"; \
    echo "commit of Alpine's build scripts (https://gitlab.alpinelinux.org/alpine/aports) that it comes from. They're unchanged,"; \
    echo "but the programs of docker-engine and containerd are replaced by Firdock's own builds, with changes (docker.txt)."; \
    echo "Those name each program's source and hold Alpine's patches. Alpine keeps a copy of the sources:"; \
    echo "https://distfiles.alpinelinux.org/distfiles/v${VERSION_ID%.*}/"; echo; \
    awk '{ k = substr($0, 1, 2); v = substr($0, 3) } k == "P:" { p = v } k == "V:" { n = v } k == "L:" { l = v } k == "o:" { o = v } k == "c:" { c = v } \
        /^$/ { if (p) print p, n "  " l "  " o " " c; p = "" }' $db | sort; } > /out/packages.txt; [ "$(wc -l < /out/packages.txt)" -gt 30 ]

FROM scratch
COPY --from=pack /out /
