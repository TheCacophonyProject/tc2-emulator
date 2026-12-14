#!/usr/bin/env bash
# Builds management-interface's managementd for the guest: the release pinned in
# packages.txt, or the branch, tag or commit in MANAGEMENT_INTERFACE_REF. It is built
# against go-config at the pinned cacophony-config version, so that it reads and writes
# the trap section, as Sidekick uses it to. Runs in two steps, with the repo at /src (see
# the Makefile):
#   build-managementd.sh ts <dir>          in a node container: clones the source
#                                          into <dir> and compiles its TypeScript.
#   build-managementd.sh go <dir> <output> in a golang container: builds it with
#                                          the pinned go-config,
#                                          embedding the web UI.
set -euo pipefail

# The releases the image is updated to (see scripts/update-versions.sh).
version() { awk -v p="$1" '$1 == p { print $2 }' /src/guest/versions/packages.txt; }
VERSION=$(version management-interface)
GO_CONFIG_VERSION=$(version cacophony-config)
# A branch, tag or commit to build instead of the release.
REF=${MANAGEMENT_INTERFACE_REF:-}

# go-config at the pinned version with guest/patches/go-config applied, used for the build.
patched_go_config() {
    local dir=$1
    git clone -q --depth 1 --branch "v$GO_CONFIG_VERSION" https://github.com/TheCacophonyProject/go-config "$dir"
    git -C "$dir" apply /src/guest/patches/go-config/*.patch
}

STEP=${1:?usage: build-managementd.sh ts|go <dir> [<output>]}
DIR=${2:?usage: build-managementd.sh ts|go <dir> [<output>]}

case $STEP in
ts)
    rm -rf "$DIR"
    # A branch, tag or full commit hash, fetched shallowly.
    git clone -q --depth 1 --no-checkout https://github.com/TheCacophonyProject/management-interface "$DIR/management-interface"
    cd "$DIR/management-interface"
    git fetch -q --depth 1 origin "${REF:-refs/tags/v$VERSION}"
    git checkout -q FETCH_HEAD
    npm install -q --no-audit --no-fund --no-save typescript@5 @types/jquery
    npx tsc
    ;;
go)
    OUT=${3:?usage: build-managementd.sh go <dir> <output>}
    cd "$DIR/management-interface"
    git apply /src/guest/patches/management-interface/*.patch
    patched_go_config "$DIR/go-config"
    go mod edit -require "github.com/TheCacophonyProject/go-config@v$GO_CONFIG_VERSION" -replace "github.com/TheCacophonyProject/go-config=$DIR/go-config"
    go mod tidy
    CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -o "$OUT" \
        -ldflags "-s -w -X main.version=$VERSION+tc2-emu" ./cmd/managementd
    ;;
*)
    echo "unknown step: $STEP" >&2
    exit 2
    ;;
esac
