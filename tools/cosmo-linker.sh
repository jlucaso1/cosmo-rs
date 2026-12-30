#!/bin/sh
# Linker wrapper for the cosmo target spec: hand rustc's objects to cosmocc
# so the result is an APE instead of a host ELF. Requires ./tools/fetch-cosmocc.sh
# and COSMO pointing at the unpacked toolchain.
set -eu
: "${COSMO:?set COSMO to the cosmocc directory, see tools/fetch-cosmocc.sh}"
if [ "$(uname -s)" = Linux ]; then
  unset DISPLAY WAYLAND_DISPLAY
  export WINEDEBUG="${WINEDEBUG--all}"
fi
exec "$COSMO/bin/x86_64-unknown-cosmo-cc" "$@"
