#!/bin/sh
set -eu

if ! command -v sccache >/dev/null; then
    exec "$@"
fi

export SCCACHE_DIR=/compiler-cache/objects
export SCCACHE_CACHE_SIZE=4G
export SCCACHE_IGNORE_SERVER_IO_ERROR=1
if ! sccache --start-server; then
    echo 'sccache startup failed; running Cargo without it' >&2
    exec "$@"
fi

export RUSTC_WRAPPER=sccache
status=0
"$@" || status=$?
sccache --show-stats || true
sccache --stop-server || true
exit "$status"
