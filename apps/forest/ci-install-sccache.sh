#!/bin/sh
set -eu

archive=$(mktemp)
trap 'rm -f "$archive"' EXIT
curl -fsSL --max-time 25 \
    https://github.com/mozilla/sccache/releases/download/v0.21.0/sccache-v0.21.0-x86_64-unknown-linux-musl.tar.gz \
    -o "$archive"
echo "178e37c0b0d48f8f95f72b6ea9e1f2c1327be93822dc98de36d25c851dc65c80  $archive" | sha256sum --check
tar -xzf "$archive" -C "$1" --strip-components=1 --wildcards '*/sccache'
"$1/sccache" --version
