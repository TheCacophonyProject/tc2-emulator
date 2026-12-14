#!/usr/bin/env bash
# Runs the e2e tests across JOBS emulator instances at once (see `make e2e-parallel`).
#   e2e-parallel.sh JOBS TEST...
# Each worker has its own compose project (tc2-e2e-N), so its own container, state
# volume and published ports (base 20000 + 10*N), and its own fresh device. Tests are
# claimed from a shared list by whichever worker is free; new_device_setup, which needs a
# device as it first registers, goes first on worker 0. Logs: build/e2e-parallel/.
set -uo pipefail

JOBS=$1; shift
TESTS=("$@")
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
OUT=$ROOT/build/e2e-parallel
CLAIMS=$OUT/claims
rm -rf "$OUT"; mkdir -p "$CLAIMS"
HOST=${E2E_HOST:-http://host.docker.internal}
IMAGE=tc2-emu-stubs-builder
CARGO_ENV=(-e CARGO_HOME=/src/target/docker/cargo-home -e CARGO_TARGET_DIR=/src/target/docker)

# Builds the tests once, so the workers don't contend for cargo's build lock.
docker run --rm -u "$(id -u):$(id -g)" -v "$ROOT:/src" -w /src "${CARGO_ENV[@]}" $IMAGE \
    cargo test -p tc2-emu-e2e --no-run --tests >"$OUT/build.log" 2>&1 \
    || { cat "$OUT/build.log"; exit 1; }

claim() { mkdir "$CLAIMS/$1" 2>/dev/null; }

worker() {
    local n=$1 base=$((20000 + 10 * $1)) project=tc2-e2e-$1
    local log=$OUT/worker-$n.log
    export COMPOSE_PROJECT_NAME=$project
    export TC2_PORT_SSH=$base TC2_PORT_MGMT=$((base+1)) TC2_PORT_HW=$((base+2)) \
           TC2_PORT_FIRMWARE=$((base+3)) TC2_PORT_UART=$((base+4))
    export TC2_START_TIME=${TC2_START_TIME:-00:00} TC2_CONFIG_SYNC_DELAY=100ms TC2_AUTOLOGIN=0
    {
        docker compose up -d --force-recreate || exit 1
        # The guest is still booting; a test that starts with its first ssh (at_esl) would
        # otherwise fail on the banner exchange when several guests boot at once.
        local up=0
        for ((i = 0; i < 150; i++)); do
            if ssh -i "$ROOT/images/id_ed25519" -p "$TC2_PORT_SSH" -o StrictHostKeyChecking=no \
                -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=10 \
                pi@localhost true; then up=1; break; fi
            sleep 2
        done
        [[ $up == 1 ]] || { echo "=== [worker $n] guest ssh never came up"; echo "worker-$n" >>"$OUT/failed"; exit 1; }
        local order=()
        [[ $n == 0 ]] && claim new_device_setup && order+=(new_device_setup)
        local failed=
        while :; do
            local t=${order[0]:-}
            if [[ -n $t ]]; then order=("${order[@]:1}")
            else
                for c in "${TESTS[@]}"; do
                    [[ $c == new_device_setup ]] && continue
                    claim "$c" && { t=$c; break; }
                done
                [[ -z $t ]] && break
            fi
            local start=$SECONDS
            echo "=== [worker $n] $t start"
            if docker run --rm -u "$(id -u):$(id -g)" -v "$ROOT:/src" -w /src \
                --add-host host.docker.internal:host-gateway \
                -v "$ROOT/target/docker/passwd:/etc/passwd:ro" \
                -e TC2_E2E_API="$HOST:1080" -e TC2_E2E_MANAGEMENTD="$HOST:$TC2_PORT_MGMT" \
                -e TC2_E2E_HW="$HOST:$TC2_PORT_HW" -e TC2_E2E_UART="$HOST:$TC2_PORT_UART" \
                -e TC2_E2E_FIRMWARE="host.docker.internal:$TC2_PORT_FIRMWARE" \
                -e TC2_E2E_SSH="host.docker.internal:$TC2_PORT_SSH" \
                -e TC2_E2E_SSH_KEY=/src/images/id_ed25519 "${CARGO_ENV[@]}" $IMAGE \
                cargo test -p tc2-emu-e2e --test "$t" -- --ignored --nocapture --test-threads=1 \
                >"$OUT/$t.log" 2>&1; then
                echo "=== [worker $n] $t ok in $((SECONDS - start))s"
            else
                echo "=== [worker $n] $t FAILED in $((SECONDS - start))s (see $OUT/$t.log)"
                echo "$t" >>"$OUT/failed"
            fi
        done
        [[ ${KEEP:-0} == 1 ]] || docker compose down -v
    } >>"$log" 2>&1
}

printf 'root:x:0:0:root:/root:/bin/sh\ntc2:x:%s:%s::/tmp:/bin/sh\n' "$(id -u)" "$(id -g)" \
    >"$ROOT/target/docker/passwd"

start=$SECONDS
pids=()
for ((i = 0; i < JOBS; i++)); do worker "$i" & pids+=($!); done
tail -q -n +1 -F "$OUT"/worker-*.log 2>/dev/null | grep --line-buffered '^===' &
tailpid=$!
wait "${pids[@]}"
sleep 1; kill "$tailpid" 2>/dev/null
echo "total: $((SECONDS - start))s with $JOBS instance(s)"
if [[ -s $OUT/failed ]]; then echo "FAILED: $(tr '\n' ' ' <"$OUT/failed")"; exit 1; fi
