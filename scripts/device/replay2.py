# A/B at boot: when does the first prediction arrive if the model server is forked before
# mediumpower is imported (MODE=early, as piclassifier.pi_classify now does) or only by the
# classifier process after it (MODE=base, as before)?
import sys, time, os
mode = os.environ.get("MODE", "base")
def mark(what): print("HARNESS %s" % what, flush=True)
path = sys.argv[1] if len(sys.argv) > 1 else "/var/spool/cptv/test-recordings/cat.cptv"
sys.argv = sys.argv[:1]
mark("start mode=%s" % mode)
if mode == "early":
    import piclassifier as pc
    early = pc._start_medium_power_model_server()
    mark("model server forked")
import mediumpower.mediumpower as m
from mediumpower.mediumpower import STOP_SIGNAL, CLEAR_SIGNAL
mark("mediumpower imported")
if mode == "early":
    m.EARLY_CLASSIFIER_PID = early.pid
from multiprocessing import Queue, Pipe
from cptv_rs_python_bindings import CptvReader
from cptv import Frame
frame_queue = Queue()
parse_recv, parse_send = Pipe(duplex=False)
processor = m.get_processor(frame_queue, parse_send, True)
processor.start()
mark("classifier process started")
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
mark("%d frames queued" % n)
time.sleep(float(os.environ.get("REPLAY_SECONDS", "20")))
frame_queue.put(STOP_SIGNAL)
time.sleep(4)
processor.terminate()
mark("done")
