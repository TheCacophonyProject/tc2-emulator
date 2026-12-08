#!/bin/sh
# usage: e2e-one.sh <test binary> [test name filter]
cd /Users/jon/Dev/Cacophony/tc2-emulator
export PATH=$PATH:/usr/local/bin
mkdir -p target/docker
docker run --rm -u $(id -u):$(id -g) -v $PWD:/src -w /src --add-host host.docker.internal:host-gateway -v $PWD/target/docker/passwd:/etc/passwd:ro \
 -e TC2_E2E_API=http://host.docker.internal:1080 -e TC2_E2E_MANAGEMENTD=http://host.docker.internal:8080 \
 -e TC2_E2E_HW=http://host.docker.internal:9000 -e TC2_E2E_FIRMWARE=host.docker.internal:9100 -e TC2_E2E_SSH=host.docker.internal:2222 -e TC2_E2E_SSH_KEY=/src/images/id_ed25519 \
 -e TC2_E2E_ALL_PREDICTIONS -e CARGO_HOME=/src/target/docker/cargo-home -e CARGO_TARGET_DIR=/src/target/docker \
 tc2-emu-stubs-builder cargo test -p tc2-emu-e2e --test "$1" -- --ignored --nocapture --test-threads=1 $2
