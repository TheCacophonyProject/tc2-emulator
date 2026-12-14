#!/usr/bin/env bash
# Builds go-config's cacophony-config-utils (which runs cacophony-config-sync) for the guest:
# the pinned cacophony-config version with guest/patches/go-config applied, until they're
# upstream. Runs in a golang container with the repo at /src (see the Makefile).
set -euo pipefail

# The release the image is updated to (see scripts/update-versions.sh).
version() { awk -v p="$1" '$1 == p { print $2 }' /src/guest/versions/packages.txt; }
VERSION=$(version cacophony-config)

OUT=${1:?usage: build-cacophony-config-utils.sh <output>}
SRC=$(mktemp -d)
trap 'rm -rf "$SRC"' EXIT

git clone -q --depth 1 --branch "v$VERSION" https://github.com/TheCacophonyProject/go-config "$SRC"
git -C "$SRC" apply /src/guest/patches/go-config/*.patch
cd "$SRC"
CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -o "$OUT" -ldflags "-s -w -X main.version=$VERSION+tc2-emu" ./cmd/cacophony-config-utils
