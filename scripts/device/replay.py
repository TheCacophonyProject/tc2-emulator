# Replays a CPTV through mediumpower's classifier process, as fast as it takes frames (as a
# streamed recording arrives from the RP2040 in catch-up), to time the stages to a prediction.
import sys, time, os
t0 = time.time()
def mark(what): print("HARNESS %s" % what, flush=True)
path = sys.argv[1] if len(sys.argv) > 1 else "/var/spool/cptv/test-recordings/cat.cptv"
sys.argv = sys.argv[:1]          # mediumpower treats any argument as its test mode
import mediumpower.mediumpower as m
from mediumpower.mediumpower import STOP_SIGNAL, CLEAR_SIGNAL
from multiprocessing import Queue, Pipe
from cptv_rs_python_bindings import CptvReader
from cptv import Frame
mark("imported mediumpower (%.2fs)" % (time.time() - t0))
frame_queue = Queue()
parse_recv, parse_send = Pipe(duplex=False)
processor = m.get_processor(frame_queue, parse_send, True)
processor.start()
mark("classifier process started (%.2fs)" % (time.time() - t0))
reader = CptvReader(path)
header = reader.get_header()
frame_queue.put((header.timestamp / 1e6, "replay.cptv"))
n = 0
while True:
    frame = reader.next_frame()
    if frame is None:
        break
    frame_queue.put((Frame(frame.pix, frame.time_on, frame.last_ffc_time, frame.temp_c, frame.last_ffc_temp_c), time.time()))
    n += 1
frame_queue.put(CLEAR_SIGNAL)
mark("%d frames queued (%.2fs)" % (n, time.time() - t0))
time.sleep(float(os.environ.get("REPLAY_SECONDS", "45")))
frame_queue.put(STOP_SIGNAL)
time.sleep(3)
processor.terminate()
mark("done")
