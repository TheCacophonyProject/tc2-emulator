#!/usr/bin/env bash
# Builds the pinned release of device-register for the guest (arm64).
# Runs in a golang container with the repo at /src (see the Makefile).
set -euo pipefail

# The release the image is updated to (see scripts/update-versions.sh).
VERSION=$(awk '$1 == "device-register" { print $2 }' /src/guest/versions/packages.txt)

OUT=${1:?usage: build-device-register.sh <output>}
SRC=$(mktemp -d)
trap 'rm -rf "$SRC"' EXIT

git clone -q --depth 1 --branch "v$VERSION" https://github.com/TheCacophonyProject/device-register "$SRC/device-register"
cd "$SRC/device-register"
CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -o "$OUT" \
    -ldflags "-s -w -X main.version=$VERSION+tc2-emu" ./cmd/device-register
