#!/bin/sh
# Builds the programs and collects everything the NAS needs in dist/robos.
# Needs zig and cargo-zigbuild, because SQLite is written in C.
set -eu
cd "$(dirname "$0")/.."
out=dist/robos
# Container Manager does not create missing folders itself.
mkdir -p "$out/data"
for pair in x86_64:amd64 aarch64:arm64; do
  target="${pair%%:*}-unknown-linux-musl"
  cargo zigbuild --release --target "$target" -p robos-hub -p robos-bridge -p robos-init
  mkdir -p "$out/bin/${pair##*:}"
  for name in hub bridge init; do cp "target/$target/release/robos-$name" "$out/bin/${pair##*:}/"; done
done
cp deploy/Dockerfile deploy/compose.yaml deploy/robos-login "$out/"
tar --no-xattrs -czf dist/robos.tar.gz -C dist robos
ls -lh dist/robos.tar.gz
