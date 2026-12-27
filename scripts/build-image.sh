#!/bin/sh
# Builds the guest agent and VM image with whichever Docker is currently available, and the kernel if it changed.
set -e
cd "$(dirname "$0")/.."
docker run --rm -v "$PWD":/src -w /src -v firdock-cargo:/usr/local/cargo/registry \
    -e CARGO_TARGET_DIR=/src/target/guest rust:alpine \
    sh -c 'apk add --no-cache build-base >/dev/null && cargo build --release -p firdock-agent -p firdock-shim'
if [ ! -f image/kernel/out/vmlinux ] || [ -n "$(find image/kernel -type f -newer image/kernel/out/vmlinux ! -path 'image/kernel/out/*')" ]; then
    scripts/build-kernel.sh
fi
docker build -f image/Dockerfile --output type=local,dest=image/out .
cp image/kernel/out/vmlinux image/out/vmlinux
ls -lh image/out
