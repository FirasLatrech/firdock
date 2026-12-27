#!/bin/sh
# Builds the guest kernel (image/kernel) with whichever Docker is currently available. That takes about ten
# minutes the first time, and two after a small change because a volume keeps the source tree.
set -e
cd "$(dirname "$0")/.."
mkdir -p image/kernel/out
docker run --rm -v "$PWD/image/kernel":/src:ro -v firdock-kernel:/work -v "$PWD/image/kernel/out":/out alpine:3.23 sh /src/build.sh
