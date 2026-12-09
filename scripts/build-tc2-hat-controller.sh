#!/usr/bin/env bash
# Builds tc2-hat-controller for the guest with this repo's patches applied, using
# the same version and ldflags as the release installed in the image. It is built
# against go-config at the pinned cacophony-config version, so that tc2-hat-comms
# reads the trap settings from [trap] (patch 0004). Runs in a golang container with
# the repo at /src (see the Makefile).
set -euo pipefail

# The release the image is updated to (see scripts/update-versions.sh).
version() { awk -v p="$1" '$1 == p { print $2 }' /src/guest/versions/packages.txt; }
VERSION=$(version tc2-hat-controller)
GO_CONFIG_VERSION=$(version cacophony-config)

OUT=${1:?usage: build-tc2-hat-controller.sh <output>}
SRC=$(mktemp -d)
trap 'rm -rf "$SRC"' EXIT

git clone -q --depth 1 --branch "v$VERSION" https://github.com/TheCacophonyProject/tc2-hat-controller "$SRC"

# The ATtiny firmware the release expects, as its release workflow sets it. The
# emulated ATtiny (tc2-emu-hw) must report the same version.
attiny_env() {
    sed -n "s/^ *$1: *\([0-9]*\)\$/\1/p" "$SRC/.github/workflows/goreleaser.yml"
}
ATTINY_MAJOR=$(attiny_env ATTINY_MAJOR)
ATTINY_MINOR=$(attiny_env ATTINY_MINOR)
ATTINY_PATCH=$(attiny_env ATTINY_PATCH)
ATTINY_HASH=$(curl -sfL "https://github.com/TheCacophonyProject/attiny1616/releases/download/v$ATTINY_MAJOR.$ATTINY_MINOR.$ATTINY_PATCH/firmware.hex.sha256" | cut -d ' ' -f 1)
: "${ATTINY_MAJOR:?}${ATTINY_MINOR:?}${ATTINY_PATCH:?}${ATTINY_HASH:?}"
echo "tc2-hat-controller $VERSION expects ATtiny firmware $ATTINY_MAJOR.$ATTINY_MINOR.$ATTINY_PATCH ($ATTINY_HASH)"
git -C "$SRC" apply /src/guest/patches/tc2-hat-controller/*.patch
cd "$SRC"
go mod edit -require "github.com/TheCacophonyProject/go-config@v$GO_CONFIG_VERSION"
go mod tidy
CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -o "$OUT" -ldflags "-s -w \
    -X main.version=$VERSION+tc2-emu \
    -X main.attinyMajorStr=$ATTINY_MAJOR -X main.attinyMinorStr=$ATTINY_MINOR \
    -X main.attinyPatchStr=$ATTINY_PATCH -X main.attinyHexHash=$ATTINY_HASH" \
    ./cmd/tc2-hat-controller
