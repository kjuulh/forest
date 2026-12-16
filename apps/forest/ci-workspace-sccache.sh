#!/bin/sh
set -eu

# Cargo invokes the wrapper from package roots. Don't fill this small store
# with registry/git dependencies; they have their own Cargo or cook cache.
if [ -n "${FOREST_WORKSPACE_ROOT:-}" ]; then
    case "${CARGO_MANIFEST_DIR:-}/" in
        "$FOREST_WORKSPACE_ROOT"/*) exec sccache "$@" ;;
        *) exec "$@" ;;
    esac
fi

if [ -z "${SCCACHE_DIR:-}" ] || [ ! -f "$SCCACHE_DIR/../.enabled" ] || ! command -v sccache >/dev/null; then
    exec "$@"
fi

export SCCACHE_CACHE_SIZE=144M
export SCCACHE_IGNORE_SERVER_IO_ERROR=1
# A Linux abstract socket avoids other jobs' daemons and pathname length limits.
export SCCACHE_SERVER_UDS="\x00forest-workspace-$$"
if ! sccache --start-server >&2; then
    echo 'Workspace sccache startup failed; running Cargo without it' >&2
    exec "$@"
fi
export FOREST_WORKSPACE_ROOT="$PWD"
export RUSTC_WRAPPER="$FOREST_WORKSPACE_ROOT/ci-workspace-sccache.sh"
status=0
"$@" || status=$?
sccache --stop-server >&2 || true
# A Cargo target/layer hit can leave this store empty. Don't freeze a
# generation until there are actual objects for the next build to use.
if [ "$status" -eq 0 ] && [ "$SCCACHE_LOCAL_RW_MODE" = READ_WRITE ] &&
    [ -n "$(find "$SCCACHE_DIR" -mindepth 3 -type f ! -name '.sccachetmp*' -print -quit)" ]; then
    touch "$SCCACHE_DIR/../.compiled" || true
fi
exit "$status"
