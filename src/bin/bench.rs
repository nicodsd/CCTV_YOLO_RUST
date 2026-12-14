//! Medición: decodifica el video con ffmpeg, infiere con el modelo OpenVINO actual
//! desde Rust y mide FPS, CPU y RAM.
//!
//! Opciones:
//!   --video ruta        video de entrada
//!   --frames N          cortar a N frames (0 = todo)
//!   --imgsz N           tamaño de entrada del modelo (320 o 480)
//!   --infer-every N     inferir 1 de cada N frames (reusa la última detección)
//!   --pace FPS          procesar como máximo a FPS por segundo (ritmo de la cámara)
//!   --device CPU|GPU
//!   --json salida.json
//!   --selftest          comparar la matemática con Python

use std::time::Instant;

use cctv_spike::{model, ov, resize_nchw, Decoder, Det};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let get = |name: &str, default: &str| -> String {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
            .unwrap_or_else(|| default.to_string())
    };
    let has = |name: &str| args.iter().any(|a| a == name);

    let base = std::env::current_dir().unwrap();
    let default_dll = [
        base.join("openvino"),
        base.join(".venv/Lib/site-packages/openvino/libs"),
        base.join("../CCTV_YOLO/.venv/Lib/site-packages/openvino/libs"),
    ]
    .into_iter()
    .find(|p| p.join("openvino_c.dll").exists())
    .unwrap_or_else(|| base.join("openvino"));
    let dll_dir = get("--dll-dir", default_dll.to_str().unwrap());
    let custom_model = get("--model", "");
    let mut imgsz: usize = get("--imgsz", "320").parse().unwrap_or(320);
    let model_info = model::pick(
        &[base.clone(), base.join("../CCTV_YOLO")],
        if custom_model.is_empty() { None } else { Some(custom_model.as_str()) },
        imgsz,
    )
    .expect("no se encontro el modelo OpenVINO");
    imgsz = model_info.imgsz;
    let xml = model_info.xml.to_string_lossy().to_string();
    let bin = model_info.bin.to_string_lossy().to_string();
    let device = get("--device", "CPU");
    let infer_every: usize = get("--infer-every", "1").parse().unwrap_or(1).max(1);
    let pace: f64 = get("--pace", "0").parse().unwrap_or(0.0);

    let t0 = Instant::now();
    let ovi = ov::OpenVino::load(&dll_dir, &xml, &bin, &device);
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("modelo {} cargado en {load_ms:.0} ms (dispositivo {device}, imgsz {imgsz})", model_info.label);

    unsafe {
        if has("--selftest") {
            selftest(&ovi);
            return;
        }
        let video = get("--video", "");
        if video.is_empty() {
            eprintln!("falta --video ruta (o --selftest)");
            std::process::exit(2);
        }
        let max_frames: usize = get("--frames", "0").parse().unwrap_or(0);
        run_video(&ovi, &video, max_frames, load_ms, &get("--json", ""), imgsz, infer_every, &device, pace);
    }
}

unsafe fn selftest(ovi: &ov::OpenVino) {
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut std::fs::File::open("ref_input.f32").unwrap(), &mut buf).unwrap();
    let n = buf.len() / 4;
    let src = std::slice::from_raw_parts(buf.as_ptr() as *const f32, n);
    let inp = std::slice::from_raw_parts_mut(ovi.input_ptr(), n);
    inp.copy_from_slice(src);
    let (dims, out) = ovi.infer();
    let total: usize = dims.iter().product::<i64>() as usize;
    let sum: f64 = std::slice::from_raw_parts(out, total).iter().map(|v| *v as f64).sum();
    let reference = std::fs::read_to_string("ref_sum.txt").unwrap();
    println!("forma salida Rust: {dims:?}");
    println!("suma Rust:         {sum:.1}");
    println!("suma Python:       {}", reference.trim());
}

#[allow(clippy::too_many_arguments)]
fn run_video(
    ovi: &ov::OpenVino,
    video: &str,
    max_frames: usize,
    load_ms: f64,
    json_out: &str,
    imgsz: usize,
    infer_every: usize,
    device: &str,
    pace: f64,
) {
    let decoder = Decoder::open(video);
    let (sw, sh) = (decoder.w, decoder.h);
    println!("video {video} -> {sw}x{sh} rgb24");

    // Monitor de CPU y RAM: muestrea cada 200 ms mientras corre la prueba.
    let pid = sysinfo::Pid::from_u32(std::process::id());
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let monitor = std::thread::spawn(move || {
        let mut sys = sysinfo::System::new();
        sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
        let mut cpu_sum = 0f64;
        let mut n = 0usize;
        let mut ram_max = 0u64;
        while stop_rx.try_recv().is_err() {
            std::thread::sleep(std::time::Duration::from_millis(200));
            sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
            if let Some(p) = sys.process(pid) {
                cpu_sum += p.cpu_usage() as f64;
                n += 1;
                ram_max = ram_max.max(p.memory());
            }
        }
        (cpu_sum / n.max(1) as f64, ram_max, sys.cpus().len())
    });

    let mut infer_ms: Vec<f64> = Vec::new();
    let mut frames = 0usize;
    let mut inferences = 0usize;
    let mut dets_total = 0usize;
    let mut last_dets: Vec<Det> = Vec::new();
    let started = Instant::now();
    let input = unsafe { std::slice::from_raw_parts_mut(ovi.input_ptr(), 3 * imgsz * imgsz) };

    while let Ok(frame) = decoder.rx.recv() {
        let t = Instant::now();
        if frames % infer_every == 0 {
            resize_nchw(&frame, sw, sh, input, imgsz, imgsz);
            let (dims, out) = ovi.infer();
            last_dets = match model::OutputKind::from_dims(&dims) {
                Some(kind) => model::decode_output(
                    unsafe { std::slice::from_raw_parts(out, kind.len()) },
                    kind,
                    cctv_spike::Map::squeeze(sw, sh, imgsz),
                    cctv_spike::CONF,
                ),
                None => Vec::new(),
            };
            infer_ms.push(t.elapsed().as_secs_f64() * 1000.0);
            inferences += 1;
        }
        dets_total += last_dets.len();
        frames += 1;
        if pace > 0.0 {
            let objetivo = frames as f64 / pace;
            let transcurrido = started.elapsed().as_secs_f64();
            if objetivo > transcurrido {
                std::thread::sleep(std::time::Duration::from_secs_f64(objetivo - transcurrido));
            }
        }
        if max_frames > 0 && frames >= max_frames {
            break;
        }
    }
    let elapsed = started.elapsed().as_secs_f64();

    let _ = stop_tx.send(());
    let (cpu, ram_bytes, ncpus) = monitor.join().unwrap();
    let rss_mb = ram_bytes as f64 / 1_048_576.0;

    let mut sorted = infer_ms.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let avg: f64 = infer_ms.iter().sum::<f64>() / infer_ms.len().max(1) as f64;
    let p50 = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
    let p95 = sorted.get((sorted.len() as f64 * 0.95) as usize).copied().unwrap_or(0.0);
    let fps = frames as f64 / elapsed.max(1e-9);
    let infer_fps = inferences as f64 / elapsed.max(1e-9);

    println!("--- RESULTADO ---");
    println!("frames:            {frames}");
    println!("ritmo:             {}", if pace > 0.0 { format!("{pace:.0} fps (ritmo de camara)") } else { "sin limite (maxima velocidad)".to_string() });
    println!("inferencias:       {inferences} (1 de cada {infer_every})");
    println!("tiempo total:      {elapsed:.2} s");
    println!("FPS de video:      {fps:.1}");
    println!("FPS de inferencia: {infer_fps:.1}");
    println!("ms por inferencia: {avg:.1} (p50 {p50:.1}, p95 {p95:.1})");
    println!("detecciones:       {dets_total} (prom {:.2}/frame)", dets_total as f64 / frames.max(1) as f64);
    println!("CPU proceso:       {cpu:.0}% (100% = 1 nucleo) de {ncpus} nucleos");
    println!("RAM proceso:       {rss_mb:.0} MB");
    println!("carga del modelo:  {load_ms:.0} ms");

    if !json_out.is_empty() {
        let json = format!(
            "{{\"video\":\"{}\",\"frames\":{},\"inferences\":{},\"imgsz\":{},\"infer_every\":{},\"pace_fps\":{},\"elapsed_s\":{:.3},\"fps\":{:.2},\"infer_fps\":{:.2},\"ms_avg\":{:.2},\"ms_p50\":{:.2},\"ms_p95\":{:.2},\"dets_per_frame\":{:.2},\"cpu_pct\":{:.1},\"ram_mb\":{:.1},\"model_load_ms\":{:.0},\"cpus\":{},\"device\":\"{}\",\"backend\":\"rust+ffmpeg+openvino_c\"}}",
            video.replace('\\', "/"),
            frames,
            inferences,
            imgsz,
            infer_every,
            pace,
            elapsed,
            fps,
            infer_fps,
            avg,
            p50,
            p95,
            dets_total as f64 / frames.max(1) as f64,
            cpu,
            rss_mb,
            load_ms,
            ncpus,
            device
        );
        std::fs::write(json_out, json).unwrap();
    }
}
