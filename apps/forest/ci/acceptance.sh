#!/usr/bin/env bash
set -euo pipefail

binary=${1:?usage: acceptance.sh <acceptance test binary>}
cd "$(dirname "$0")/../crates/forest-server"
started=$SECONDS

tests=$("$binary" terraform_state_protected --ignored --list --format terse)
if ! grep -E ': test$' <<<"$tests" >/dev/null; then
  echo "::error::no ignored protected Terraform state tests found"
  exit 1
fi
"$binary" terraform_state_protected --ignored
"$binary"
echo "acceptance suite and faults took $((SECONDS - started)) s"
