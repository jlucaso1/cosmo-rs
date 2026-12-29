#!/bin/sh
# Build an example as a single-arch x86-64 APE.
# Status: route is stubbed and documented, not yet verified end to end.
# Known remaining work: std patches/shim for compile-time OS constants,
# then apelink for a fat x86-64+arm64 binary if size allows.
set -eu
EXAMPLE="${1:-hello}"
./tools/fetch-cosmocc.sh
export COSMO="$(pwd)/toolchain/cosmocc-4.0.2"
export RUSTFLAGS="--cfg cosmo"
cargo +nightly build --release --example "$EXAMPLE" \
  -Z build-std=std,panic_abort \
  --target targets/x86_64-unknown-linux-cosmo.json
echo "APE candidate under target/x86_64-unknown-linux-cosmo/release/examples/"
