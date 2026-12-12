import openvino as ov, numpy as np, json
core = ov.Core()
m = core.read_model("CCTV_YOLO/yolo11n_int8_openvino_model/yolo11n.xml")
print("inputs:", [(i.get_any_name(), i.get_partial_shape(), i.get_element_type()) for i in m.inputs])
print("outputs:", [(o.get_partial_shape(), o.get_element_type()) for o in m.outputs])
cm = core.compile_model(m, "CPU")
req = cm.create_infer_request()
t = req.get_input_tensor()
print("input tensor shape:", t.shape, t.get_element_type())
rng = np.random.default_rng(0)
arr = rng.random(t.shape, dtype=np.float32)
t.data[:] = arr
req.infer()
for i, o in enumerate(m.outputs):
    a = req.get_output_tensor(i).data
    print("out", i, list(a.shape), a.dtype, "sum", repr(float(a.sum())), "first8", repr(a.ravel()[:8].tolist()))
    np.save(f"CCTV_SPIKE_RUST/ref_output_{i}.npy", a)
np.save("CCTV_SPIKE_RUST/ref_input.npy", arr)
arr.tofile("ref_input.f32")
with open("ref_sum.txt","w") as f: f.write(repr(float(ov_t.data.sum() if 'ov_t' in dir() else 0)))
