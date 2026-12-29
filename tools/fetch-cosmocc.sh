#!/bin/sh
# Download the pinned cosmocc toolchain into ./toolchain/ (not in git).
# Pinned to the version the Rust APE route is developed against; bump
# deliberately, with a rebuild and a size/behavior check.
set -eu
VERSION="4.0.2"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
DEST="$HERE/toolchain/cosmocc-$VERSION"
ZIP="$HERE/toolchain/cosmocc-$VERSION.zip"
if [ -d "$DEST" ]; then echo "cosmocc $VERSION already present at $DEST"; exit 0; fi
mkdir -p "$HERE/toolchain"
curl -fL "https://github.com/jart/cosmopolitan/releases/download/$VERSION/cosmocc-$VERSION.zip" -o "$ZIP"
unzip -q "$ZIP" -d "$DEST"
echo "cosmocc $VERSION ready at $DEST"
