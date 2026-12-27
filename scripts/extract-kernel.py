#!/usr/bin/env python3
# Virtualization.framework boots only an uncompressed arm64 Image, so unwrap vmlinuz.
import gzip, struct, sys, zlib

data = open(sys.argv[1], "rb").read()

def is_image(b):
    return b[0x38:0x3c] == b"ARM\x64"

def gunzip_at(b, at):
    return zlib.decompressobj(31).decompress(b[at:])

if is_image(data):
    image = data
else:
    image = None
    # EFI zboot stores the payload offset and size at 0x08 and 0x0c.
    if data[4:8] == b"zimg":
        off, size = struct.unpack_from("<II", data, 8)
        kind = data[0x18:0x20].rstrip(b"\0")
        payload = data[off:off + size]
        if kind == b"gzip":
            image = gzip.decompress(payload)
        else:
            sys.exit(f"unsupported zboot compression: {kind!r}")
    else:
        at = data.find(b"\x1f\x8b\x08")
        while at != -1 and image is None:
            try:
                out = gunzip_at(data, at)
                if is_image(out):
                    image = out
            except zlib.error:
                pass
            at = data.find(b"\x1f\x8b\x08", at + 1)
if image is None or not is_image(image):
    sys.exit("could not find an arm64 Image in the kernel file")
open(sys.argv[2], "wb").write(image)
print(f"vmlinux: {len(image) // 1024 // 1024} MiB")
