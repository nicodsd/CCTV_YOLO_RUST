//! Visor de escritorio (GPUI): muestra el video con las cajas dibujadas.
//! Busca sus archivos al lado del .exe, así se puede copiar la carpeta y usar.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[path = "../dialog.rs"]
mod dialog;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use cctv_spike::{decode, draw_box, ov, resize_nchw, Decoder};
use gpui::{
    div, img, prelude::*, px, rgb, size, App, AppContext, Bounds, Context, ObjectFit, QuitMode, RenderImage,
    Window, WindowBounds, WindowOptions,
};
use gpui_platform::application;

enum Msg {
    Frame { pixels: Vec<u8>, w: u32, h: u32, stats: String },
    Status(String),
    Error(String),
}

struct Viewer {
    rx: Receiver<Msg>,
    frame: Option<std::sync::Arc<RenderImage>>,
    stats: String,
    error: Option<String>,
    started: Instant,
}

impl Viewer {
    fn new(rx: Receiver<Msg>, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| loop {
            let _ = this.update(cx, |viewer, cx| {
                let mut changed = false;
                loop {
                    match viewer.rx.try_recv() {
                        Ok(Msg::Frame { pixels, w, h, stats }) => {
                            let buf = image::RgbaImage::from_raw(w, h, pixels).expect("buffer de imagen invalido");
                            viewer.frame = Some(std::sync::Arc::new(RenderImage::new([image::Frame::new(buf)])));
                            viewer.stats = stats;
                            changed = true;
                        }
                        Ok(Msg::Status(s)) => {
                            viewer.stats = s;
                            changed = true;
                        }
                        Ok(Msg::Error(e)) => {
                            viewer.error = Some(e);
                            changed = true;
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            if viewer.error.is_none() {
                                viewer.error = Some(
                                    "Se corto el video. Revisa el archivo, o mira el log en %TEMP%\\cctv_vision.log".into(),
                                );
                                changed = true;
                            }
                            break;
                        }
                    }
                }
                if changed {
                    cx.notify();
                }
            });
            cx.background_executor().timer(Duration::from_millis(15)).await;
        })
        .detach();

        Viewer { rx, frame: None, stats: "esperando primer frame...".into(), error: None, started: Instant::now() }
    }
}

impl Render for Viewer {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div().size_full().flex().flex_col().bg(rgb(0x101010));
        if let Some(error) = self.error.clone() {
            root = root.child(
                div()
                    .flex_1()
                    .flex()
                    .p(px(24.0))
                    .justify_center()
                    .items_center()
                    .text_color(rgb(0xff8888))
                    .child(error),
            );
        } else if let Some(frame) = self.frame.clone() {
            root = root.child(
                div().flex_1().min_h(px(0.0)).child(img(frame).size_full().object_fit(ObjectFit::Contain)),
            );
        } else {
            root = root.child(
                div().flex_1().flex().justify_center().items_center().text_color(rgb(0xcccccc)).child("cargando..."),
            );
        }
        root.child(
            div()
                .px_3()
                .py_2()
                .text_sm()
                .text_color(rgb(0x88ff88))
                .child(format!("{}  |  {:.0} s", self.stats, self.started.elapsed().as_secs_f32())),
        )
    }
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Busca el primero de los archivos que exista, al lado del .exe o en la carpeta actual.
fn buscar(rels: &[&str]) -> Option<PathBuf> {
    let mut bases: Vec<PathBuf> = vec![exe_dir()];
    if let Ok(cwd) = std::env::current_dir() {
        bases.push(cwd);
    }
    for base in bases {
        for rel in rels {
            let p = base.join(rel);
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

fn log_step(msg: &str) {
    let log = std::env::temp_dir().join("cctv_vision.log");
    let stamp = format!("{msg}\n");
    use std::io::Write as _;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log) {
        let _ = f.write_all(stamp.as_bytes());
    }
}

fn main() {
    // Los errores van a un archivo: la ventana no tiene consola.
    let log = std::env::temp_dir().join("cctv_vision.log");
    log_step("inicio");
    let log2 = log.clone();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log2) {
            let _ = writeln!(f, "ERROR: {info}");
        }
    }));

    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned());

    let imgsz: usize = flag("--imgsz").and_then(|v| v.parse().ok()).unwrap_or(320);

    // Video: --video, o el archivo arrastrado sobre el .exe, o el dialogo de Windows.
    let mut video = flag("--video").or_else(|| args.iter().find(|a| !a.starts_with("--")).cloned());
    if video.as_ref().map(|v| !Path::new(v).exists()).unwrap_or(true) {
        log_step("abro el dialogo para elegir video");
        video = dialog::elegir_video();
        log_step(&format!("video elegido: {:?}", video));
    }
    if video.is_none() {
        video = buscar(&["videos/people-detection.mp4"]).map(|p| p.to_string_lossy().to_string());
    }

    let (tx, rx) = mpsc::sync_channel::<Msg>(2);
    match video {
        Some(v) => spawn_worker(v, imgsz, tx),
        None => {
            let _ = tx.send(Msg::Error("No se eligio ningun video. Abri el programa de nuevo y elegi un archivo.".into()));
        }
    }

    log_step("creando ventana");
    application().with_quit_mode(QuitMode::LastWindowClosed).run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(960.0), px(600.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("CCTV Vision".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_, cx| cx.new(|cx| Viewer::new(rx, cx)),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

fn spawn_worker(video: String, imgsz: usize, tx: mpsc::SyncSender<Msg>) {
    std::thread::spawn(move || {
        let err = |tx: &mpsc::SyncSender<Msg>, e: String| {
            let _ = tx.send(Msg::Error(e));
        };

        let model_xml = if imgsz >= 480 {
            buscar(&[
                "models/yolo11n_480_int8_openvino_model/yolo11n_480.xml",
                "../CCTV_SPIKE_RUST/models/yolo11n_480_int8_openvino_model/yolo11n_480.xml",
                "../CCTV_YOLO/yolo11n_480_int8_openvino_model/yolo11n_480.xml",
            ])
        } else {
            None
        }
        .or_else(|| {
            buscar(&[
                "models/yolo11n_320_int8_openvino_model/yolo11n.xml",
                "models/yolo11n_int8_openvino_model/yolo11n.xml",
                "../CCTV_YOLO/yolo11n_int8_openvino_model/yolo11n.xml",
            ])
        });
        let Some(model_xml) = model_xml else {
            return err(&tx, "No encuentro el modelo. Revisa que la carpeta models este junto al programa.".into());
        };

        let dll_dir = buscar(&[
            "openvino",
            "../CCTV_YOLO/.venv/Lib/site-packages/openvino/libs",
        ]);
        let Some(dll_dir) = dll_dir else {
            return err(&tx, "No encuentro openvino_c.dll. Revisa que la carpeta openvino este junto al programa.".into());
        };

        let ffmpeg = buscar(&["ffmpeg/ffmpeg.exe", "bin/ffmpeg.exe", "ffmpeg.exe"])
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "ffmpeg".into());
        let ffprobe = buscar(&["ffmpeg/ffprobe.exe", "bin/ffprobe.exe", "ffprobe.exe"])
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "ffprobe".into());

        let xml = model_xml.to_string_lossy().to_string();
        let bin = xml.replace(".xml", ".bin");
        let ovi = ov::OpenVino::load(dll_dir.to_string_lossy().as_ref(), &xml, &bin, "CPU");
        let input = unsafe { std::slice::from_raw_parts_mut(ovi.input_ptr(), 3 * imgsz * imgsz) };
        let mut frames = 0usize;
        let mut last = Instant::now();
        let mut infer_acc = 0f64;
        let mut fps_txt = String::from("midiendo...");

        // El video se repite solo: sirve para mirar como si fuera una camara.
        loop {
        let decoder = match Decoder::try_open_with(&ffmpeg, &ffprobe, &video) {
            Ok(d) => d,
            Err(e) => {
                return err(
                    &tx,
                    format!("No puedo abrir el video. {e}\n\nSi dice ffmpeg: usa el paquete completo o instala ffmpeg."),
                );
            }
        };
        let (w, h) = (decoder.w, decoder.h);
        let fps = if decoder.fps > 1.0 { decoder.fps } else { 12.0 };
        let inicio = Instant::now();
        let mut n = 0usize;

        while let Ok(rgb) = decoder.rx.recv() {
            let t = Instant::now();
            resize_nchw(&rgb, w, h, input, imgsz, imgsz);
            let (dims, out) = unsafe { ovi.infer() };
            let rows = dims.get(1).copied().unwrap_or(84) as usize;
            let cols = dims.get(2).copied().unwrap_or(2100) as usize;
            let dets = decode(
                unsafe { std::slice::from_raw_parts(out, rows * cols) },
                rows,
                cols,
                cctv_spike::Map::squeeze(w, h, imgsz),
            );
            infer_acc += t.elapsed().as_secs_f64() * 1000.0;

            let mut rgba = vec![0u8; w * h * 4];
            for (i, px) in rgb.chunks_exact(3).enumerate() {
                rgba[i * 4] = px[0];
                rgba[i * 4 + 1] = px[1];
                rgba[i * 4 + 2] = px[2];
                rgba[i * 4 + 3] = 255;
            }
            for d in &dets {
                draw_box(&mut rgba, w, h, d.x1, d.y1, d.x2, d.y2, (0, 255, 0));
            }

            frames += 1;
            let elapsed = last.elapsed().as_secs_f64();
            if elapsed >= 0.5 {
                let fps = frames as f64 / elapsed;
                fps_txt = format!("FPS {fps:.1} | inferencia {:.1} ms", infer_acc / frames as f64);
                frames = 0;
                infer_acc = 0.0;
                last = Instant::now();
            }
            let stats = format!("{fps_txt} | {} objetos", dets.len());

            if tx.send(Msg::Frame { pixels: rgba, w: w as u32, h: h as u32, stats }).is_err() {
                return;
            }

            // Ritmo real del video (si no, se ve acelerado).
            n += 1;
            let objetivo = n as f64 / fps;
            let hecho = inicio.elapsed().as_secs_f64();
            if objetivo > hecho {
                std::thread::sleep(std::time::Duration::from_secs_f64(objetivo - hecho));
            }
        }
        drop(decoder);
        if tx.send(Msg::Status("video terminado, repitiendo...".into())).is_err() {
            return;
        }
        }
    });
}
