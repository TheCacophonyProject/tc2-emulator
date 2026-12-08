#!/bin/sh
# Temporary: the A/B replay at boot, then the real recorder. MODE comes from /var/tmp/replay-mode.
up() { cut -d' ' -f1 /proc/uptime; }
LOG=/var/tmp/boot-replay.log
PY=/home/pi/.venv/classifier/bin/python3
MODE=$(cat /var/tmp/replay-mode)
echo "unit started at uptime $(up) mode=$MODE" > $LOG
cd /
MODE=$MODE REPLAY_SECONDS=20 PYTHONUNBUFFERED=1 $PY /var/tmp/replay2.py /var/spool/cptv/test-recordings/cat.cptv 2>&1 | $PY -u -c '
import sys
def up(): return open("/proc/uptime").read().split()[0]
for l in iter(sys.stdin.readline, ""):
    print("uptime %s  %s" % (up(), l.rstrip()[:140]))' | grep -E "HARNESS|Using the model server|Loaded tflite|Waiting for frames|Recording started|Serve model ready|is predicted as|Classifying longest|ERROR Could not predict|Time to predict|Making a new clip" >> $LOG
echo "servemodel processes left after the replay: $(pgrep -fc servemodel)" >> $LOG
pkill -f servemodel
echo "replay done at uptime $(up)" >> $LOG
exec $PY /home/pi/.venv/classifier/bin/pi_classify
