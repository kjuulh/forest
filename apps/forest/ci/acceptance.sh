#!/usr/bin/env bash
set -euo pipefail

binary=${1:?usage: acceptance.sh <acceptance test binary>}
cd "$(dirname "$0")/../crates/forest-server"
started=$SECONDS

"$binary"
echo "acceptance suite took $((SECONDS - started)) s"
