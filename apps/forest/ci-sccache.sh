#!/bin/sh
set -eu

phase=$1
shift

# An empty PR cache cannot pay back the cost of wrapping every compile.
if [ ! -f /compiler-cache/.enabled ] || ! command -v sccache >/dev/null; then
    exec "$@"
fi

export SCCACHE_DIR=/compiler-cache/objects
export SCCACHE_CACHE_SIZE=512M
export SCCACHE_IGNORE_SERVER_IO_ERROR=1

# Filling a capped LRU on a cold cook evicts later hits before Cargo reaches
# them. Only a cook priming a new main generation may write: final workspace
# builds must not displace dependencies before the archive is exported.
if [ "$phase" = cook ] && [ -f /compiler-cache/.prime ]; then
    export SCCACHE_LOCAL_RW_MODE=READ_WRITE
else
    export SCCACHE_LOCAL_RW_MODE=READ_ONLY
fi
if ! sccache --start-server; then
    echo 'sccache startup failed; running Cargo without it' >&2
    exec "$@"
fi

export RUSTC_WRAPPER=sccache
status=0
"$@" || status=$?
sccache --stop-server || true
if [ "$status" -eq 0 ] && [ "$SCCACHE_LOCAL_RW_MODE" = READ_WRITE ] && [ -d "$SCCACHE_DIR" ]; then
    touch /compiler-cache/.compiled || true
fi
exit "$status"
