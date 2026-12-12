"""Línea base: mide la app Python actual (LowResDetector) sobre el mismo video.
Sirve para comparar con el spike en Rust.
"""
import sys, time, json
import cv2
import psutil

sys.path.insert(0, "../CCTV_YOLO")
from cctv_core import LowResDetector  # noqa: E402

video = sys.argv[1]
max_frames = int(sys.argv[2]) if len(sys.argv) > 2 else 0
det = LowResDetector(model_path="../CCTV_YOLO/yolo11n_int8_openvino_model", imgsz=320, conf=0.25, engine="openvino")
cap = cv2.VideoCapture(video)
proc = psutil.Process()

frames = 0
infer = []
t0 = time.perf_counter()
peak = 0
while True:
    ok, frame = cap.read()
    if not ok:
        break
    a = time.perf_counter()
    det(frame)
    infer.append((time.perf_counter() - a) * 1000)
    frames += 1
    peak = max(peak, proc.memory_info().rss)
    if max_frames and frames >= max_frames:
        break
elapsed = time.perf_counter() - t0
cap.release()

cpu_s = sum(proc.cpu_times()[:2])
infer.sort()
print(json.dumps({
    "cpu_pct": round(cpu_s / elapsed * 100),
    "frames": frames,
    "elapsed_s": round(elapsed, 2),
    "fps": round(frames / elapsed, 1),
    "ms_avg": round(sum(infer) / len(infer), 1),
    "ms_p50": round(infer[len(infer) // 2], 1),
    "ram_mb": round(peak / 1048576),
    "backend": "python+ultralytics+openvino",
}, ensure_ascii=False, indent=1))
