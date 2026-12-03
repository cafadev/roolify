#!/usr/bin/env bash
# Pack a release tarball: the static binary and the production config.
# Usage: scripts/package-release.sh BINARY ARCH OUT_DIR
# Writes OUT_DIR/roolify-ARCH-linux.tar.gz; the name has no version so
# releases/latest/download/<name> always points at the newest one.
set -euo pipefail
bin=${1:?binary}; arch=${2:?arch}; out=${3:?out dir}
root=$(cd "$(dirname "$0")/.." && pwd)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/config" "$out"
install -m 0755 "$bin" "$stage/roolify"
install -m 0644 "$root/config/production.yaml" "$stage/config/production.yaml"
COPYFILE_DISABLE=1 tar -C "$stage" -czf "$out/roolify-$arch-linux.tar.gz" roolify config
echo "$out/roolify-$arch-linux.tar.gz"
