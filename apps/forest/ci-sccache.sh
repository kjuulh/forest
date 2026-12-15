#!/bin/sh
set -eu

# An empty PR cache cannot pay back the cost of wrapping every compile.
if [ ! -f /compiler-cache/.enabled ] || ! command -v sccache >/dev/null; then
    exec "$@"
fi

export SCCACHE_DIR=/compiler-cache/objects
export SCCACHE_CACHE_SIZE=384M
export SCCACHE_IGNORE_SERVER_IO_ERROR=1
if ! sccache --start-server; then
    echo 'sccache startup failed; running Cargo without it' >&2
    exec "$@"
fi

export RUSTC_WRAPPER=sccache
status=0
"$@" || status=$?
sccache --stop-server || true
if [ "$status" -eq 0 ] && [ -d "$SCCACHE_DIR" ]; then
    touch /compiler-cache/.compiled || true
fi
exit "$status"
