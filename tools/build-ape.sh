#!/bin/sh
# Build an example as a single-arch x86-64 APE and print its size.
# Verified end to end: the result runs via `sh hello.com` on Linux and
# opens an X11 window under Xvfb; CI also runs it under Wine.
set -eu
EXAMPLE="${1:-hello}"
./tools/fetch-cosmocc.sh
export COSMO="$(pwd)/toolchain/cosmocc-4.0.2"
# strip=none: cosmocc's linker needs the ELF symbol table to build the APE.
export RUSTFLAGS="--cfg cosmo -C strip=none"
cargo +nightly-2026-11-13 build --release --example "$EXAMPLE" \
  --features window,x11,wayland,win32,macos \
  -Z build-std=std,panic_abort -Z json-target-spec \
  --target targets/x86_64-unknown-linux-cosmo.json
DBG="target/x86_64-unknown-linux-cosmo/release/examples/$EXAMPLE.com.dbg"
OUT="target/$EXAMPLE.com"
"$COSMO/bin/apelink" -o "$OUT" -l "$COSMO/bin/ape-x86_64.elf" "$DBG"
echo "APE: $OUT ($(wc -c < "$OUT") bytes)"
