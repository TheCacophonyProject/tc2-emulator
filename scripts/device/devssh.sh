#!/bin/sh
# usage: devssh.sh HOST command...
host=$1; shift
exec ssh -i /Users/jon/Dev/Cacophony/tc2-emulator/images/real_ed25519 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=5 pi@$host "$@"
