#!/usr/bin/env bash
# The local Cacophony API (cacophony-web, :1080) the e2e tests run against.
#   cacophony-web.sh up    - nothing to do if something already answers on :1080 (such
#                            as your own cacophony-web); otherwise check out the pinned
#                            release into upstream/cacophony-web and start it with
#                            `npm run dev` in its api folder, in the background
#   cacophony-web.sh down  - stop the one this script started
# The first start installs packages, migrates and compiles inside the container: minutes.
# Its output goes to build/cacophony-web.log. Only ever a local test server.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
CLONE=$ROOT/upstream/cacophony-web
REF=$(grep -v '^#' "$ROOT/guest/versions/cacophony-web.txt" | head -1)
LOG=$ROOT/build/cacophony-web.log
URL=${TC2_E2E_API_URL:-http://localhost:1080}
# Its own compose project, so its volumes (database, node_modules) are not shared with a
# cacophony-web started by hand from another checkout.
export COMPOSE_PROJECT_NAME=tc2-emulator-api
# ... and its own container name (the compose file fixes "cacophony-web"). The ports are
# still the same, so only one of the two can run at a time.
OVERRIDE=$ROOT/build/cacophony-web.override.yml
export COMPOSE_FILE=$CLONE/docker-compose.yml:$OVERRIDE

is_up() { curl -s -m 5 -o /dev/null "$URL/"; }

case "${1:-up}" in
up)
    if is_up; then
        echo "API already answering on $URL: using it"
        exit 0
    fi
    if [ ! -d "$CLONE/.git" ]; then
        mkdir -p "$ROOT/upstream"
        git clone -q https://github.com/TheCacophonyProject/cacophony-web "$CLONE"
    fi
    # upstream-patches/cacophony-web, which the e2e tests need (the comms settings type, which
    # the API's JSON schemas are made from), come off while the clone moves and go back on.
    patches() { for p in "$ROOT"/upstream-patches/cacophony-web/*.patch; do echo "$p"; done; }
    for p in $(patches); do git -C "$CLONE" apply --reverse --check "$p" 2>/dev/null && git -C "$CLONE" apply --reverse "$p"; done
    if [ "$(git -C "$CLONE" rev-parse HEAD)" != "$(git -C "$CLONE" rev-parse "$REF^{commit}" 2>/dev/null || true)" ]; then
        if [ -n "$(git -C "$CLONE" status --porcelain)" ]; then
            echo "warning: $CLONE has local changes, not moving it to $REF" >&2
        else
            git -C "$CLONE" fetch -q --tags origin
            git -C "$CLONE" checkout -q "$REF"
        fi
    fi
    for p in $(patches); do git -C "$CLONE" apply "$p"; done
    mkdir -p "$ROOT/build"
    printf 'services:\n  server:\n    container_name: tc2-emulator-api\n' > "$OVERRIDE"
    echo "starting cacophony-web $(git -C "$CLONE" describe --tags --always) (log: $LOG)"
    (cd "$CLONE/api" && setsid nohup npm run dev > "$LOG" 2>&1 < /dev/null &)
    waited=0
    until is_up; do
        if [ "$waited" -ge 1800 ]; then
            echo "API not up after 30 minutes; see $LOG" >&2
            tail -n 20 "$LOG" >&2
            exit 1
        fi
        sleep 5
        waited=$((waited + 5))
        if [ $((waited % 60)) -eq 0 ]; then
            echo "  waiting for the API (${waited}s): $(tail -n 1 "$LOG" | cut -c1-120)"
        fi
    done
    echo "API up after ${waited}s"
    ;;
down)
    printf 'services:\n  server:\n    container_name: tc2-emulator-api\n' > "$OVERRIDE"
    (cd "$CLONE/api" && docker compose down)
    ;;
*)
    echo "usage: $0 [up|down]" >&2
    exit 2
    ;;
esac
