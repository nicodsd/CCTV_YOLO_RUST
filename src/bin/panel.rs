//! Panel de monitoreo (GPUI): fuentes RTSP, archivos y cámaras ONVIF,
//! con detección de objetos. Un solo hilo abre el video y hace la inferencia;
//! la ventana solo muestra lo último que llega.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[path = "../dialog.rs"]
mod dialog;
#[path = "../keys.rs"]
mod keys;
#[path = "../text_input.rs"]
mod text_input;

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{
    self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError, TrySendError,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cctv_spike::onvif::{self, Device};
use cctv_spike::track::{self, Tracker};
use cctv_spike::{
    draw_box, faltantes_ffmpeg, model, net, ov, report, resize_nchw, storage, Decoder, Map,
    Transport, CLASES,
};
use std::process::Command;
use gpui::{
    canvas, div, fill, img, point, prelude::*, px, rgb, size, App, AppContext, Bounds, Context,
    Div, Entity, Focusable, FontWeight, MouseButton, MouseDownEvent, ObjectFit, PathBuilder,
    QuitMode, Render, RenderImage, SharedString, Stateful, Styled, Window, WindowBounds,
    WindowOptions,
};
use gpui_platform::application;
use text_input::TextInput;

const BG: u32 = 0xf4f5f7;
const CARD: u32 = 0xffffff;
const LINE: u32 = 0xe4e7ec;
const INK: u32 = 0x1e2430;
const MUTED: u32 = 0x6b7280;
const SOFT: u32 = 0xf1f3f6;
const ACCENT: u32 = 0x2f5da8;
const OK: u32 = 0x1f9d55;
const BAD: u32 = 0xd64545;

#[derive(Clone)]
struct Camera {
    name: String,
    url: String,
    /// Link de YouTube del que salió `url`, para pedir uno nuevo si se corta.
    yt: Option<String>,
}

enum Msg {
    Frame {
        pixels: Vec<u8>,
        w: u32,
        h: u32,
        fps: f32,
        infer_ms: f32,
        objs: usize,
        leidos: u64,
        bytes: u64,
        drops: u64,
        reconexiones: u32,
        in_count: u32,
        out_count: u32,
        ids: usize,
    },
    /// Datos de la fuente que se abrió (códec, tamaño, FPS de la cámara).
    Info { w: u32, h: u32, codec: String, src_fps: f32 },
    /// Modelo cargado y dispositivos OpenVINO detectados.
    Model {
        label: String,
        device: String,
        imgsz: usize,
        names: Vec<String>,
        available: Vec<String>,
    },
    Status(String),
    Error(String),
    Devices(Vec<Device>),
    Sources(Vec<String>),
    Uri(String, String),
    Captured(String),
    /// Configuración recibida del dashboard por `/api/device/sync`.
    RemoteConfig(report::RemoteConfig),
}

enum Cmd {
    Capture,
    /// Nueva línea A→B para contar sin cortar la cámara.
    Line(Option<(f32, f32, f32, f32)>),
    /// Invierte qué lado de la línea cuenta como entrada.
    Flip(bool),
    /// Qué clases de objeto se dibujan y se cuentan.
    Classes(Vec<bool>),
    /// Cambios remotos aplicados sin cortar el stream RTSP.
    LiveUpdate {
        detect: bool,
        conf: f32,
        night: bool,
        track: bool,
        flip: bool,
    },
}

/// Configuración que el panel guarda en `panel_config.txt`, al lado del programa.
#[derive(Clone)]
struct PanelConfig {
    cameras: Vec<Camera>,
    selected: usize,
    url: String,
    quality: usize,
    detect: bool,
    sens: u32,
    night: bool,
    track: bool,
    infer_every: u32,
    batch: u32,
    transport: u8,
    server_on: bool,
    server_url: String,
    restream_on: bool,
    restream_url: String,
    line: Option<(f32, f32, f32, f32)>,
    line_flip: bool,
    /// Muestra los campos de usuario y clave de la fuente.
    show_credentials: bool,
    /// Clases de objeto activas (una por cada nombre de CLASES).
    classes: Vec<bool>,
    /// Lista cruda de nombres pedidos en `classes = ...` (para modelos propios).
    classes_raw: Vec<String>,
    /// Dispositivo de inferencia OpenVINO: CPU, GPU, NPU o AUTO.
    device: String,
    /// Ruta opcional a un modelo OpenVINO propio (.xml o carpeta).
    custom_model: String,
    /// Días de retención de capturas (0 = sin límite).
    retention_days: u32,
    /// Tope total en MB de capturas (0 = sin tope).
    max_storage_mb: u64,
    /// Clave opcional para la cabecera `x-api-key` del dashboard.
    api_key: String,
    /// Segundos de espera del micro-lote de eventos antes de enviarlo.
    event_batch_sec: u32,
    /// Segundos entre latidos (`heartbeat=1`) al dashboard.
    heartbeat_sec: u32,
    /// Segundos entre consultas de sincronización.
    sync_poll_sec: u32,
    /// Cuadros por segundo de la vista previa remota (default 2).
    preview_fps: u32,
}

impl Default for PanelConfig {
    fn default() -> Self {
        Self {
            cameras: Vec::new(),
            selected: 0,
            url: String::new(),
            quality: 0,
            detect: true,
            sens: 85,
            night: false,
            track: true,
            infer_every: 1,
            batch: 1,
            transport: 0,
            server_on: false,
            server_url: String::new(),
            restream_on: false,
            restream_url: String::new(),
            line: None,
            line_flip: false,
            show_credentials: false,
            classes: vec![true; CLASES.len()],
            classes_raw: Vec::new(),
            device: "CPU".into(),
            custom_model: String::new(),
            retention_days: 7,
            max_storage_mb: 500,
            api_key: String::new(),
            event_batch_sec: 3,
            heartbeat_sec: 60,
            sync_poll_sec: 5,
            preview_fps: 2,
        }
    }
}

impl PanelConfig {
    /// Lee `panel_config.txt`. Si falta o está roto, usa los valores por defecto.
    fn load() -> Self {
        let mut c = PanelConfig::default();
        let Some(path) = buscar(&["panel_config.txt"]) else {
            return c;
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return c;
        };
        let mut cams: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
        for raw in text.lines() {
            let row = raw.trim();
            if row.is_empty() || row.starts_with('#') {
                continue;
            }
            let Some((key, value)) = row.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "url" => c.url = value.to_string(),
                "selected" => c.selected = value.parse().unwrap_or(0),
                "quality" => c.quality = value.parse().unwrap_or(0).min(1),
                "detect" => c.detect = parse_on(value),
                "sens" => c.sens = value.parse().unwrap_or(85).min(100),
                "night" => c.night = parse_on(value),
                "track" => c.track = parse_on(value),
                "infer_every" => c.infer_every = value.parse().unwrap_or(1).clamp(1, 10),
                "batch" => c.batch = value.parse().unwrap_or(1).clamp(1, 8),
                "transport" => {
                    c.transport = match value {
                        "tcp" => 1,
                        "udp" => 2,
                        _ => 0,
                    }
                }
                "server_on" => c.server_on = parse_on(value),
                "server_url" => c.server_url = value.to_string(),
                "restream_on" => c.restream_on = parse_on(value),
                "restream_url" => c.restream_url = value.to_string(),
                "line" => c.line = parse_line_points(value),
                "line_flip" => c.line_flip = parse_on(value),
                "show_credentials" => c.show_credentials = parse_on(value),
                "classes" => {
                    c.classes_raw = value
                        .split(',')
                        .map(|n| n.trim().to_lowercase())
                        .filter(|n| !n.is_empty())
                        .collect();
                    c.classes = parse_classes(value);
                }
                "device" => {
                    let up = value.trim().to_ascii_uppercase();
                    if matches!(up.as_str(), "CPU" | "GPU" | "NPU" | "AUTO") {
                        c.device = up;
                    }
                }
                "custom_model" => c.custom_model = value.to_string(),
                "retention_days" => c.retention_days = value.parse().unwrap_or(7).min(365),
                "max_storage_mb" => c.max_storage_mb = value.parse().unwrap_or(500).min(50_000),
                "api_key" => c.api_key = value.to_string(),
                "event_batch_sec" => c.event_batch_sec = value.parse().unwrap_or(3).clamp(1, 60),
                "heartbeat_sec" => c.heartbeat_sec = value.parse().unwrap_or(60).clamp(5, 600),
                "sync_poll_sec" => c.sync_poll_sec = value.parse().unwrap_or(5).clamp(2, 60),
                "preview_fps" => c.preview_fps = value.parse().unwrap_or(2).clamp(1, 10),
                _ => {
                    if let Some(rest) = key.strip_prefix("camera") {
                        if let Some((idx, field)) = rest.split_once('_') {
                            if let Ok(i) = idx.parse::<usize>() {
                                let slot = cams.entry(i).or_default();
                                if field == "name" {
                                    slot.0 = value.to_string();
                                } else if field == "url" {
                                    slot.1 = value.to_string();
                                } else if field == "yt" {
                                    slot.2 = value.to_string();
                                }
                            }
                        }
                    }
                }
            }
        }
        c.cameras = cams
            .into_values()
            .filter(|(_, url, _)| !url.is_empty())
            .map(|(name, url, yt)| {
                let name = if name.is_empty() { name_from_url(&url) } else { name };
                Camera {
                    name,
                    url,
                    yt: if yt.is_empty() { None } else { Some(yt) },
                }
            })
            .collect();
        if !c.cameras.is_empty() {
            c.selected = c.selected.min(c.cameras.len() - 1);
            if c.url.trim().is_empty() {
                c.url = c.cameras[c.selected].url.clone();
            }
        }
        c
    }
}

fn parse_on(value: &str) -> bool {
    matches!(
        value.trim().to_lowercase().as_str(),
        "1" | "true" | "si" | "sí" | "yes" | "on"
    )
}

/// Lee la lista de clases activas. Vacío o todas quiere decir todas.
fn parse_classes(value: &str) -> Vec<bool> {
    let pedidas: Vec<String> = value
        .split(',')
        .map(|n| n.trim().to_lowercase())
        .filter(|n| !n.is_empty())
        .collect();
    if pedidas.is_empty() {
        return vec![true; CLASES.len()];
    }
    CLASES
        .iter()
        .map(|n| pedidas.iter().any(|p| p == n))
        .collect()
}

/// Texto corto con las clases activas, para mostrar en el panel.
fn resumen_clases(clases: &[bool], names: &[String]) -> String {
    let activas: Vec<&str> = names
        .iter()
        .enumerate()
        .filter(|(i, _)| clases.get(*i).copied().unwrap_or(true))
        .map(|(_, n)| n.as_str())
        .collect();
    if activas.is_empty() {
        return "ninguna".into();
    }
    if activas.len() == names.len() {
        return "todas las del modelo".into();
    }
    if activas.len() <= 3 {
        return activas.join(", ");
    }
    format!("{}, {} y {} más", activas[0], activas[1], activas.len() - 2)
}

fn parse_line_points(value: &str) -> Option<(f32, f32, f32, f32)> {
    let nums: Vec<f32> = value
        .split(',')
        .filter_map(|n| n.trim().parse().ok())
        .collect();
    if nums.len() == 4 {
        Some((nums[0], nums[1], nums[2], nums[3]))
    } else {
        None
    }
}

/// Estado compartido entre el panel, el hilo de video y el hilo de control remoto.
struct SyncState {
    preview_until_ms: AtomicU64,
    preview_fps: AtomicU64,
    config_version: AtomicU64,
    privacy: AtomicBool,
    event_batch_sec: AtomicU64,
    heartbeat_sec: AtomicU64,
    sync_poll_sec: AtomicU64,
    preview_w: AtomicU64,
    preview_q: AtomicU64,
    inside: AtomicU64,
    server: Mutex<String>,
    api_key: Mutex<String>,
    camera: Mutex<String>,
}

impl SyncState {
    fn new(cfg: &PanelConfig) -> Self {
        let (pw, pq) = preview_profile(local_quality_str(cfg.quality));
        Self {
            preview_until_ms: AtomicU64::new(0),
            preview_fps: AtomicU64::new(cfg.preview_fps.clamp(1, 10) as u64),
            config_version: AtomicU64::new(0),
            privacy: AtomicBool::new(false),
            event_batch_sec: AtomicU64::new(cfg.event_batch_sec.clamp(1, 60) as u64),
            heartbeat_sec: AtomicU64::new(cfg.heartbeat_sec.clamp(5, 600) as u64),
            sync_poll_sec: AtomicU64::new(cfg.sync_poll_sec.clamp(2, 60) as u64),
            preview_w: AtomicU64::new(pw),
            preview_q: AtomicU64::new(pq),
            inside: AtomicU64::new(0),
            server: Mutex::new(String::new()),
            api_key: Mutex::new(cfg.api_key.clone()),
            camera: Mutex::new(String::new()),
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Ancho y calidad JPEG de la vista previa según la calidad elegida.
fn preview_profile(quality: &str) -> (u64, u64) {
    match quality {
        "720p" | "1080p" => (640, 50),
        _ => (480, 45),
    }
}

fn local_quality_str(quality: usize) -> &'static str {
    if quality == 1 {
        "720p"
    } else {
        "480p"
    }
}

fn remote_quality_index(q: &str) -> Option<usize> {
    match q {
        "480p" => Some(0),
        "720p" | "1080p" => Some(1),
        _ => None,
    }
}

/// Hilo de control: consulta `/api/device/sync`, actualiza la vista previa y
/// entrega configuraciones nuevas al panel.
fn spawn_sync_thread(state: Arc<SyncState>, remote_tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let mut last_heartbeat = Instant::now() - Duration::from_secs(3600);
        loop {
            let poll = state.sync_poll_sec.load(Ordering::Relaxed).clamp(2, 60);
            std::thread::sleep(Duration::from_secs(poll));
            let server = state.server.lock().map(|s| s.clone()).unwrap_or_default();
            if server.trim().is_empty() {
                last_heartbeat = Instant::now() - Duration::from_secs(3600);
                continue;
            }
            let camera = state.camera.lock().map(|s| s.clone()).unwrap_or_default();
            let ver = state.config_version.load(Ordering::Relaxed);
            let mut url = format!(
                "{}?camera={}&v={}",
                report::sync_url(&server),
                net::url_encode(&camera),
                ver
            );
            let hb = state.heartbeat_sec.load(Ordering::Relaxed).max(5);
            if last_heartbeat.elapsed() >= Duration::from_secs(hb) {
                url.push_str(&format!(
                    "&heartbeat=1&inside={}",
                    state.inside.load(Ordering::Relaxed)
                ));
                last_heartbeat = Instant::now();
            }
            let key = state.api_key.lock().map(|s| s.clone()).unwrap_or_default();
            let key_opt = if key.trim().is_empty() { None } else { Some(key.as_str()) };
            let Ok(body) = net::get_json(&url, key_opt) else {
                continue;
            };
            let Some(sync) = report::parse_sync(&body) else {
                continue;
            };
            let now = now_ms();
            if let Some(active) = sync.preview_active {
                if active {
                    let until = sync
                        .preview_until_ms
                        .filter(|u| *u > now)
                        .unwrap_or(now + 120_000);
                    state.preview_until_ms.store(until, Ordering::Relaxed);
                } else {
                    state.preview_until_ms.store(0, Ordering::Relaxed);
                }
            } else if let Some(until) = sync.preview_until_ms {
                state.preview_until_ms.store(until, Ordering::Relaxed);
            }
            if let Some(fps) = sync.preview_fps {
                state.preview_fps.store(fps.clamp(1, 10), Ordering::Relaxed);
            }
            if let Some(cfg) = sync.config {
                let local = state.config_version.load(Ordering::Relaxed);
                if cfg.config_version > local {
                    state.config_version.store(cfg.config_version, Ordering::Relaxed);
                    if remote_tx.send(Msg::RemoteConfig(cfg)).is_err() {
                        return;
                    }
                }
            }
        }
    });
}

struct Params {
    url: String,
    name: String,
    imgsz: usize,
    conf: f32,
    detect: bool,
    night: bool,
    track: bool,
    infer_every: u32,
    batch: u32,
    transport: Transport,
    line: Option<(f32, f32, f32, f32)>,
    line_flip: bool,
    classes: Vec<bool>,
    server: Option<String>,
    restream: Option<String>,
    device: String,
    custom_model: String,
    sync: Arc<SyncState>,
}

struct Panel {
    msg_rx: Receiver<Msg>,
    msg_tx: SyncSender<Msg>,
    pending_url: Option<String>,
    cmd_tx: Option<Sender<Cmd>>,
    frame: Option<std::sync::Arc<RenderImage>>,
    fw: u32,
    fh: u32,
    fps: f32,
    infer_ms: f32,
    objs: usize,
    cameras: Vec<Camera>,
    selected: usize,
    quality: usize,
    remote_quality: String,
    detect: bool,
    sens: u32,
    night: bool,
    privacy: bool,
    remote_rx: Receiver<Msg>,
    sync: Arc<SyncState>,
    event_batch_sec: u32,
    heartbeat_sec: u32,
    sync_poll_sec: u32,
    preview_fps: u32,
    remote_applying: bool,
    dirty: bool,
    busy_onvif: bool,
    devices: Vec<Device>,
    url_input: Entity<TextInput>,
    user_input: Entity<TextInput>,
    pass_input: Entity<TextInput>,
    status: String,
    error: Option<String>,
    det_total: u64,
    captures: u32,
    hours: [u32; 12],
    started: Instant,
    last_frame: Instant,
    // Estadísticas en vivo de la fuente.
    connected: bool,
    codec: String,
    src_fps: f32,
    leidos: u64,
    bytes_total: u64,
    drops: u64,
    reconexiones: u32,
    fps_hist: VecDeque<f32>,
    stream_start: Instant,
    last_sample: Instant,
    // Opciones avanzadas y conteo.
    track: bool,
    infer_every: u32,
    batch: u32,
    transport: u8,
    server_url: Entity<TextInput>,
    server_key: Entity<TextInput>,
    server_on: bool,
    restream_url: Entity<TextInput>,
    restream_on: bool,
    show_advanced: bool,
    show_inputs: bool,
    source_kind: u8,
    source_input: Entity<TextInput>,
    dshow_devices: Vec<String>,
    line: Option<(f32, f32, f32, f32)>,
    /// Si está activo, cruzar hacia B cuenta como salida.
    line_flip: bool,
    /// Muestra los campos de usuario y clave.
    show_credentials: bool,
    /// Clases de objeto activas.
    classes: Vec<bool>,
    classes_raw: Vec<String>,
    show_classes: bool,
    device: String,
    custom_model_input: Entity<TextInput>,
    retention_days: u32,
    max_storage_mb: u64,
    model_label: String,
    active_device: String,
    available_devices: Vec<String>,
    model_names: Vec<String>,
    /// Link de YouTube que se está resolviendo con yt-dlp.
    pending_yt: Option<String>,
    /// Último intento de reconectar por falta de cuadros.
    recover_at: Instant,
    draw_mode: u8,
    temp_a: Option<(f32, f32)>,
    in_count: u32,
    out_count: u32,
    tracks_now: usize,
    /// Rectángulo del video en la ventana, para pasar los clics a 0..1.
    video_rect: Rc<Cell<(f32, f32, f32, f32)>>,
}

impl Panel {
    fn new(msg_rx: Receiver<Msg>, msg_tx: SyncSender<Msg>, initial: Option<String>, cx: &mut Context<Self>) -> Self {
        let cfg = PanelConfig::load();
        let url_input = cx.new(|cx| {
            TextInput::with_text("rtsp://usuario:clave@192.168.0.10:554/stream1", &cfg.url, cx)
        });
        let user_input = cx.new(|cx| TextInput::new("usuario", cx));
        let pass_input = cx.new(|cx| TextInput::new("clave", cx));
        let server_url = cx.new(|cx| {
            TextInput::with_text(
                "https://tu-dashboard.vercel.app/api/events",
                &cfg.server_url,
                cx,
            )
        });
        let server_key = cx.new(|cx| {
            TextInput::with_text("Clave API opcional (x-api-key)", &cfg.api_key, cx)
        });
        let (remote_tx, remote_rx) = mpsc::channel::<Msg>();
        let sync = Arc::new(SyncState::new(&cfg));
        spawn_sync_thread(sync.clone(), remote_tx);
        let restream_url = cx.new(|cx| {
            TextInput::with_text("rtsp://192.168.0.50:8554/preview", &cfg.restream_url, cx)
        });
        let custom_model_input = cx.new(|cx| {
            TextInput::with_text(
                "models/mi_modelo_openvino_model/best.xml (vacío = YOLO26n)",
                &cfg.custom_model,
                cx,
            )
        });
        let source_input = cx.new(|cx| TextInput::new("Dirección, dispositivo o link", cx));

        cx.spawn(async move |this, cx| loop {
            let _ = this.update(cx, |panel, cx| {
                let mut changed = false;
                loop {
                    let incoming = match panel.remote_rx.try_recv() {
                        Ok(m) => m,
                        Err(_) => match panel.msg_rx.try_recv() {
                            Ok(m) => m,
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => {
                                changed = true;
                                break;
                            }
                        },
                    };
                    match incoming {
                        Msg::Frame { pixels, w, h, fps, infer_ms, objs, leidos, bytes, drops, reconexiones, in_count, out_count, ids } => {
                            if panel.frame.is_none() {
                                panel.status = "En vivo".into();
                            }
                            panel.connected = true;
                            panel.leidos = leidos;
                            panel.bytes_total = bytes;
                            panel.drops = drops;
                            panel.reconexiones = reconexiones;
                            panel.in_count = in_count;
                            panel.out_count = out_count;
                            panel.tracks_now = ids;
                            if panel.last_sample.elapsed() >= Duration::from_millis(500) {
                                panel.fps_hist.push_back(fps);
                                if panel.fps_hist.len() > 40 {
                                    panel.fps_hist.pop_front();
                                }
                                panel.last_sample = Instant::now();
                            }
                            if let Some(buf) = image::RgbaImage::from_raw(w, h, pixels) {
                                panel.frame = Some(std::sync::Arc::new(RenderImage::new([image::Frame::new(buf)])));
                            }
                            panel.fw = w;
                            panel.fh = h;
                            panel.fps = fps;
                            panel.infer_ms = infer_ms;
                            panel.objs = objs;
                            panel.last_frame = Instant::now();
                            panel.error = None;
                            if objs > 0 {
                                panel.det_total += objs as u64;
                                let hour = local_now().hour as usize;
                                panel.hours[(hour / 2) % 12] += objs as u32;
                            }
                            changed = true;
                        }
                        Msg::Info { w, h, codec, src_fps } => {
                            panel.fw = w;
                            panel.fh = h;
                            panel.codec = codec;
                            panel.src_fps = src_fps;
                            panel.connected = true;
                            changed = true;
                        }
                        Msg::Model { label, device, imgsz: _, names, available } => {
                            panel.model_label = label;
                            panel.active_device = device;
                            panel.available_devices = available;
                            if !names.is_empty() && names != panel.model_names {
                                let nuevas: Vec<bool> = if !panel.classes_raw.is_empty()
                                    && panel.model_names.len() == CLASES.len()
                                {
                                    names
                                        .iter()
                                        .map(|n| {
                                            let low = n.to_lowercase();
                                            panel.classes_raw.iter().any(|p| p == &low)
                                        })
                                        .collect()
                                } else {
                                    names
                                        .iter()
                                        .map(|n| {
                                            panel
                                                .model_names
                                                .iter()
                                                .position(|old| old == n)
                                                .and_then(|idx| panel.classes.get(idx).copied())
                                                .unwrap_or(true)
                                        })
                                        .collect()
                                };
                                panel.model_names = names;
                                panel.classes = nuevas;
                                panel.send_line(Cmd::Classes(panel.classes.clone()));
                            }
                            changed = true;
                        }
                        Msg::Status(s) => {
                            panel.status = s;
                            changed = true;
                        }
                        Msg::Error(e) => {
                            panel.error = Some(e);
                            panel.frame = None;
                            panel.connected = false;
                            panel.cmd_tx = None;
                            panel.pending_yt = None;
                            changed = true;
                        }
                        Msg::Devices(list) => {
                            panel.busy_onvif = false;
                            panel.status = if list.is_empty() {
                                "No apareció ninguna cámara ONVIF. Revisá que estén en la misma red.".into()
                            } else {
                                format!("{} cámara(s) ONVIF encontradas.", list.len())
                            };
                            panel.devices = list;
                            changed = true;
                        }
                        Msg::Sources(list) => {
                            panel.dshow_devices = list;
                            panel.status = if panel.dshow_devices.is_empty() {
                                "No encontré cámaras ni capturadoras de video.".into()
                            } else {
                                format!("{} dispositivo(s) encontrados. Elegí uno.", panel.dshow_devices.len())
                            };
                            changed = true;
                        }
                        Msg::Uri(name, url) => {
                            let yt = panel.pending_yt.take();
                            panel.pending_url = Some(url.clone());
                            panel.error = None;
                            if let Some(i) = panel.cameras.iter().position(|c| c.url == url) {
                                panel.selected = i;
                                if yt.is_some() {
                                    panel.cameras[i].yt = yt;
                                }
                            } else if !url.is_empty() {
                                panel.cameras.push(Camera { name, url, yt });
                                panel.selected = panel.cameras.len() - 1;
                            }
                            panel.privacy = false;
                            panel.start(cx);
                            changed = true;
                        }
                        Msg::Captured(path) => {
                            panel.captures += 1;
                            panel.status = path;
                            changed = true;
                        }
                        Msg::RemoteConfig(cfg) => {
                            panel.apply_remote(cfg, cx);
                            changed = true;
                        }
                    }
                }
                // Vigilante: si la fuente se quedó sin cuadros, reconecta sola.
                if panel.cmd_tx.is_some()
                    && panel.connected
                    && panel.last_frame.elapsed() > Duration::from_secs(15)
                    && panel.recover_at.elapsed() > Duration::from_secs(30)
                {
                    panel.recover_at = Instant::now();
                    let yt = panel.cameras.get(panel.selected).and_then(|c| c.yt.clone());
                    match yt {
                        Some(link) => {
                            log_step("panel: el video se quedó quieto, pido un enlace nuevo de YouTube");
                            panel.resolve_youtube(link, cx);
                        }
                        None => {
                            log_step("panel: el video se quedó quieto, reconecto la fuente");
                            panel.start(cx);
                        }
                    }
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            });
            cx.background_executor().timer(Duration::from_millis(20)).await;
        })
        .detach();

        let mut panel = Panel {
            msg_rx,
            msg_tx,
            pending_url: None,
            cmd_tx: None,
            frame: None,
            fw: 0,
            fh: 0,
            fps: 0.0,
            infer_ms: 0.0,
            objs: 0,
            cameras: cfg.cameras.clone(),
            selected: cfg.selected,
            quality: cfg.quality,
            remote_quality: local_quality_str(cfg.quality).to_string(),
            detect: cfg.detect,
            sens: cfg.sens,
            night: cfg.night,
            privacy: false,
            remote_rx,
            sync,
            event_batch_sec: cfg.event_batch_sec,
            heartbeat_sec: cfg.heartbeat_sec,
            sync_poll_sec: cfg.sync_poll_sec,
            preview_fps: cfg.preview_fps,
            remote_applying: false,
            dirty: false,
            busy_onvif: false,
            devices: Vec::new(),
            url_input,
            user_input,
            pass_input,
            server_url,
            server_key,
            server_on: cfg.server_on,
            restream_url,
            restream_on: cfg.restream_on,
            show_advanced: false,
            show_inputs: false,
            source_kind: 0,
            source_input,
            dshow_devices: Vec::new(),
            track: cfg.track,
            infer_every: cfg.infer_every,
            batch: cfg.batch,
            transport: cfg.transport,
            line: cfg.line,
            line_flip: cfg.line_flip,
            show_credentials: cfg.show_credentials,
            classes: cfg.classes.clone(),
            classes_raw: cfg.classes_raw.clone(),
            show_classes: false,
            device: cfg.device.clone(),
            custom_model_input,
            retention_days: cfg.retention_days,
            max_storage_mb: cfg.max_storage_mb,
            model_label: String::new(),
            active_device: cfg.device.clone(),
            available_devices: Vec::new(),
            model_names: CLASES.iter().map(|s| s.to_string()).collect(),
            pending_yt: None,
            recover_at: Instant::now(),
            draw_mode: 0,
            temp_a: None,
            in_count: 0,
            out_count: 0,
            tracks_now: 0,
            video_rect: Rc::new(Cell::new((0.0, 0.0, 0.0, 0.0))),
            status: "Elegí una fuente: pega una dirección RTSP, abrí un archivo o buscá cámaras ONVIF.".into(),
            error: None,
            det_total: 0,
            captures: 0,
            hours: [0; 12],
            started: Instant::now(),
            last_frame: Instant::now(),
            connected: false,
            codec: String::new(),
            src_fps: 0.0,
            leidos: 0,
            bytes_total: 0,
            drops: 0,
            reconexiones: 0,
            fps_hist: VecDeque::new(),
            stream_start: Instant::now(),
            last_sample: Instant::now(),
        };
        if let Some(url) = initial {
            let name = name_from_url(&url);
            panel.cameras.push(Camera { name, url, yt: None });
            panel.selected = panel.cameras.len() - 1;
            let _ = save_panel_config(&panel, cx);
            panel.start(cx);
        } else if storage::running_from_temp() {
            panel.status = "Aviso: estás abriendo la app desde un ZIP o carpeta temporal. Descomprimila en una carpeta normal para guardar configuración y evitar residuos.".into();
        } else if !panel.cameras.is_empty() {
            panel.status = format!(
                "Configuración cargada: {} cámara(s). Tocá Iniciar para abrir la elegida.",
                panel.cameras.len()
            );
        }
        panel.push_config(cx);
        panel
    }

    fn open_source(&mut self, url: String, cx: &mut Context<Self>) {
        let url = url.trim().to_string();
        if url.is_empty() {
            self.error = Some("La fuente está vacía.".into());
            cx.notify();
            return;
        }
        let name = name_from_url(&url);
        if let Some(i) = self.cameras.iter().position(|c| c.url == url) {
            self.selected = i;
        } else {
            self.cameras.push(Camera { name, url: url.clone(), yt: None });
            self.selected = self.cameras.len() - 1;
        }
        self.privacy = false;
        self.start(cx);
    }

    fn add_from_input(&mut self, cx: &mut Context<Self>) {
        let value = self.source_input.read(cx).text().trim().to_string();
        if value.is_empty() {
            self.error = Some("Escribí el dato de la fuente.".into());
            cx.notify();
            return;
        }
        let kind = self.source_kind;
        self.show_inputs = false;
        match kind {
            1 | 2 => self.open_source(format!("dshow:{value}"), cx),
            3 => self.resolve_youtube(value, cx),
            _ => self.open_source(value, cx),
        }
    }

    fn resolve_youtube(&mut self, link: String, cx: &mut Context<Self>) {
        self.status = "Resolviendo el video de YouTube...".into();
        self.error = None;
        cx.notify();
        self.pending_yt = Some(link.clone());
        let tx = self.msg_tx.clone();
        std::thread::spawn(move || {
            let mut c = Command::new("yt-dlp");
            c.args(["--no-cache-dir", "-g", "-f", "best[height<=720]/best", &link]);
            silent(&mut c);
            match c.output() {
                Ok(o) if o.status.success() => {
                    let url = String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if url.is_empty() {
                        let _ = tx.send(Msg::Error("yt-dlp no devolvió una dirección.".into()));
                    } else {
                        let _ = tx.send(Msg::Uri("YouTube".into(), url));
                    }
                }
                Ok(o) => {
                    let e = String::from_utf8_lossy(&o.stderr)
                        .lines()
                        .last()
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let _ = tx.send(Msg::Error(format!("No pude leer YouTube (yt-dlp): {e}")));
                }
                Err(_) => {
                    let _ = tx.send(Msg::Error(
                        "No encuentro yt-dlp. Instalalo para abrir links de YouTube.".into(),
                    ));
                }
            }
        });
    }

    fn list_dshow(&mut self, cx: &mut Context<Self>) {
        self.status = "Buscando cámaras y capturadoras...".into();
        cx.notify();
        let tx = self.msg_tx.clone();
        let ff = buscar(&["ffmpeg/ffmpeg.exe", "ffmpeg.exe"])
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "ffmpeg".into());
        std::thread::spawn(move || {
            let mut c = Command::new(ff);
            c.args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"]);
            silent(&mut c);
            let mut list = Vec::new();
            if let Ok(o) = c.output() {
                for line in String::from_utf8_lossy(&o.stderr).lines() {
                    if line.contains("(video)") {
                        if let (Some(a), Some(b)) = (line.find('"'), line.rfind('"')) {
                            if b > a {
                                list.push(line[a + 1..b].to_string());
                            }
                        }
                    }
                }
            }
            let _ = tx.send(Msg::Sources(list));
        });
    }

    /// `x` e `y` ya vienen medidos dentro del video.
    fn on_video_click(&mut self, x: f32, y: f32, vw: f32, vh: f32, cx: &mut Context<Self>) {
        log_step(&format!(
            "panel: clic en el video ({x:.1},{y:.1}) de {vw:.1}x{vh:.1} (modo {})",
            self.draw_mode
        ));
        if self.draw_mode == 0 || vw <= 0.0 || vh <= 0.0 {
            return;
        }
        let nx = (x / vw).clamp(0.0, 1.0);
        let ny = (y / vh).clamp(0.0, 1.0);
        if self.draw_mode == 1 {
            self.temp_a = Some((nx, ny));
            self.draw_mode = 2;
            // Muestra el punto A sin cortar la cámara.
            self.send_line(Cmd::Line(Some((nx, ny, nx, ny))));
            self.status = "Punto A marcado. Ahora tocá el punto B.".into();
        } else if let Some((ax, ay)) = self.temp_a {
            self.line = Some((ax, ay, nx, ny));
            self.draw_mode = 0;
            self.temp_a = None;
            self.dirty = true;
            self.in_count = 0;
            self.out_count = 0;
            self.send_line(Cmd::Line(self.line));
            self.status =
                "Línea A→B aplicada. Tocá Guardar cambios para conservarla al cerrar.".into();
        }
        cx.notify();
    }

    /// Manda un comando al hilo de video, si hay una cámara abierta.
    fn send_line(&mut self, cmd: Cmd) {
        if let Some(tx) = self.cmd_tx.as_ref() {
            let _ = tx.send(cmd);
        }
    }

    /// Guarda la configuración del panel en `panel_config.txt`.
    fn save_settings(&mut self, cx: &mut Context<Self>) {
        match save_panel_config(self, cx) {
            Ok(path) => {
                self.dirty = false;
                self.error = None;
                self.status = format!("Cambios guardados en {}", path.display());
                log_step(&format!("panel: configuración guardada en {}", path.display()));
            }
            Err(e) => {
                self.error = Some(format!("No pude guardar la configuración: {e}"));
            }
        }
        self.push_config(cx);
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        self.privacy = false;
        self.start(cx);
        self.save_settings(cx);
        self.show_advanced = false;
        self.show_inputs = false;
    }

    fn conf(&self) -> f32 {
        0.05 + (100 - self.sens.min(100)) as f32 / 100.0 * 0.7
    }

    fn imgsz(&self) -> usize {
        if self.quality == 1 { 480 } else { 320 }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.privacy {
            self.stop(cx);
            return;
        }
        let Some(cam) = self.cameras.get(self.selected).cloned() else {
            self.error = Some("No hay ninguna fuente elegida.".into());
            cx.notify();
            return;
        };
        let server = if self.server_on {
            let s = self.server_url.read(cx).text().trim().to_string();
            if s.is_empty() { None } else { Some(s) }
        } else {
            None
        };
        let restream = if self.restream_on {
            let s = self.restream_url.read(cx).text().trim().to_string();
            if s.is_empty() { None } else { Some(s) }
        } else {
            None
        };
        let custom_model = self.custom_model_input.read(cx).text().trim().to_string();
        let api_key = if self.server_on {
            self.server_key.read(cx).text().trim().to_string()
        } else {
            String::new()
        };
        if let Ok(mut s) = self.sync.server.lock() {
            *s = server.clone().unwrap_or_default();
        }
        if let Ok(mut s) = self.sync.api_key.lock() {
            *s = api_key;
        }
        if let Ok(mut s) = self.sync.camera.lock() {
            *s = cam.name.clone();
        }
        self.sync.privacy.store(self.privacy, Ordering::Relaxed);
        self.sync.event_batch_sec.store(self.event_batch_sec.clamp(1, 60) as u64, Ordering::Relaxed);
        self.sync.heartbeat_sec.store(self.heartbeat_sec.clamp(5, 600) as u64, Ordering::Relaxed);
        self.sync.sync_poll_sec.store(self.sync_poll_sec.clamp(2, 60) as u64, Ordering::Relaxed);
        self.sync.preview_fps.store(self.preview_fps.clamp(1, 10) as u64, Ordering::Relaxed);
        let (pw, pq) = preview_profile(&self.remote_quality);
        self.sync.preview_w.store(pw, Ordering::Relaxed);
        self.sync.preview_q.store(pq, Ordering::Relaxed);
        self.sync.inside.store(0, Ordering::Relaxed);
        let params = Params {
            url: cam.url.clone(),
            name: cam.name.clone(),
            imgsz: self.imgsz(),
            conf: self.conf(),
            detect: self.detect,
            night: self.night,
            track: self.track,
            infer_every: self.infer_every,
            batch: self.batch,
            transport: match self.transport {
                1 => Transport::Tcp,
                2 => Transport::Udp,
                _ => Transport::Auto,
            },
            line: self.line,
            line_flip: self.line_flip,
            classes: self.classes.clone(),
            server,
            restream,
            device: self.device.clone(),
            custom_model,
            sync: self.sync.clone(),
        };
        let (tx, rx) = mpsc::sync_channel::<Msg>(4);
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        self.msg_rx = rx;
        self.msg_tx = tx.clone();
        self.cmd_tx = Some(cmd_tx);
        self.frame = None;
        self.error = None;
        self.fps = 0.0;
        self.objs = 0;
        self.status = format!("Abriendo {} ...", cam.name);
        self.dirty = false;
        self.in_count = 0;
        self.out_count = 0;
        self.tracks_now = 0;
        self.connected = false;
        self.codec.clear();
        self.src_fps = 0.0;
        self.leidos = 0;
        self.bytes_total = 0;
        self.drops = 0;
        self.reconexiones = 0;
        self.fps_hist.clear();
        self.stream_start = Instant::now();
        self.last_sample = Instant::now();
        std::thread::spawn(move || worker(params, tx, cmd_rx));
        // Lo que se abre queda guardado aunque cierren la app sin tocar Guardar.
        let _ = save_panel_config(self, cx);
        if !self.remote_applying {
            self.push_config(cx);
        }
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.cmd_tx = None;
        let (tx, rx) = mpsc::sync_channel::<Msg>(4);
        self.msg_rx = rx;
        self.msg_tx = tx;
        self.frame = None;
        self.fps = 0.0;
        self.objs = 0;
        self.connected = false;
        self.sync.privacy.store(self.privacy, Ordering::Relaxed);
        cx.notify();
    }

    /// Corta el video y cierra los procesos auxiliares que quedaron abiertos.
    fn stop_background(&mut self, cx: &mut Context<Self>) {
        let n = cerrar_procesos_hijos();
        self.disconnect(cx);
        self.status = if n == 0 {
            "Detenido. No quedaban procesos en segundo plano.".into()
        } else {
            format!("Detenido. Cerré {n} proceso(s) en segundo plano.")
        };
        log_step(&format!("panel: detener, cerré {n} proceso(s) en segundo plano"));
        cx.notify();
    }

    /// Corta el video y deja el panel vacío.
    fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
        self.privacy = false;
        self.error = None;
        self.codec.clear();
        self.src_fps = 0.0;
        self.leidos = 0;
        self.bytes_total = 0;
        self.drops = 0;
        self.reconexiones = 0;
        self.infer_ms = 0.0;
        self.fw = 0;
        self.fh = 0;
        self.fps_hist.clear();
        self.stream_start = Instant::now();
        self.status = "Desconectado. El video y las estadísticas quedaron vacíos.".into();
        cx.notify();
    }

    fn open_url(&mut self, cx: &mut Context<Self>) {
        let url = self.url_input.read(cx).text().trim().to_string();
        if url.is_empty() {
            self.error = Some("Escribí una dirección RTSP o elegí un archivo.".into());
            cx.notify();
            return;
        }
        let name = name_from_url(&url);
        if let Some(i) = self.cameras.iter().position(|c| c.url == url) {
            self.selected = i;
        } else {
            self.cameras.push(Camera { name, url, yt: None });
            self.selected = self.cameras.len() - 1;
        }
        self.privacy = false;
        self.start(cx);
    }

    fn pick_file(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = dialog::elegir_video() {
            let name = PathBuf::from(&path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "archivo".into());
            self.cameras.push(Camera { name, url: path, yt: None });
            self.selected = self.cameras.len() - 1;
            self.privacy = false;
            self.start(cx);
        }
    }

    fn discover(&mut self, cx: &mut Context<Self>) {
        if self.busy_onvif {
            return;
        }
        self.busy_onvif = true;
        self.devices.clear();
        self.status = "Buscando cámaras ONVIF en la red (3 segundos)...".into();
        cx.notify();
        let tx = self.msg_tx.clone();
        std::thread::spawn(move || {
            let list = onvif::discover(Duration::from_secs(3));
            let _ = tx.send(Msg::Devices(list));
        });
    }

    fn resolve(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(dev) = self.devices.get(index).cloned() else { return };
        let user = self.user_input.read(cx).text().trim().to_string();
        let pass = self.pass_input.read(cx).text().to_string();
        self.status = format!("Pidiendo la dirección RTSP de {} ...", dev.name);
        self.error = None;
        cx.notify();
        let tx = self.msg_tx.clone();
        std::thread::spawn(move || {
            let msg = match onvif::stream_uri(&dev.xaddr, &user, &pass) {
                Ok(url) => Msg::Uri(dev.name, url),
                Err(e) => Msg::Error(format!("{}: {e}", dev.name)),
            };
            let _ = tx.send(msg);
        });
    }

    fn capture(&mut self, cx: &mut Context<Self>) {
        if let Some(tx) = self.cmd_tx.as_ref() {
            let _ = tx.send(Cmd::Capture);
            self.status = "Guardando captura...".into();
        } else {
            self.error = Some("No hay video activo para capturar.".into());
        }
        cx.notify();
    }

    fn toggle_privacy(&mut self, cx: &mut Context<Self>) {
        self.privacy = !self.privacy;
        self.sync.privacy.store(self.privacy, Ordering::Relaxed);
        if self.privacy {
            self.stop(cx);
            self.status = "Modo privacidad: la cámara está en pausa.".into();
            self.push_config(cx);
        } else if !self.cameras.is_empty() {
            self.start(cx);
        }
        cx.notify();
    }

    fn desktop_remote_config(&self, cx: &Context<Self>) -> report::RemoteConfig {
        let _ = cx;
        let active_camera = self
            .cameras
            .get(self.selected)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let available_cameras = self.cameras.iter().map(|c| c.name.clone()).collect();
        let quality = if self.remote_quality.is_empty() {
            local_quality_str(self.quality).to_string()
        } else {
            self.remote_quality.clone()
        };
        report::RemoteConfig {
            config_version: self.sync.config_version.load(Ordering::Relaxed),
            active_camera,
            available_cameras,
            quality,
            detect: self.detect,
            sensitivity: self.sens,
            track: self.track,
            night: self.night,
            line_flip: self.line_flip,
            infer_every: self.infer_every,
            privacy: self.privacy,
            event_batch_sec: self.event_batch_sec as u64,
            heartbeat_sec: self.heartbeat_sec as u64,
            sync_poll_sec: self.sync_poll_sec as u64,
            preview_fps: self.preview_fps as u64,
        }
    }

    /// Desktop → Web: manda los ajustes locales a `/api/camera/config`.
    fn push_config(&self, cx: &Context<Self>) {
        if self.remote_applying || !self.server_on {
            return;
        }
        let server = self.server_url.read(cx).text().trim().to_string();
        if server.is_empty() {
            return;
        }
        let key = self.server_key.read(cx).text().trim().to_string();
        if let Ok(mut s) = self.sync.server.lock() {
            *s = server.clone();
        }
        if let Ok(mut s) = self.sync.api_key.lock() {
            *s = key.clone();
        }
        let cfg = self.desktop_remote_config(cx);
        let body = report::config_json(&cfg, "desktop", cfg.config_version);
        let sync = self.sync.clone();
        std::thread::spawn(move || {
            let key_opt = if key.is_empty() { None } else { Some(key.as_str()) };
            match net::post_json_response(&report::config_url(&server), &body, key_opt) {
                Ok(resp) => {
                    if let Some(cfg) = report::parse_remote_config(&resp) {
                        let local = sync.config_version.load(Ordering::Relaxed);
                        if cfg.config_version > local {
                            sync.config_version.store(cfg.config_version, Ordering::Relaxed);
                        }
                    }
                }
                Err(e) => log_step(&format!("panel: no pude enviar la config al dashboard: {e}")),
            }
        });
    }

    /// Botones "Activar cámara 2 min" y "Detener": actualizan la vista previa al instante.
    fn set_preview(&mut self, active: bool, cx: &mut Context<Self>) {
        if active {
            let until = now_ms() + 120_000;
            self.sync.preview_until_ms.store(until, Ordering::Relaxed);
            if self.sync.preview_fps.load(Ordering::Relaxed) == 0 {
                self.sync.preview_fps.store(self.preview_fps.clamp(1, 10) as u64, Ordering::Relaxed);
            }
            self.status = "Vista previa activada por 2 minutos.".into();
        } else {
            self.sync.preview_until_ms.store(0, Ordering::Relaxed);
            self.status = "Vista previa detenida.".into();
        }
        if self.server_on {
            let server = self.server_url.read(cx).text().trim().to_string();
            if !server.is_empty() {
                let key = self.server_key.read(cx).text().trim().to_string();
                let body = report::preview_control_json(
                    active,
                    self.sync.config_version.load(Ordering::Relaxed),
                );
                std::thread::spawn(move || {
                    let key_opt = if key.is_empty() { None } else { Some(key.as_str()) };
                    let _ = net::post_json_response(&report::config_url(&server), &body, key_opt);
                });
            }
        }
        cx.notify();
    }

    /// Aplica en caliente la configuración que llegó del dashboard.
    fn apply_remote(&mut self, cfg: report::RemoteConfig, cx: &mut Context<Self>) {
        self.remote_applying = true;
        let prev_cam = self
            .cameras
            .get(self.selected)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let prev_remote_quality = self.remote_quality.clone();
        let prev_detect = self.detect;
        let prev_conf = self.conf();
        let prev_night = self.night;
        let prev_track = self.track;
        let prev_flip = self.line_flip;
        let prev_privacy = self.privacy;

        self.detect = cfg.detect;
        self.sens = cfg.sensitivity.clamp(0, 100);
        self.track = cfg.track;
        self.night = cfg.night;
        self.line_flip = cfg.line_flip;
        self.infer_every = cfg.infer_every.clamp(1, 10);
        self.event_batch_sec = cfg.event_batch_sec.clamp(1, 60) as u32;
        self.heartbeat_sec = cfg.heartbeat_sec.clamp(5, 600) as u32;
        self.sync_poll_sec = cfg.sync_poll_sec.clamp(2, 60) as u32;
        self.preview_fps = cfg.preview_fps.clamp(1, 10) as u32;
        self.privacy = cfg.privacy;

        self.sync.config_version.store(cfg.config_version, Ordering::Relaxed);
        self.sync.privacy.store(cfg.privacy, Ordering::Relaxed);
        self.sync.preview_fps.store(self.preview_fps as u64, Ordering::Relaxed);
        self.sync.event_batch_sec.store(self.event_batch_sec as u64, Ordering::Relaxed);
        self.sync.heartbeat_sec.store(self.heartbeat_sec as u64, Ordering::Relaxed);
        self.sync.sync_poll_sec.store(self.sync_poll_sec as u64, Ordering::Relaxed);
        let (pw, pq) = preview_profile(&cfg.quality);
        self.sync.preview_w.store(pw, Ordering::Relaxed);
        self.sync.preview_q.store(pq, Ordering::Relaxed);

        let quality_changed = cfg.quality != prev_remote_quality;
        if quality_changed {
            self.remote_quality = cfg.quality.clone();
        }
        if let Some(q) = remote_quality_index(&cfg.quality) {
            self.quality = q;
        }

        // Cámara activa: buscar por nombre o URL; si es una URL nueva, agregarla.
        let mut cam_changed = false;
        if !cfg.active_camera.is_empty() && cfg.active_camera != prev_cam {
            if let Some(i) = self
                .cameras
                .iter()
                .position(|c| c.name == cfg.active_camera || c.url == cfg.active_camera)
            {
                self.selected = i;
                cam_changed = true;
            } else if cfg.active_camera.contains("://") {
                let name = name_from_url(&cfg.active_camera);
                self.cameras.push(Camera {
                    name,
                    url: cfg.active_camera.clone(),
                    yt: None,
                });
                self.selected = self.cameras.len() - 1;
                cam_changed = true;
            }
        }

        let new_conf = self.conf();
        if prev_detect != self.detect
            || (prev_conf - new_conf).abs() > f32::EPSILON
            || prev_night != self.night
            || prev_track != self.track
            || prev_flip != self.line_flip
        {
            self.send_line(Cmd::LiveUpdate {
                detect: self.detect,
                conf: new_conf,
                night: self.night,
                track: self.track,
                flip: self.line_flip,
            });
        }

        if self.privacy {
            self.stop(cx);
        } else if cam_changed || quality_changed || prev_privacy {
            self.start(cx);
        }

        let _ = save_panel_config(self, cx);
        self.status = format!("Configuración remota aplicada (v{}).", cfg.config_version);
        self.remote_applying = false;
        cx.notify();
    }
}

/// Cierra los ffmpeg, ffprobe y yt-dlp que este programa dejó abiertos.
fn cerrar_procesos_hijos() -> usize {
    let mut sys = sysinfo::System::new_all();
    sys.refresh_all();
    let yo = sysinfo::get_current_pid().ok();
    let mut cerrados = 0usize;
    for proceso in sys.processes().values() {
        let nombre = proceso.name().to_string_lossy().to_lowercase();
        let auxiliar = nombre.starts_with("ffmpeg")
            || nombre.starts_with("ffprobe")
            || nombre.starts_with("yt-dlp");
        if !auxiliar || yo.is_none() || proceso.parent() != yo {
            continue;
        }
        if proceso.kill() {
            cerrados += 1;
        }
    }
    cerrados
}

fn name_from_url(url: &str) -> String {
    if let Some(dev) = url.strip_prefix("dshow:") {
        return format!("Cámara {dev}");
    }
    if let Some(rest) = url.split("://").nth(1) {
        let host = rest.split('/').next().unwrap_or(rest);
        let host = host.rsplit('@').next().unwrap_or(host);
        return format!("Cámara {host}");
    }
    PathBuf::from(url)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "Fuente".into())
}

/// Texto de `panel_config.txt`: ajustes, línea A→B y lista de cámaras.
fn panel_config_text(p: &Panel, cx: &Context<Panel>) -> String {
    let mut s = String::new();
    s.push_str("# Configuracion del panel CCTV.\n");
    s.push_str("# Se guarda al tocar \"Guardar cambios\". Podes editar a mano.\n");
    s.push_str(&format!("url = {}\n", p.url_input.read(cx).text().trim()));
    s.push_str(&format!("selected = {}\n", p.selected));
    s.push_str(&format!("quality = {}\n", p.quality));
    s.push_str(&format!("detect = {}\n", if p.detect { "true" } else { "false" }));
    s.push_str(&format!("sens = {}\n", p.sens));
    s.push_str(&format!("night = {}\n", if p.night { "true" } else { "false" }));
    s.push_str(&format!("track = {}\n", if p.track { "true" } else { "false" }));
    s.push_str(&format!("infer_every = {}\n", p.infer_every));
    s.push_str(&format!("batch = {}\n", p.batch));
    s.push_str(&format!(
        "transport = {}\n",
        match p.transport {
            1 => "tcp",
            2 => "udp",
            _ => "auto",
        }
    ));
    s.push_str(&format!("server_on = {}\n", if p.server_on { "true" } else { "false" }));
    s.push_str(&format!("server_url = {}\n", p.server_url.read(cx).text().trim()));
    s.push_str(&format!("restream_on = {}\n", if p.restream_on { "true" } else { "false" }));
    s.push_str(&format!(
        "restream_url = {}\n",
        p.restream_url.read(cx).text().trim()
    ));
    s.push_str(&format!(
        "line = {}\n",
        p.line
            .map(|(ax, ay, bx, by)| format!("{ax:.3},{ay:.3},{bx:.3},{by:.3}"))
            .unwrap_or_default()
    ));
    s.push_str(&format!(
        "line_flip = {}\n",
        if p.line_flip { "true" } else { "false" }
    ));
    s.push_str(&format!(
        "show_credentials = {}\n",
        if p.show_credentials { "true" } else { "false" }
    ));
    let activas: Vec<&str> = p
        .model_names
        .iter()
        .enumerate()
        .filter(|(i, _)| p.classes.get(*i).copied().unwrap_or(true))
        .map(|(_, n)| n.as_str())
        .collect();
    // Vacío quiere decir todas.
    let lista_clases = if activas.len() == p.model_names.len() {
        String::new()
    } else {
        activas.join(", ")
    };
    s.push_str(&format!("classes = {lista_clases}\n"));
    s.push_str(&format!("device = {}\n", p.device));
    s.push_str(&format!("custom_model = {}\n", p.custom_model_input.read(cx).text().trim()));
    s.push_str(&format!("retention_days = {}\n", p.retention_days));
    s.push_str(&format!("max_storage_mb = {}\n", p.max_storage_mb));
    s.push_str(&format!("api_key = {}\n", p.server_key.read(cx).text().trim()));
    s.push_str(&format!("event_batch_sec = {}\n", p.event_batch_sec));
    s.push_str(&format!("heartbeat_sec = {}\n", p.heartbeat_sec));
    s.push_str(&format!("sync_poll_sec = {}\n", p.sync_poll_sec));
    s.push_str(&format!("preview_fps = {}\n", p.preview_fps));
    for (i, cam) in p.cameras.iter().enumerate() {
        s.push_str(&format!("camera{i}_name = {}\n", cam.name));
        s.push_str(&format!("camera{i}_url = {}\n", cam.url));
        if let Some(yt) = cam.yt.as_ref() {
            s.push_str(&format!("camera{i}_yt = {yt}\n"));
        }
    }
    s
}

/// Escribe la configuración en la carpeta de datos del programa. Si esa carpeta no se puede
/// escribir, usa la carpeta actual.
fn save_panel_config(p: &Panel, cx: &Context<Panel>) -> Result<PathBuf, String> {
    let text = panel_config_text(p, cx);
    let mut candidates = vec![storage::data_dir().join("panel_config.txt")];
    let exe_cfg = storage::exe_dir().join("panel_config.txt");
    if !candidates.contains(&exe_cfg) {
        candidates.push(exe_cfg);
    }
    if let Ok(cwd) = std::env::current_dir() {
        let alt = cwd.join("panel_config.txt");
        if !candidates.contains(&alt) {
            candidates.push(alt);
        }
    }
    let mut last = String::new();
    for path in candidates {
        match std::fs::write(&path, &text) {
            Ok(()) => return Ok(path),
            Err(e) => last = format!("{}: {e}", path.display()),
        }
    }
    Err(last)
}

// ---------- piezas de interfaz ----------

fn card() -> Div {
    div().bg(rgb(CARD)).border_1().border_color(rgb(LINE)).rounded_xl()
}

fn section(title: &str) -> Div {
    div()
        .mt_3()
        .mb_1()
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(MUTED))
        .child(SharedString::from(title.to_string()))
}

fn row() -> Div {
    div().flex().flex_row().items_center().justify_between().py(px(4.))
}

fn toggle(id: &str, on: bool, handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!("tg-{id}")))
        .flex()
        .items_center()
        .w(px(36.))
        .h(px(20.))
        .p(px(2.))
        .rounded_full()
        .bg(if on { rgb(ACCENT) } else { rgb(0xcbd2dd) })
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, handler)
        .child(
            div()
                .size(px(16.))
                .rounded_full()
                .bg(rgb(0xffffff))
                .when(on, |d| d.ml(px(16.))),
        )
}

fn button(id: &str, text: &str, primary: bool, handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    let base = div()
        .id(SharedString::from(format!("btn-{id}")))
        .flex()
        .items_center()
        .justify_center()
        .h(px(30.))
        .px(px(12.))
        .rounded_lg()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, handler);
    if primary {
        base.bg(rgb(ACCENT)).text_color(rgb(0xffffff))
            .child(SharedString::from(text.to_string()))
    } else {
        base.bg(rgb(CARD))
            .border_1()
            .border_color(rgb(LINE))
            .text_color(rgb(INK))
            .child(SharedString::from(text.to_string()))
    }
}

fn button_bad(id: &str, text: &str, handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!("btn-{id}")))
        .flex()
        .items_center()
        .justify_center()
        .h(px(30.))
        .px(px(12.))
        .rounded_lg()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(LINE))
        .text_color(rgb(BAD))
        .on_mouse_down(MouseButton::Left, handler)
        .child(SharedString::from(text.to_string()))
}

fn input_box(entity: Entity<TextInput>) -> Div {
    div()
        .h(px(30.))
        .w_full()
        .px(px(8.))
        .py(px(6.))
        .rounded_lg()
        .border_1()
        .border_color(rgb(LINE))
        .bg(rgb(SOFT))
        .child(entity)
}

fn stat(title: &str, value: String, sub: String) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .flex_1()
        .p(px(12.))
        .rounded_lg()
        .bg(rgb(SOFT))
        .child(
            div()
                .text_size(px(11.))
                .text_color(rgb(MUTED))
                .child(SharedString::from(title.to_string())),
        )
        .child(
            div()
                .text_size(px(19.))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(INK))
                .child(SharedString::from(value)),
        )
        .child(div().text_size(px(10.5)).text_color(rgb(MUTED)).child(SharedString::from(sub)))
}

fn transport_btn(value: u8, label: &'static str, panel: &Panel, cx: &mut Context<Panel>) -> Stateful<Div> {
    let activo = panel.transport == value;
    div()
        .id(SharedString::from(format!("tr-{value}")))
        .flex()
        .items_center()
        .justify_center()
        .h(px(26.))
        .px(px(12.))
        .rounded_md()
        .cursor_pointer()
        .text_size(px(11.))
        .when(activo, |d| d.bg(rgb(ACCENT)).text_color(rgb(0xffffff)))
        .when(!activo, |d| d.bg(rgb(SOFT)).text_color(rgb(INK)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |panel, _: &MouseDownEvent, _w, cx| {
                panel.transport = value;
                panel.dirty = true;
                cx.notify();
            }),
        )
        .child(SharedString::from(label))
}

fn device_btn(value: &'static str, panel: &Panel, cx: &mut Context<Panel>) -> Stateful<Div> {
    let activo = panel.device.eq_ignore_ascii_case(value);
    div()
        .id(SharedString::from(format!("dev-ov-{value}")))
        .flex()
        .items_center()
        .justify_center()
        .h(px(26.))
        .px(px(12.))
        .rounded_md()
        .cursor_pointer()
        .text_size(px(11.))
        .when(activo, |d| d.bg(rgb(ACCENT)).text_color(rgb(0xffffff)))
        .when(!activo, |d| d.bg(rgb(SOFT)).text_color(rgb(INK)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |panel, _: &MouseDownEvent, _w, cx| {
                panel.device = value.to_string();
                panel.dirty = true;
                cx.notify();
            }),
        )
        .child(SharedString::from(value))
}

fn step_btn(id: &str, label: &'static str, delta: i32, f: fn(&mut Panel, i32), cx: &mut Context<Panel>) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!("step-{id}")))
        .flex()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded_md()
        .bg(rgb(SOFT))
        .cursor_pointer()
        .text_size(px(14.))
        .text_color(rgb(INK))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |panel, _: &MouseDownEvent, _w, cx| {
                f(panel, delta);
                panel.dirty = true;
                cx.notify();
            }),
        )
        .child(SharedString::from(label))
}

fn advanced_modal(panel: &Panel, cx: &mut Context<Panel>) -> Div {
    let titulo = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(INK))
                .child("Opciones avanzadas"),
        )
        .child(button("adv-close", "Cerrar", false, cx.listener(
            |panel, _: &MouseDownEvent, _w, cx| {
                panel.show_advanced = false;
                cx.notify();
            },
        )));

    let tracking = row()
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(INK))
                .child("Tracking con IDs persistentes"),
        )
        .child(toggle("adv-track", panel.track, cx.listener(
            |panel, _: &MouseDownEvent, _w, cx| {
                panel.track = !panel.track;
                panel.dirty = true;
                panel.push_config(cx);
                cx.notify();
            },
        )));

    let transport = div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_size(px(12.)).text_color(rgb(INK)).child("Transporte RTSP"))
        .child(
            div()
                .flex()
                .flex_row()
                .gap_2()
                .child(transport_btn(0, "Auto", panel, cx))
                .child(transport_btn(1, "TCP", panel, cx))
                .child(transport_btn(2, "UDP", panel, cx)),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(rgb(MUTED))
                .child("Auto usa TCP, que es más estable. UDP puede servir para cámaras ONVIF."),
        );

    let infer = div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .text_size(px(12.))
                .text_color(rgb(INK))
                .child("Inferir 1 de cada N cuadros")
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .child(SharedString::from(format!("{}", panel.infer_every))),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(step_btn("ie-menos", "−", -1, |p, d| {
                    p.infer_every = (p.infer_every as i32 + d).clamp(1, 30) as u32
                }, cx))
                .child(step_btn("ie-mas", "+", 1, |p, d| {
                    p.infer_every = (p.infer_every as i32 + d).clamp(1, 30) as u32
                }, cx)),
        );

    let lote = div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .text_size(px(12.))
                .text_color(rgb(INK))
                .child("Lote de cuadros (batch_size)")
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .child(SharedString::from(format!("{}", panel.batch))),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(step_btn("ba-menos", "−", -1, |p, d| {
                    p.batch = (p.batch as i32 + d).clamp(1, 8) as u32
                }, cx))
                .child(step_btn("ba-mas", "+", 1, |p, d| {
                    p.batch = (p.batch as i32 + d).clamp(1, 8) as u32
                }, cx)),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(rgb(MUTED))
                .child("Los dos bajan la frecuencia de inferencia y el consumo de CPU."),
        );

    let server = div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            row()
                .child(div().text_size(px(12.)).text_color(rgb(INK)).child("Enviar conteo a un servidor"))
                .child(toggle("adv-server", panel.server_on, cx.listener(
                    |panel, _: &MouseDownEvent, _w, cx| {
                        panel.server_on = !panel.server_on;
                        panel.push_config(cx);
                        cx.notify();
                    },
                ))),
        )
        .child(input_box(panel.server_url.clone()))
        .child(input_box(panel.server_key.clone()))
        .child(
            div()
                .text_size(px(10.5))
                .text_color(rgb(MUTED))
                .child("Poné la dirección del dashboard terminada en /api/events. Manda eventos por micro-lote y una vista previa de 2 min a pedido. Acepta http y https."),
        );

    let restream = div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            row()
                .child(div().text_size(px(12.)).text_color(rgb(INK)).child("Reenvío web sin recodificar"))
                .child(toggle("adv-restream", panel.restream_on, cx.listener(
                    |panel, _: &MouseDownEvent, _w, cx| {
                        panel.restream_on = !panel.restream_on;
                        cx.notify();
                    },
                ))),
        )
        .child(input_box(panel.restream_url.clone()))
        .child(
            div()
                .text_size(px(10.5))
                .text_color(rgb(MUTED))
                .child("ffmpeg -c copy a un destino RTSP/HLS: casi no usa CPU. Para la web conviene el sub-stream de la cámara."),
        );

    let ov_hint = if panel.available_devices.is_empty() {
        "Si el equipo tiene GPU/NPU Intel y sus drivers, descargá carga del CPU.".to_string()
    } else {
        format!("Detectados en este equipo: {}", panel.available_devices.join(", "))
    };
    let ov_device = div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_size(px(12.)).text_color(rgb(INK)).child("Dispositivo OpenVINO"))
        .child(
            div()
                .flex()
                .flex_row()
                .gap_2()
                .child(device_btn("CPU", panel, cx))
                .child(device_btn("GPU", panel, cx))
                .child(device_btn("NPU", panel, cx))
                .child(device_btn("AUTO", panel, cx)),
        )
        .child(div().text_size(px(10.5)).text_color(rgb(MUTED)).child(ov_hint));

    let custom_model = div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_size(px(12.)).text_color(rgb(INK)).child("Modelo YOLO propio (opcional)"))
        .child(input_box(panel.custom_model_input.clone()))
        .child(
            div()
                .text_size(px(10.5))
                .text_color(rgb(MUTED))
                .child("Ruta al .xml o carpeta OpenVINO. Vacío usa YOLO26n automático."),
        );

    let ret_days_txt = if panel.retention_days == 0 {
        "sin límite".to_string()
    } else {
        format!("{} días", panel.retention_days)
    };
    let ret_mb_txt = if panel.max_storage_mb == 0 {
        "sin tope".to_string()
    } else {
        format!("{} MB", panel.max_storage_mb)
    };
    let limpieza = div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_size(px(12.)).text_color(rgb(INK)).child("Limpieza automática de capturas"))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(SharedString::from(format!("Antigüedad: {ret_days_txt}"))))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(step_btn("ret-d-menos", "−", -1, |p, d| {
                            p.retention_days = (p.retention_days as i32 + d).clamp(0, 365) as u32
                        }, cx))
                        .child(step_btn("ret-d-mas", "+", 1, |p, d| {
                            p.retention_days = (p.retention_days as i32 + d).clamp(0, 365) as u32
                        }, cx)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(SharedString::from(format!("Tope disco: {ret_mb_txt}"))))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(step_btn("ret-m-menos", "−", -100, |p, d| {
                            p.max_storage_mb = (p.max_storage_mb as i64 + d as i64).clamp(0, 50_000) as u64
                        }, cx))
                        .child(step_btn("ret-m-mas", "+", 100, |p, d| {
                            p.max_storage_mb = (p.max_storage_mb as i64 + d as i64).clamp(0, 50_000) as u64
                        }, cx)),
                ),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(rgb(MUTED))
                .child("Los temporales de ffmpeg y yt-dlp van a la carpeta propia de la app y se limpian solos."),
        );

    let footer = div()
        .flex()
        .flex_row()
        .gap_2()
        .child(
            div()
                .flex_1()
                .child(button("adv-apply", "Aplicar y reconectar", true, cx.listener(
                    |panel, _: &MouseDownEvent, _w, cx| panel.apply(cx),
                ))),
        );

    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::rgba(0x0c0e1299))
        .child(
            div()
                .id("adv-modal")
                .w(px(520.))
                .max_h(px(680.))
                .overflow_y_scroll()
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(LINE))
                .rounded_xl()
                .p(px(18.))
                .flex()
                .flex_col()
                .gap_3()
                .child(titulo)
                .child(tracking)
                .child(transport)
                .child(infer)
                .child(lote)
                .child(server)
                .child(restream)
                .child(ov_device)
                .child(custom_model)
                .child(limpieza)
                .child(footer),
        )
}

/// Ventana para elegir qué clases de objeto se dibujan y se cuentan.
fn classes_modal(panel: &Panel, cx: &mut Context<Panel>) -> Div {
    let titulo = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(INK))
                .child("Objetos a detectar"),
        )
        .child(button("cls-close", "Cerrar", false, cx.listener(
            |panel, _: &MouseDownEvent, _w, cx| {
                panel.show_classes = false;
                cx.notify();
            },
        )));

    let mut chips = div().flex().flex_row().flex_wrap().gap_2();
    for (i, nombre) in panel.model_names.iter().enumerate() {
        let activo = panel.classes.get(i).copied().unwrap_or(true);
        chips = chips.child(
            div()
                .id(SharedString::from(format!("cls-{i}")))
                .px(px(10.))
                .h(px(26.))
                .flex()
                .items_center()
                .rounded_full()
                .cursor_pointer()
                .text_size(px(11.))
                .when(activo, |d| d.bg(rgb(ACCENT)).text_color(rgb(0xffffff)))
                .when(!activo, |d| d.bg(rgb(SOFT)).text_color(rgb(MUTED)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |panel, _: &MouseDownEvent, _w, cx| {
                        if let Some(v) = panel.classes.get_mut(i) {
                            *v = !*v;
                        }
                        panel.classes_raw.clear();
                        panel.dirty = true;
                        panel.send_line(Cmd::Classes(panel.classes.clone()));
                        cx.notify();
                    }),
                )
                .child(SharedString::from(nombre.clone())),
        );
    }

    let footer = div()
        .flex()
        .flex_row()
        .gap_2()
        .child(div().flex_1().child(button("cls-all", "Todos", false, cx.listener(
            |panel, _: &MouseDownEvent, _w, cx| {
                panel.classes = vec![true; panel.model_names.len()];
                panel.classes_raw.clear();
                panel.dirty = true;
                panel.send_line(Cmd::Classes(panel.classes.clone()));
                cx.notify();
            },
        ))))
        .child(div().flex_1().child(button("cls-none", "Ninguno", false, cx.listener(
            |panel, _: &MouseDownEvent, _w, cx| {
                panel.classes = vec![false; panel.model_names.len()];
                panel.classes_raw.clear();
                panel.dirty = true;
                panel.send_line(Cmd::Classes(panel.classes.clone()));
                cx.notify();
            },
        ))));

    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::rgba(0x0c0e1299))
        .child(
            div()
                .id("cls-modal")
                .w(px(520.))
                .max_h(px(620.))
                .overflow_y_scroll()
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(LINE))
                .rounded_xl()
                .p(px(18.))
                .flex()
                .flex_col()
                .gap_3()
                .child(titulo)
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(MUTED))
                        .child("Tocá un objeto para prenderlo o apagarlo. Se aplica al instante."),
                )
                .child(chips)
                .child(footer),
        )
}

fn inputs_modal(panel: &Panel, cx: &mut Context<Panel>) -> Div {
    let tipos: [(u8, &str); 4] = [(0, "Cámara IP"), (1, "Webcam"), (2, "HDMI / USB"), (3, "YouTube")];
    let mut chips = div().flex().flex_row().gap_2();
    for (v, t) in tipos {
        let activo = panel.source_kind == v;
        chips = chips.child(
            div()
                .id(SharedString::from(format!("src-{v}")))
                .px(px(12.))
                .h(px(28.))
                .flex()
                .items_center()
                .rounded_full()
                .cursor_pointer()
                .text_size(px(11.5))
                .when(activo, |d| d.bg(rgb(ACCENT)).text_color(rgb(0xffffff)))
                .when(!activo, |d| d.bg(rgb(SOFT)).text_color(rgb(INK)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |panel, _: &MouseDownEvent, _w, cx| {
                        panel.source_kind = v;
                        cx.notify();
                    }),
                )
                .child(SharedString::from(t)),
        );
    }

    let ayuda = match panel.source_kind {
        1 | 2 => "Escribí o elegí el nombre del dispositivo (ej. Integrated Camera).",
        3 => "Pegá el link de YouTube. Necesita yt-dlp instalado.",
        _ => "Pegá la dirección RTSP o HTTP de la cámara.",
    };

    let mut lista = div().flex().flex_col().gap_1();
    for (i, d) in panel.dshow_devices.iter().take(6).enumerate() {
        let name = d.clone();
        lista = lista.child(
            div()
                .id(SharedString::from(format!("ds-{i}")))
                .h(px(24.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded_md()
                .bg(rgb(SOFT))
                .cursor_pointer()
                .text_size(px(11.))
                .text_color(rgb(INK))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |panel, _: &MouseDownEvent, _w, cx| {
                        panel.show_inputs = false;
                        panel.open_source(format!("dshow:{name}"), cx);
                    }),
                )
                .child(SharedString::from(d.clone())),
        );
    }

    let buscar_dev = if panel.source_kind == 1 || panel.source_kind == 2 {
        Some(div().child(button("src-scan", "Buscar dispositivos", false, cx.listener(
            |panel, _: &MouseDownEvent, _w, cx| panel.list_dshow(cx),
        ))))
    } else {
        None
    };

    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::rgba(0x0c0e1299))
        .child(
            div()
                .id("src-modal")
                .w(px(460.))
                .max_h(px(560.))
                .overflow_y_scroll()
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(LINE))
                .rounded_xl()
                .p(px(18.))
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(15.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(INK))
                                .child("Agregar entrada"),
                        )
                        .child(button("src-close", "Cerrar", false, cx.listener(
                            |panel, _: &MouseDownEvent, _w, cx| {
                                panel.show_inputs = false;
                                cx.notify();
                            },
                        ))),
                )
                .child(chips)
                .child(input_box(panel.source_input.clone()))
                .child(div().text_size(px(10.5)).text_color(rgb(MUTED)).child(ayuda))
                .when_some(buscar_dev, |d, b| d.child(b))
                .child(lista)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(button("src-add", "Agregar y abrir", true, cx.listener(
                                    |panel, _: &MouseDownEvent, _w, cx| panel.add_from_input(cx),
                                ))),
                        ),
                ),
        )
}

fn silent(c: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = c;
    storage::child_env(c);
}

fn json_escape(s: &str) -> String {
    report::json_escape(s)
}

enum Job {
    Packet { url: String, body: String, events: Vec<String> },
    Preview { url: String, body: Vec<u8>, camera: String },
}

/// Un hilo manda los paquetes y otro manda las imágenes. El de imágenes tiene
/// lugar para una sola: si está ocupado, el cuadro viejo se descarta.
/// Si falla un paquete, sus eventos vuelven al worker para reencolarlos.
fn start_reporters(state: Arc<SyncState>) -> (SyncSender<Job>, SyncSender<Job>, Receiver<Vec<String>>) {
    let (pkt_tx, pkt_rx) = mpsc::sync_channel::<Job>(8);
    let (img_tx, img_rx) = mpsc::sync_channel::<Job>(1);
    let (retry_tx, retry_rx) = mpsc::channel::<Vec<String>>();
    let st_pkt = state.clone();
    std::thread::spawn(move || {
        while let Ok(Job::Packet { url, body, events }) = pkt_rx.recv() {
            let key = st_pkt.api_key.lock().map(|s| s.clone()).unwrap_or_default();
            let key_opt = if key.trim().is_empty() { None } else { Some(key.as_str()) };
            match net::post_with_key(&url, "application/json", body.as_bytes(), key_opt) {
                Ok(code) if (200..300).contains(&code) => {}
                Ok(code) => {
                    log_step(&format!("panel: el dashboard respondió {code}"));
                    let _ = retry_tx.send(events);
                }
                Err(e) => {
                    log_step(&format!("panel: no pude enviar el conteo: {e}"));
                    let _ = retry_tx.send(events);
                }
            }
        }
    });
    std::thread::spawn(move || {
        while let Ok(Job::Preview { url, body, camera }) = img_rx.recv() {
            let full = format!("{url}?camera={}", net::url_encode(&camera));
            let key = state.api_key.lock().map(|s| s.clone()).unwrap_or_default();
            let key_opt = if key.trim().is_empty() { None } else { Some(key.as_str()) };
            match net::post_with_key(&full, "image/jpeg", &body, key_opt) {
                Ok(code) if (200..300).contains(&code) => {}
                Ok(code) => log_step(&format!("panel: la vista previa respondió {code}")),
                Err(e) => log_step(&format!("panel: no pude enviar la vista previa: {e}")),
            }
        }
    });
    (pkt_tx, img_tx, retry_rx)
}

fn iso_local() -> String {
    let t = local_now();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    )
}

/// Vista previa liviana: hasta 640 píxeles de ancho, JPEG de calidad 60.
fn jpeg_preview(rgba: &[u8], w: usize, h: usize, max_w: u32, quality: u8) -> Option<Vec<u8>> {
    use image::ImageEncoder;
    let img = image::RgbaImage::from_raw(w as u32, h as u32, rgba.to_vec())?;
    let nw = max_w.min(w as u32).max(1);
    let nh = ((h as u32 * nw) / (w as u32).max(1)).max(1);
    let small = if (nw, nh) == (w as u32, h as u32) {
        img
    } else {
        image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
    };
    let mut buf = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
    enc.encode_image(&small).ok()?;
    Some(buf)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WinTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    ms: u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(t: *mut WinTime);
    /// Evita el cartel de Windows cuando a un programa auxiliar le falta una DLL.
    fn SetErrorMode(mode: u32) -> u32;
}

fn local_now() -> WinTime {
    let mut t = WinTime::default();
    unsafe { GetLocalTime(&mut t) };
    t
}

fn month_name(m: u16) -> &'static str {
    const N: [&str; 12] = ["ENE", "FEB", "MAR", "ABR", "MAY", "JUN", "JUL", "AGO", "SET", "OCT", "NOV", "DIC"];
    N.get((m as usize).saturating_sub(1)).copied().unwrap_or("")
}

// ---------- ventana ----------

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(url) = self.pending_url.take() {
            self.url_input.update(cx, |input, cx| input.set_text(&url, window, cx));
        }
        let now = local_now();
        let clock = format!("{:02}:{:02}:{:02}", now.hour, now.minute, now.second);
        let date = format!("{} {} {}", now.day, month_name(now.month), now.year);
        let quality_label = if self.quality == 1 { "Alta 480 píxeles" } else { "Ligera 320 píxeles" };
        let cam_name = self
            .cameras
            .get(self.selected)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Sin fuente".into());
        let source = self.cameras.get(self.selected).map(|c| c.url.clone()).unwrap_or_default();

        // Encabezado con las pestañas de cámaras.
        let mut tabs = div().flex().flex_row().items_center().gap_2();
        for (i, cam) in self.cameras.iter().enumerate() {
            let active = i == self.selected;
            tabs = tabs.child(
                div()
                    .id(SharedString::from(format!("tab-{i}")))
                    .flex()
                    .items_center()
                    .h(px(28.))
                    .px(px(12.))
                    .rounded_lg()
                    .text_size(px(12.))
                    .max_w(px(150.))
                    .overflow_hidden()
                    .cursor_pointer()
                    .when(active, |d| d.bg(rgb(ACCENT)).text_color(rgb(0xffffff)))
                    .when(!active, |d| {
                        d.border_1().border_color(rgb(LINE)).text_color(rgb(INK))
                    })
                    .when(!active, |d| d.bg(rgb(CARD)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |panel, _: &MouseDownEvent, _w, cx| {
                            panel.selected = i;
                            panel.privacy = false;
                            panel.start(cx);
                        }),
                    )
                    .child(SharedString::from(cam.name.clone())),
            );
        }

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(56.))
            .px(px(18.))
            .bg(rgb(CARD))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(28.))
                            .rounded_lg()
                            .bg(rgb(ACCENT))
                            .text_color(rgb(0xffffff))
                            .text_size(px(14.))
                            .child("◉"),
                    )
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(INK))
                            .child("Vigía CCTV"),
                    )
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child("Panel de monitoreo")),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(tabs)
                    .child(button("add-src", "Agregar entrada", false, cx.listener(
                        |panel, _: &MouseDownEvent, _w, cx| {
                            panel.show_inputs = true;
                            panel.show_advanced = false;
                            cx.notify();
                        },
                    )))
                    .child(button("advanced", "Opciones avanzadas", false, cx.listener(
                        |panel, _: &MouseDownEvent, _w, cx| {
                            panel.show_advanced = true;
                            panel.show_inputs = false;
                            cx.notify();
                        },
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .px(px(10.))
                            .h(px(24.))
                            .rounded_full()
                            .bg(rgb(SOFT))
                            .child(
                                div()
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(if self.connected { rgb(OK) } else { rgb(0xaab2bf) }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(MUTED))
                                    .child(SharedString::from(format!(
                                        "{} en línea",
                                        self.cameras.len()
                                    ))),
                            ),
                    ),
            );

        // Columna izquierda: ajustes y fuente.
        let mut bar = div().flex().flex_row().items_center().gap_0().h(px(6.)).rounded_full().bg(rgb(0xe8ebf0));
        for i in 0..10u32 {
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("bar-{i}")))
                    .h(px(6.))
                    .flex_1()
                    .cursor_pointer()
                    .when(i < self.sens / 10, |d| d.bg(rgb(ACCENT)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |panel, _: &MouseDownEvent, _w, cx| {
                            panel.sens = (i + 1) * 10;
                            panel.dirty = true;
                            panel.push_config(cx);
                            cx.notify();
                        }),
                    ),
            );
        }

        let mut devices = div().flex().flex_col().gap_1();
        if self.busy_onvif {
            devices = devices.child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child("Buscando en la red..."),
            );
        }
        for (i, dev) in self.devices.iter().take(3).enumerate() {
            devices = devices.child(
                div()
                    .id(SharedString::from(format!("dev-{i}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(24.))
                    .px(px(8.))
                    .rounded_md()
                    .bg(rgb(SOFT))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |panel, _: &MouseDownEvent, _w, cx| panel.resolve(i, cx)),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(INK))
                            .child(SharedString::from(dev.name.clone())),
                    )
                    .child(div().text_size(px(11.)).text_color(rgb(ACCENT)).child("Usar")),
            );
        }

        let left = div()
            .id("columna-izquierda")
            .flex()
            .flex_col()
            .gap_3()
            .min_h(px(0.))
            .overflow_y_scroll()
            .w(px(300.))
            .child(
                card()
                    .p(px(14.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(INK))
                                    .child("Configuración"),
                            )
                            .child(
                                div()
                                    .px(px(8.))
                                    .h(px(20.))
                                    .flex()
                                    .items_center()
                                    .rounded_full()
                                    .text_size(px(10.))
                                    .text_color(rgb(ACCENT))
                                    .bg(rgb(0xe7eefb))
                                    .child(if self.dirty { "Sin guardar" } else { "Al día" }),
                            ),
                    )
                    .child(section("VIDEO Y DETECCIÓN"))
                    .child(
                        div().flex().flex_col().gap_1().child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(INK))
                                .child("Calidad de transmisión"),
                        )
                        .child(
                            div()
                                .id("quality")
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .h(px(30.))
                                .px(px(8.))
                                .rounded_lg()
                                .border_1()
                                .border_color(rgb(LINE))
                                .bg(rgb(SOFT))
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|panel, _: &MouseDownEvent, _w, cx| {
                                        panel.quality = 1 - panel.quality;
                                        panel.remote_quality = local_quality_str(panel.quality).to_string();
                                        let (pw, pq) = preview_profile(&panel.remote_quality);
                                        panel.sync.preview_w.store(pw, Ordering::Relaxed);
                                        panel.sync.preview_q.store(pq, Ordering::Relaxed);
                                        panel.dirty = true;
                                        panel.push_config(cx);
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(rgb(INK))
                                        .child(SharedString::from(if self.quality == 1 {
                                            "Alta 480 (más carga)"
                                        } else {
                                            "Ligera 320 (recomendado)"
                                        })),
                                )
                                .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child("▾")),
                        ),
                    )
                    .child(
                        row().child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(INK))
                                .child("Detección de objetos"),
                        )
                        .child(toggle("detect", self.detect, cx.listener(|panel, _: &MouseDownEvent, _w, cx| {
                            panel.detect = !panel.detect;
                            panel.dirty = true;
                            panel.push_config(cx);
                            cx.notify();
                        }))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(button("classes", "Objetos a detectar...", false, cx.listener(
                                |panel, _: &MouseDownEvent, _w, cx| {
                                    panel.show_classes = true;
                                    cx.notify();
                                },
                            )))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(MUTED))
                                    .child(SharedString::from(resumen_clases(&self.classes, &self.model_names))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .text_size(px(12.))
                                    .text_color(rgb(INK))
                                    .child("Sensibilidad")
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(rgb(MUTED))
                                            .child(SharedString::from(format!("{} %", self.sens))),
                                    ),
                            )
                            .child(bar),
                    )
                    .child(
                        row().child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(INK))
                                .child("Visión nocturna automática"),
                        )
                        .child(toggle("night", self.night, cx.listener(|panel, _: &MouseDownEvent, _w, cx| {
                            panel.night = !panel.night;
                            panel.dirty = true;
                            panel.push_config(cx);
                            cx.notify();
                        }))),
                    )
                    .child(div().h(px(1.)).bg(rgb(LINE)).my(px(8.)))
                    .child(section("FUENTE"))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(input_box(self.url_input.clone()))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(
                                        div().flex_1().child(button("open", "Iniciar", true, cx.listener(
                                            |panel, _: &MouseDownEvent, _w, cx| panel.open_url(cx),
                                        ))),
                                    )
                                    .child(
                                        div().flex_1().child(button("file", "Archivo...", false, cx.listener(
                                            |panel, _: &MouseDownEvent, _w, cx| panel.pick_file(cx),
                                        ))),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(div().flex_1().child(button_bad(
                                        "disconnect",
                                        "Desconectar",
                                        cx.listener(|panel, _: &MouseDownEvent, _w, cx| panel.disconnect(cx)),
                                    )))
                                    .child(div().flex_1().child(button_bad(
                                        "stop",
                                        "Detener",
                                        cx.listener(|panel, _: &MouseDownEvent, _w, cx| panel.stop_background(cx)),
                                    ))),
                            )
                            .child(
                                row().child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(rgb(MUTED))
                                        .child("Usuario y clave"),
                                )
                                .child(toggle("creds", self.show_credentials, cx.listener(
                                    |panel, _: &MouseDownEvent, _w, cx| {
                                        panel.show_credentials = !panel.show_credentials;
                                        cx.notify();
                                    },
                                ))),
                            )
                            .when(self.show_credentials, |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .child(div().flex_1().child(input_box(self.user_input.clone())))
                                        .child(div().flex_1().child(input_box(self.pass_input.clone()))),
                                )
                            })
                            .child(button("onvif", "Buscar cámaras ONVIF", false, cx.listener(
                                |panel, _: &MouseDownEvent, _w, cx| panel.discover(cx),
                            )))
                            .child(devices),
                    )
                    .child(div().h(px(1.)).bg(rgb(LINE)).my(px(8.)))
                    .child(
                        row().child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(INK))
                                .child("Modo privacidad"),
                        )
                        .child(toggle("privacy", self.privacy, cx.listener(|panel, _: &MouseDownEvent, _w, cx| {
                            panel.toggle_privacy(cx)
                        }))),
                    )
                    .when(self.server_on, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(rgb(MUTED))
                                        .child("Vista previa remota (2 min)"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .child(div().flex_1().child(button(
                                            "preview-on",
                                            "Activar cámara 2 min",
                                            false,
                                            cx.listener(|panel, _: &MouseDownEvent, _w, cx| {
                                                panel.set_preview(true, cx)
                                            }),
                                        )))
                                        .child(div().flex_1().child(button(
                                            "preview-off",
                                            "Detener",
                                            false,
                                            cx.listener(|panel, _: &MouseDownEvent, _w, cx| {
                                                panel.set_preview(false, cx)
                                            }),
                                        ))),
                                ),
                        )
                    })
                    .child(
                        div().mt_3().child(button("save", "Guardar cambios", true, cx.listener(
                            |panel, _: &MouseDownEvent, _w, cx| {
                                panel.privacy = false;
                                panel.start(cx);
                                panel.save_settings(cx);
                            },
                        ))),
                    ),
            );

        // Columna derecha: video, datos y gráfico.
        let ratio = if self.fh > 0 { self.fw as f32 / self.fh as f32 } else { 16.0 / 9.0 };
        let video_rect = self.video_rect.clone();
        // La línea también se dibuja encima del video desde la ventana:
        // así se ve al instante, sin esperar al cuadro siguiente.
        let overlay_line = self.line;
        let overlay_a = self
            .temp_a
            .or_else(|| overlay_line.map(|(ax, ay, _, _)| (ax, ay)));
        let overlay_b = overlay_line.map(|(_, _, bx, by)| (bx, by));
        let video = div()
            .id("columna-derecha")
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.))
            .gap_3()
            .overflow_y_scroll()
            .child(
                card()
                    .p(px(10.))
                    .child(
                        div()
                            .relative()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w_full()
                            .h(px(330.))
                            .rounded_lg()
                            .overflow_hidden()
                            .bg(rgb(0x0c0e12))
                            .child(
                                div()
                                    .relative()
                                    .h_full()
                                    .aspect_ratio(ratio)
                                    .overflow_hidden()
                                    .rounded_lg()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |panel, ev: &MouseDownEvent, _w, cx| {
                                            // El evento viene en coordenadas de la ventana:
                                            // se le resta el origen real del video.
                                            let (ox, oy, vw, vh) = panel.video_rect.get();
                                            panel.on_video_click(
                                                f32::from(ev.position.x) - ox,
                                                f32::from(ev.position.y) - oy,
                                                vw,
                                                vh,
                                                cx,
                                            )
                                        }),
                                    )
                                    .when_some(self.frame.clone(), |d, frame| {
                                        d.child(img(frame).size_full().object_fit(ObjectFit::Contain))
                                    })
                                    .child(
                                        // Guarda el rectángulo real del video para ubicar A y B.
                                        canvas(
                                            move |bounds: Bounds<gpui::Pixels>, _window, _cx| {
                                                video_rect.set((
                                                    f32::from(bounds.origin.x),
                                                    f32::from(bounds.origin.y),
                                                    f32::from(bounds.size.width),
                                                    f32::from(bounds.size.height),
                                                ));
                                            },
                                            move |bounds: Bounds<gpui::Pixels>,
                                                  _state,
                                                  window,
                                                  _cx| {
                                                let color = rgb(0xffd400);
                                                let at = |p: (f32, f32)| {
                                                    point(
                                                        bounds.origin.x
                                                            + px(f32::from(bounds.size.width) * p.0),
                                                        bounds.origin.y
                                                            + px(f32::from(bounds.size.height) * p.1),
                                                    )
                                                };
                                                if let Some((ax, ay, bx, by)) = overlay_line {
                                                    let mut path = PathBuilder::stroke(px(2.));
                                                    path.move_to(at((ax, ay)));
                                                    path.line_to(at((bx, by)));
                                                    if let Ok(path) = path.build() {
                                                        window.paint_path(path, color);
                                                    }
                                                }
                                                let dots = match (overlay_a, overlay_b) {
                                                    (Some(a), Some(b)) => vec![a, b],
                                                    (Some(a), None) => vec![a],
                                                    (None, Some(b)) => vec![b],
                                                    (None, None) => Vec::new(),
                                                };
                                                for (dx, dy) in dots {
                                                    let center = at((dx, dy));
                                                    let origin = point(
                                                        center.x - px(4.),
                                                        center.y - px(4.),
                                                    );
                                                    window.paint_quad(fill(
                                                        Bounds {
                                                            origin,
                                                            size: size(px(8.), px(8.)),
                                                        },
                                                        color,
                                                    ));
                                                }
                                            },
                                        )
                                        // Sin top/left la capa se ubica después del video
                                        // y quedaba corrida un alto entero hacia abajo.
                                        .absolute()
                                        .top(px(0.))
                                        .left(px(0.))
                                        .size_full(),
                                    )
                                    .when(self.frame.is_none(), |d| {
                                        d.flex().items_center().justify_center().px(px(16.)).child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(rgb(0x9aa3af))
                                                .child(SharedString::from(if self.privacy {
                                                    "Modo privacidad activo".to_string()
                                                } else {
                                                    "Sin video. Elegí una fuente y tocá Iniciar.".to_string()
                                                })),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .bottom(px(10.))
                                    .left(px(10.))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .px(px(6.))
                                            .h(px(18.))
                                            .flex()
                                            .items_center()
                                            .rounded_sm()
                                            .bg(if self.connected { rgb(BAD) } else { rgb(0x3a4150) })
                                            .text_size(px(9.5))
                                            .text_color(rgb(0xffffff))
                                            .child(if self.connected { "● EN VIVO" } else { "● SIN SEÑAL" }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(rgb(0xffffff))
                                            .child(SharedString::from(format!("{date} · {cam_name}"))),
                                    ),
                            )
                            .when(self.draw_mode > 0, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .top(px(10.))
                                        .left(px(10.))
                                        .px(px(8.))
                                        .h(px(22.))
                                        .flex()
                                        .items_center()
                                        .rounded_full()
                                        .bg(gpui::rgba(0xd6a400ee))
                                        .text_size(px(10.5))
                                        .text_color(rgb(0x101010))
                                        .child(if self.draw_mode == 1 {
                                            "Tocá el punto A"
                                        } else {
                                            "Tocá el punto B"
                                        }),
                                )
                            })
                            .child(
                                div()
                                    .absolute()
                                    .top(px(10.))
                                    .right(px(10.))
                                    .px(px(8.))
                                    .h(px(20.))
                                    .flex()
                                    .items_center()
                                    .rounded_full()
                                    .bg(gpui::rgba(0x1b1f27cc))
                                    .text_size(px(10.))
                                    .text_color(rgb(0xffffff))
                                    .child(SharedString::from(format!(
                                        "{clock} · {}",
                                        if self.fh > 0 { format!("{}p", self.fh) } else { "—".into() }
                                    ))),
                            )
                            .when(self.frame.is_some(), |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .bottom(px(10.))
                                        .right(px(10.))
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .child(
                                            div()
                                                .id("capture")
                                                .px(px(10.))
                                                .h(px(24.))
                                                .flex()
                                                .items_center()
                                                .rounded_md()
                                                .bg(gpui::rgba(0x1b1f27cc))
                                                .cursor_pointer()
                                                .text_size(px(11.))
                                                .text_color(rgb(0xffffff))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|panel, _: &MouseDownEvent, _w, cx| panel.capture(cx)),
                                                )
                                                .child("Capturar"),
                                        ),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px(px(4.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(INK))
                                    .child(SharedString::from(format!("{cam_name} — cámara principal"))),
                            )
                            .child(
                                div()
                                    .px(px(8.))
                                    .h(px(20.))
                                    .flex()
                                    .items_center()
                                    .rounded_full()
                                    .bg(if self.connected { rgb(0xe7f7ee) } else { rgb(SOFT) })
                                    .text_size(px(10.))
                                    .text_color(if self.connected { rgb(OK) } else { rgb(MUTED) })
                                    .child(if self.connected { "En vivo" } else { "Detenido" }),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(px(11.))
                            .text_color(if self.error.is_some() { rgb(BAD) } else { rgb(MUTED) })
                            .child(SharedString::from(match &self.error {
                                Some(e) => e.clone(),
                                None => self.status.clone(),
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(SharedString::from(if source.is_empty() {
                                "Sin fuente conectada".to_string()
                            } else if self.model_label.is_empty() {
                                format!(
                                    "{} · {}x{} · {:.1} FPS · inferencia {:.1} ms · {} objetos",
                                    quality_label, self.fw, self.fh, self.fps, self.infer_ms, self.objs
                                )
                            } else {
                                format!(
                                    "{} ({}) · {}x{} · {:.1} FPS · inferencia {:.1} ms · {} objetos",
                                    self.model_label,
                                    self.active_device,
                                    self.fw,
                                    self.fh,
                                    self.fps,
                                    self.infer_ms,
                                    self.objs
                                )
                            })),
                    ),
            )
            .child(
                card().p(px(14.)).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(INK))
                                        .child("Afluencia por línea A→B"),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgb(MUTED))
                                        .child(if self.line.is_some() { "línea activa" } else { "sin línea" }),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_2()
                                .child(stat(
                                    "Entradas",
                                    self.in_count.to_string(),
                                    if self.line_flip { "cruzaron hacia A" } else { "cruzaron hacia B" }.into(),
                                ))
                                .child(stat(
                                    "Salidas",
                                    self.out_count.to_string(),
                                    if self.line_flip { "cruzaron hacia B" } else { "cruzaron hacia A" }.into(),
                                ))
                                .child(stat("Ahora", self.tracks_now.to_string(), "objetos con ID".into())),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_2()
                                .child(button(
                                    "draw",
                                    if self.draw_mode > 0 { "Marcá A y B en el video" } else { "Dibujar línea A→B" },
                                    false,
                                    cx.listener(|panel, _: &MouseDownEvent, _w, cx| {
                                        panel.draw_mode = 1;
                                        panel.temp_a = None;
                                        panel.status = "Tocá el punto A sobre el video.".into();
                                        panel.show_advanced = false;
                                        cx.notify();
                                    }),
                                ))
                                .child(button_bad(
                                    "flip",
                                    "Invertir entrada/salida",
                                    cx.listener(|panel, _: &MouseDownEvent, _w, cx| {
                                        if panel.line.is_some() {
                                            panel.line_flip = !panel.line_flip;
                                            panel.in_count = 0;
                                            panel.out_count = 0;
                                            panel.dirty = true;
                                            panel.send_line(Cmd::Flip(panel.line_flip));
                                            panel.push_config(cx);
                                            panel.status = if panel.line_flip {
                                                "Ahora cruzar hacia B cuenta como salida. Guardá si querés conservarlo."
                                                    .into()
                                            } else {
                                                "Ahora cruzar hacia B cuenta como entrada. Guardá si querés conservarlo."
                                                    .into()
                                            };
                                        } else {
                                            panel.status = "Primero dibujá la línea A→B.".into();
                                        }
                                        cx.notify();
                                    }),
                                ))
                                .child(button_bad(
                                    "clearline",
                                    "Borrar línea",
                                    cx.listener(|panel, _: &MouseDownEvent, _w, cx| {
                                        panel.line = None;
                                        panel.draw_mode = 0;
                                        panel.temp_a = None;
                                        panel.dirty = true;
                                        panel.send_line(Cmd::Line(None));
                                        panel.status = "Línea borrada. Guardá para conservarla.".into();
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(MUTED))
                                .child(if self.track {
                                    "IDs persistentes activos"
                                } else {
                                    "Activá el tracking en Opciones avanzadas para contar"
                                }),
                        ),
                ),
            )
            .child({
                let secs = self.stream_start.elapsed().as_secs_f32().max(1.0);
                let mb = self.bytes_total as f64 / 1_000_000.0;
                let mbs = mb / secs as f64;
                let estado = if self.privacy {
                    "En pausa"
                } else if self.connected {
                    "En vivo"
                } else if self.error.is_some() {
                    "Sin señal"
                } else {
                    "Esperando"
                };
                let codec = if self.codec.is_empty() {
                    "—".to_string()
                } else {
                    self.codec.clone()
                };
                card().p(px(14.)).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(INK))
                                        .child("Rendimiento de la cámara"),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgb(MUTED))
                                        .child("en tiempo real"),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .child(stat(
                                            "Conexión",
                                            estado.to_string(),
                                            format!("{} reconexiones", self.reconexiones),
                                        ))
                                        .child(stat(
                                            "Velocidad",
                                            format!("{:.1} FPS", self.fps),
                                            format!("{:.1} ms por cuadro", self.infer_ms),
                                        ))
                                        .child(stat(
                                            "Entrada",
                                            format!("{}x{}", self.fw, self.fh),
                                            format!("{codec} · {:.1} FPS de cámara", self.src_fps),
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .child(stat(
                                            "Cuadros",
                                            self.leidos.to_string(),
                                            format!("{} descartados", self.drops),
                                        ))
                                        .child(stat(
                                            "Decodificado",
                                            format!("{mbs:.1} MB/s"),
                                            format!("{mb:.0} MB sin comprimir"),
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .justify_between()
                                        .text_size(px(11.5))
                                        .text_color(rgb(INK))
                                        .child("Velocidad en los últimos segundos")
                                        .child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(rgb(MUTED))
                                                .child(SharedString::from(format!(
                                                    "{} objetos ahora · {} en total",
                                                    self.objs, self.det_total
                                                ))),
                                        ),
                                )
                                .child(sparkline(&self.fps_hist)),
                        ),
                )
            })
            .child(
                card().p(px(14.)).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(INK))
                                        .child("Estadísticas de hoy"),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgb(MUTED))
                                        .child("Resumen de la sesión"),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .child(stat(
                                            "Detecciones",
                                            self.det_total.to_string(),
                                            "objetos marcados".into(),
                                        ))
                                        .child(stat(
                                            "Tiempo activo",
                                            format!("{}m", self.started.elapsed().as_secs() / 60),
                                            format!(
                                                "último cuadro hace {:.0}s",
                                                self.last_frame.elapsed().as_secs_f32()
                                            ),
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .child(stat(
                                            "Capturas",
                                            self.captures.to_string(),
                                            "guardadas en disco".into(),
                                        ))
                                        .child(stat(
                                            "Reconexiones",
                                            self.reconexiones.to_string(),
                                            "cortes de la señal".into(),
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .justify_between()
                                        .text_size(px(12.))
                                        .text_color(rgb(INK))
                                        .child("Actividad por hora (hoy)")
                                        .child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(rgb(MUTED))
                                                .child("detecciones en cada franja de 2 horas"),
                                        ),
                                )
                                .child(chart(&self.hours)),
                        ),
                ),
            );

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(BG))
            .text_color(rgb(INK))
            .relative()
            .key_context(keys::CTX_PANEL)
            .on_action(cx.listener(|_, _: &keys::FocusNext, window, cx| {
                window.focus_next(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &keys::FocusPrev, window, cx| {
                window.focus_prev(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &keys::CloseModal, window, cx| {
                // Sin carteles abiertos, Escape solo saca el foco del campo.
                window.blur(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|panel, _: &keys::Save, _window, cx| panel.capture(cx)))
            .on_action(cx.listener(|panel, _: &keys::Find, window, cx| {
                let handle = panel.url_input.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|panel, _: &keys::Help, _window, cx| {
                panel.status = "Atajos: Tab foco, Ctrl+S captura, Ctrl+F buscar, Ctrl+Z deshacer, Ctrl+Retroceso borra palabra.".into();
                cx.notify();
            }))
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(0.))
                    .gap_3()
                    .p(px(14.))
                    .child(left)
                    .child(video),
            )
            .when(self.show_advanced, |d| d.child(advanced_modal(self, cx)))
            .when(self.show_inputs, |d| d.child(inputs_modal(self, cx)))
            .when(self.show_classes, |d| d.child(classes_modal(self, cx)))
    }
}

/// Barritas con los últimos valores de velocidad (FPS).
fn sparkline(hist: &VecDeque<f32>) -> Div {
    let mut row = div().flex().flex_row().items_end().gap_1().h(px(44.));
    if hist.is_empty() {
        return row.child(
            div()
                .text_size(px(10.5))
                .text_color(rgb(MUTED))
                .child("Esperando cuadros..."),
        );
    }
    let max = hist.iter().copied().fold(0f32, f32::max).max(10.0);
    for v in hist {
        let h = 2.0 + (v / max).clamp(0.0, 1.0) * 40.0;
        row = row.child(div().w(px(4.)).h(px(h)).rounded_t_sm().bg(rgb(ACCENT)));
    }
    row
}

fn chart(hours: &[u32; 12]) -> Div {
    let max = hours.iter().copied().max().unwrap_or(0).max(1);
    let mut bars = div().flex().flex_row().items_end().gap_2().h(px(60.));
    for (i, n) in hours.iter().enumerate() {
        let h = 6.0 + (*n as f32 / max as f32) * 52.0;
        bars = bars.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .flex_1()
                .child(
                    div()
                        .w_full()
                        .h(px(h))
                        .rounded_t_sm()
                        .bg(if *n > 0 { rgb(ACCENT) } else { rgb(0xdfe4ea) }),
                )
                .child(
                    div()
                        .text_size(px(9.))
                        .text_color(rgb(MUTED))
                        .child(SharedString::from(format!("{:02}h", i * 2))),
                ),
        );
    }
    bars
}

// ---------- hilo de video ----------

fn buscar(rels: &[&str]) -> Option<PathBuf> {
    let mut bases: Vec<PathBuf> = vec![storage::exe_dir()];
    let data = storage::data_dir().to_path_buf();
    if !bases.contains(&data) {
        bases.push(data);
    }
    if let Ok(cwd) = std::env::current_dir() {
        if !bases.contains(&cwd) {
            bases.push(cwd);
        }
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

/// Tapa usuario y clave de una dirección antes de escribirla en el log.
fn mask_pass(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    loop {
        let Some(i) = rest.find("://") else { break };
        out.push_str(&rest[..i + 3]);
        rest = &rest[i + 3..];
        if let Some(j) = rest.find('@') {
            if rest[..j].contains(':') {
                out.push_str("***:***");
                rest = &rest[j..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Escribe una línea con hora en `cctv.log`, en la carpeta de datos de la app.
/// Rota el archivo al llegar a `LOG_MAX_BYTES`. Nunca escribe en `%TEMP%`.
fn log_step(msg: &str) {
    let t = local_now();
    let linea = format!(
        "{:02}/{:02}/{:04} {:02}:{:02}:{:02} {}\n",
        t.day,
        t.month,
        t.year,
        t.hour,
        t.minute,
        t.second,
        mask_pass(msg)
    );
    let archivo = storage::log_path("cctv.log");
    storage::append_log(&archivo, &linea, storage::LOG_MAX_BYTES);
}

/// Espera `secs` segundos sin bloquear el corte del panel.
/// Devuelve false si el panel se desconectó.
fn esperar(cmd_rx: &Receiver<Cmd>, secs: u64) -> bool {
    let fin = Instant::now() + Duration::from_secs(secs);
    loop {
        let rest = fin.saturating_duration_since(Instant::now());
        if rest.is_zero() {
            return true;
        }
        match cmd_rx.recv_timeout(rest) {
            Ok(Cmd::Capture) | Ok(Cmd::Line(_)) | Ok(Cmd::Flip(_)) | Ok(Cmd::Classes(_)) | Ok(Cmd::LiveUpdate { .. }) => continue,
            Err(RecvTimeoutError::Timeout) => return true,
            Err(RecvTimeoutError::Disconnected) => return false,
        }
    }
}

/// Arranca el hilo de video. Si el hilo corta por un error interno,
/// el panel recibe un aviso en vez de quedar esperando para siempre.
fn worker(p: Params, tx: SyncSender<Msg>, cmd_rx: Receiver<Cmd>) {
    let aviso = tx.clone();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        video(p, tx, cmd_rx);
    }));
    if r.is_err() {
        log_step("panel: el hilo de video se detuvo por un error interno");
        let _ = aviso.send(Msg::Error(
            "El video se detuvo por un error interno. Mirá cctv.log junto al programa.".into(),
        ));
    }
}

fn video(p: Params, tx: SyncSender<Msg>, cmd_rx: Receiver<Cmd>) {
    let send = |m: Msg| tx.send(m).is_ok();

    let mut bases: Vec<PathBuf> = vec![storage::exe_dir()];
    let data = storage::data_dir().to_path_buf();
    if !bases.contains(&data) {
        bases.push(data);
    }
    if let Ok(cwd) = std::env::current_dir() {
        if !bases.contains(&cwd) {
            bases.push(cwd);
        }
    }
    bases.push(PathBuf::from("../CCTV_YOLO"));

    let custom = if p.custom_model.trim().is_empty() {
        None
    } else {
        Some(p.custom_model.as_str())
    };
    let Some(model_info) = model::pick(&bases, custom, p.imgsz) else {
        send(Msg::Error(
            "No encuentro el modelo. Revisá que la carpeta models esté junto al programa.".into(),
        ));
        return;
    };
    let imgsz = model_info.imgsz;
    if p.imgsz != imgsz {
        log_step(&format!("panel: pediste {0} px, uso {imgsz} px según el modelo", p.imgsz));
    }

    let Some(dll_dir) = buscar(&[
        "openvino",
        ".venv/Lib/site-packages/openvino/libs",
        "../CCTV_YOLO/.venv/Lib/site-packages/openvino/libs",
    ]) else {
        send(Msg::Error("No encuentro openvino_c.dll. Revisá que la carpeta openvino esté junto al programa.".into()));
        return;
    };
    // Primero el ffmpeg de la carpeta del programa; si está incompleto, el del sistema.
    let mut candidatos: Vec<(String, String)> = Vec::new();
    let mut faltantes_txt = String::new();
    if let Some(ff) = buscar(&["ffmpeg/ffmpeg.exe", "bin/ffmpeg.exe", "ffmpeg.exe"]) {
        let ff = ff.to_string_lossy().to_string();
        let fp = buscar(&["ffmpeg/ffprobe.exe", "bin/ffprobe.exe", "ffprobe.exe"])
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "ffprobe".into());
        let falta = faltantes_ffmpeg(&ff);
        if falta.is_empty() {
            candidatos.push((ff, fp));
        } else {
            log_step(&format!("panel: a ffmpeg le falta {}", falta.join(", ")));
            faltantes_txt = falta.join(", ");
        }
    }
    candidatos.push(("ffmpeg".into(), "ffprobe".into()));

    let xml = model_info.xml.to_string_lossy().to_string();
    let bin = model_info.bin.to_string_lossy().to_string();
    log_step(&format!("panel: cargo modelo {xml} ({imgsz} px, pedido {})", p.device));
    let opts = ov::Options {
        cpu_threads: 0,
        cache_dir: Some(storage::data_dir().join("ov_cache").to_string_lossy().to_string()),
    };
    let (ovi, fallback_msg) =
        match ov::OpenVino::load_with_fallback(dll_dir.to_string_lossy().as_ref(), &xml, &bin, &p.device, &opts) {
            Ok(ok) => ok,
            Err(e) => {
                send(Msg::Error(format!("No pude cargar OpenVINO: {e}")));
                return;
            }
        };
    if let Some(note) = fallback_msg {
        log_step(&format!("panel: {note}"));
    }
    log_step(&format!(
        "panel: modelo listo en {} (disponibles: {})",
        ovi.device,
        ovi.available.join(", ")
    ));
    let _ = send(Msg::Model {
        label: model_info.label.clone(),
        device: ovi.device.clone(),
        imgsz,
        names: model_info.names.clone(),
        available: ovi.available.clone(),
    });
    let input = unsafe { std::slice::from_raw_parts_mut(ovi.input_ptr(), 3 * imgsz * imgsz) };
    let live = p.url.starts_with("rtsp://") || p.url.starts_with("http://") || p.url.starts_with("https://");
    let capture_dir = storage::data_dir().join("capturas");

    let mut frames = 0usize;
    let mut last = Instant::now();
    let mut infer_acc = 0f64;
    let mut fps_txt = 0f32;
    let mut ms_txt = 0f32;
    let mut leidos = 0u64;
    let mut bytes = 0u64;
    let mut drops = 0u64;
    let mut reconexiones = 0u32;

    let mut espera = 2u64;
    // El conteo y los IDs siguen entre reconexiones: un corte breve no borra ni duplica.
    let mut tracker = Tracker::new();
    let track_clock = Instant::now();
    let mut line_norm = p.line;
    let mut flip = p.line_flip;
    let mut detect_on = p.detect;
    let mut conf = p.conf;
    let mut night_on = p.night;
    let mut track_on = p.track;
    let mut clases = p.classes.clone();
    let mut in_count = 0u32;
    let mut out_count = 0u32;
    let mut last_preview = Instant::now() - Duration::from_secs(30);
    // Eventos que todavía no se enviaron al dashboard. Se vacían en el micro-lote.
    let mut pending: VecDeque<String> = VecDeque::new();
    let mut batch_started: Option<Instant> = None;
    let state = p.sync.clone();
    let (pkt_tx, preview_tx, retry_rx) = start_reporters(state.clone());
    let preview_endpoint = p.server.as_deref().map(report::preview_url);
    loop {
        let mut abierto = None;
        let mut ultimo_err = String::new();
        for (ff, fp) in &candidatos {
            match Decoder::try_open_with_opts(ff, fp, &p.url, p.transport) {
                Ok(d) => {
                    abierto = Some(d);
                    break;
                }
                Err(e) => {
                    log_step(&format!("panel: {ff} falló: {e}"));
                    ultimo_err = e;
                }
            }
        }
        // Sin límite de reintentos, con una espera que no pasa de 30 s.
        let Some(decoder) = abierto else {
            let extra = if faltantes_txt.is_empty() {
                String::new()
            } else {
                format!(" A la carpeta ffmpeg le falta {faltantes_txt}: descomprimí el zip otra vez.")
            };
            reconexiones += 1;
            log_step(&format!("panel: sin fuente ({ultimo_err}); reintento en {espera} s"));
            let aviso = format!(
                "No puedo abrir la fuente ({ultimo_err}). Reintento en {espera} s.{extra}"
            );
            if !send(Msg::Status(aviso)) {
                return;
            }
            if !esperar(&cmd_rx, espera) {
                return;
            }
            espera = (espera * 2).min(30);
            continue;
        };
        espera = 2;
        let (w, h) = (decoder.w, decoder.h);
        log_step(&format!(
            "panel: fuente abierta {w}x{h} {} {} cuadros/s",
            decoder.codec, decoder.fps
        ));
        let _ = send(Msg::Info {
            w: w as u32,
            h: h as u32,
            codec: decoder.codec.clone(),
            src_fps: decoder.fps as f32,
        });
        let ffmpeg_log = decoder.log.clone();
        let fps = if decoder.fps > 1.0 { decoder.fps } else { 12.0 };
        let inicio = Instant::now();
        let mut n = 0usize;
        let mut last_pixels: Vec<u8> = Vec::new();

        let mut last_dets: Vec<cctv_spike::Det> = Vec::new();
        let mut last_tracked: Vec<(u64, cctv_spike::Det)> = Vec::new();
        let mut frame_i: u64 = 0;
        let cada = (p.infer_every.max(1) as u64) * (p.batch.max(1) as u64);
        let mut line_px = line_norm.map(|(ax, ay, bx, by)| {
            (ax * w as f32, ay * h as f32, bx * w as f32, by * h as f32)
        });
        tracker.resize(w, h);
        tracker.set_line(line_px);
        let mut restream_child: Option<std::process::Child> = None;
        if let Some(target) = &p.restream {
            let hay_rtsp = p.url.starts_with("rtsp://") || p.url.starts_with("rtsps://");
            if hay_rtsp {
                let ff = candidatos
                    .first()
                    .map(|(f, _)| f.clone())
                    .unwrap_or_else(|| "ffmpeg".into());
                let mut rc = Command::new(ff);
                rc.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i", &p.url, "-c", "copy", "-f"]);
                if target.starts_with("rtsp://") || target.starts_with("rtsps://") {
                    rc.arg("rtsp");
                } else {
                    rc.arg("hls");
                }
                rc.arg(target);
                silent(&mut rc);
                match rc.spawn() {
                    Ok(c) => {
                        log_step("panel: reenvío web iniciado");
                        restream_child = Some(c);
                    }
                    Err(e) => log_step(&format!("panel: no pude iniciar el reenvío web: {e}")),
                }
            }
        }

        while let Ok(rgb) = decoder.rx.recv() {
            let t = Instant::now();
            if detect_on {
                if frame_i % cada == 0 {
                    resize_nchw(&rgb, w, h, input, imgsz, imgsz);
                    let (dims, out) = ovi.infer();
                    last_dets = match model::OutputKind::from_dims(&dims) {
                        Some(kind) => model::decode_output(
                            unsafe { std::slice::from_raw_parts(out, kind.len()) },
                            kind,
                            Map::squeeze(w, h, imgsz),
                            conf,
                        ),
                        None => Vec::new(),
                    };
                    // Solo quedan las clases que el usuario eligió.
                    last_dets.retain(|d| clases.get(d.class).copied().unwrap_or(true));
                    if track_on {
                        let (tracked, cruces) =
                            tracker.update_count(&last_dets, track_clock.elapsed().as_secs_f64());
                        last_tracked = tracked;
                        let ts = iso_local();
                        for c in cruces {
                            let entra = (c.dir > 0) != flip;
                            if entra {
                                in_count += 1;
                            } else {
                                out_count += 1;
                            }
                            let tipo = if entra { "in" } else { "out" };
                            let label = report::json_escape(model_info.class_name(c.class));
                            if pending.len() >= 500 {
                                pending.pop_front();
                            }
                            pending.push_back(format!(
                                "{{\"event_type\":\"{tipo}\",\"track_id\":{},\"label\":\"{label}\",\"confidence\":{:.2},\"timestamp\":\"{ts}\"}}",
                                c.id, c.score
                            ));
                        }
                    }
                }
            } else {
                last_dets.clear();
                last_tracked.clear();
            }
            frame_i += 1;
            infer_acc += t.elapsed().as_secs_f64() * 1000.0;

            // La ventana espera RGBA: el cuadro de ffmpeg ya viene RGB.
            let mut rgba = vec![0u8; w * h * 4];
            if night_on {
                for (i, px) in rgb.chunks_exact(3).enumerate() {
                    let y = (0.299 * px[0] as f32 + 0.587 * px[1] as f32 + 0.114 * px[2] as f32) * 1.35;
                    let y = y.min(255.0) as u8;
                    rgba[i * 4] = y;
                    rgba[i * 4 + 1] = y;
                    rgba[i * 4 + 2] = y;
                    rgba[i * 4 + 3] = 255;
                }
            } else {
                for (i, px) in rgb.chunks_exact(3).enumerate() {
                    rgba[i * 4] = px[0];
                    rgba[i * 4 + 1] = px[1];
                    rgba[i * 4 + 2] = px[2];
                    rgba[i * 4 + 3] = 255;
                }
            }
            if track_on {
                for (id, d) in &last_tracked {
                    draw_box(&mut rgba, w, h, d.x1, d.y1, d.x2, d.y2, (0, 235, 120));
                    track::draw_label(&mut rgba, w, h, d.x1 + 2.0, d.y1 + 2.0, &id.to_string(), (0, 235, 120));
                }
            } else {
                for d in &last_dets {
                    draw_box(&mut rgba, w, h, d.x1, d.y1, d.x2, d.y2, (0, 235, 120));
                }
            }
            if let Some((ax, ay, bx, by)) = line_px {
                track::draw_line(&mut rgba, w, h, ax, ay, bx, by, (255, 220, 0));
                track::draw_dot(&mut rgba, w, h, ax, ay, (255, 220, 0));
                track::draw_dot(&mut rgba, w, h, bx, by, (255, 220, 0));
            }
            last_pixels = rgba.clone();

            // Reencolar eventos cuyo POST falló, al frente para conservar el orden.
            while let Ok(evs) = retry_rx.try_recv() {
                for ev in evs.into_iter().rev() {
                    if pending.len() >= 500 {
                        pending.pop_back();
                    }
                    pending.push_front(ev);
                }
                batch_started = None;
            }
            let ids = if track_on { last_tracked.len() } else { last_dets.len() };
            // Envío por eventos: al aparecer un evento arranca el micro-lote
            // (event_batch_sec) o se manda de inmediato con 25 o más pendientes.
            if let Some(server) = &p.server {
                if !pending.is_empty() {
                    if batch_started.is_none() {
                        batch_started = Some(Instant::now());
                    }
                    let batch_sec = state.event_batch_sec.load(Ordering::Relaxed).max(1);
                    let vencido = batch_started
                        .map(|t| t.elapsed() >= Duration::from_secs(batch_sec))
                        .unwrap_or(false);
                    if pending.len() >= 25 || vencido {
                        let events: Vec<String> = pending.drain(..).collect();
                        let inside = in_count.saturating_sub(out_count);
                        state.inside.store(inside as u64, Ordering::Relaxed);
                        let ver = state.config_version.load(Ordering::Relaxed);
                        let body = report::packet_json(
                            &p.name,
                            inside,
                            in_count,
                            out_count,
                            &iso_local(),
                            &events,
                            ver,
                        );
                        batch_started = None;
                        match pkt_tx.try_send(Job::Packet {
                            url: server.clone(),
                            body,
                            events: events.clone(),
                        }) {
                            Ok(()) => {}
                            Err(TrySendError::Full(job)) => {
                                if let Job::Packet { events: back, .. } = job {
                                    for ev in back.into_iter().rev() {
                                        if pending.len() >= 500 {
                                            pending.pop_back();
                                        }
                                        pending.push_front(ev);
                                    }
                                }
                                log_step("panel: la cola de envío está llena, reencolo los eventos");
                            }
                            Err(TrySendError::Disconnected(_)) => {}
                        }
                    }
                } else {
                    batch_started = None;
                }
            }
            // Vista previa liviana solo mientras dura la ventana de 2 min,
            // sin privacidad y respetando preview_fps (cola de capacidad 1).
            if let Some(endpoint) = &preview_endpoint {
                let now = now_ms();
                if now < state.preview_until_ms.load(Ordering::Relaxed)
                    && !state.privacy.load(Ordering::Relaxed)
                {
                    let fps = state.preview_fps.load(Ordering::Relaxed).clamp(1, 10);
                    let intervalo = Duration::from_millis(1000 / fps);
                    if last_preview.elapsed() >= intervalo {
                        last_preview = Instant::now();
                        let max_w = state.preview_w.load(Ordering::Relaxed) as u32;
                        let q = state.preview_q.load(Ordering::Relaxed) as u8;
                        if let Some(jpeg) = jpeg_preview(&rgba, w, h, max_w, q) {
                            let _ = preview_tx.try_send(Job::Preview {
                                url: endpoint.clone(),
                                body: jpeg,
                                camera: p.name.clone(),
                            });
                        }
                    }
                }
            }

            leidos += 1;
            bytes += rgb.len() as u64;
            frames += 1;
            let elapsed = last.elapsed().as_secs_f64();
            if elapsed >= 0.5 {
                fps_txt = frames as f64 as f32 / elapsed as f32;
                ms_txt = (infer_acc / frames as f64) as f32;
                frames = 0;
                infer_acc = 0.0;
                last = Instant::now();
            }

            match tx.try_send(Msg::Frame {
                pixels: rgba,
                w: w as u32,
                h: h as u32,
                fps: fps_txt,
                infer_ms: ms_txt,
                objs: last_dets.len(),
                leidos,
                bytes,
                drops,
                reconexiones,
                in_count,
                out_count,
                ids,
            }) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => drops += 1,
                Err(TrySendError::Disconnected(_)) => return,
            }

            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    Cmd::Line(nueva) => {
                        // Tocar A manda A-A solo para ver el punto: no borra el conteo.
                        let final_line = matches!(nueva, Some((ax, ay, bx, by)) if ax != bx || ay != by);
                        line_norm = nueva;
                        line_px = nueva.map(|(ax, ay, bx, by)| {
                            (ax * w as f32, ay * h as f32, bx * w as f32, by * h as f32)
                        });
                        if nueva.is_none() {
                            tracker.set_line(None);
                        } else if final_line {
                            tracker.set_line(line_px);
                            in_count = 0;
                            out_count = 0;
                            pending.clear();
                            let _ = send(Msg::Status(
                                "Línea A→B actualizada sin cortar la cámara.".into(),
                            ));
                        }
                    }
                    Cmd::Classes(nuevas) => {
                        clases = nuevas;
                        last_dets.retain(|d| clases.get(d.class).copied().unwrap_or(true));
                        last_tracked.retain(|(_, d)| clases.get(d.class).copied().unwrap_or(true));
                    }
                    Cmd::Flip(nuevo) => {
                        flip = nuevo;
                        tracker.reset_counts();
                        in_count = 0;
                        out_count = 0;
                        pending.clear();
                        let _ = send(Msg::Status(
                            "Orientación de la línea invertida. Contadores en cero.".into(),
                        ));
                    }
                    Cmd::LiveUpdate {
                        detect: d,
                        conf: c,
                        night: n,
                        track: t,
                        flip: f,
                    } => {
                        detect_on = d;
                        conf = c;
                        night_on = n;
                        track_on = t;
                        flip = f;
                        if !track_on {
                            last_tracked.clear();
                        }
                        let _ = send(Msg::Status(
                            "Ajustes remotos aplicados sin cortar la cámara.".into(),
                        ));
                    }
                    Cmd::Capture => {
                        let msg = match save_capture(&last_pixels, w, h, &capture_dir) {
                            Ok(path) => {
                                log_step(&format!("panel: captura guardada en {}", path.display()));
                                Msg::Captured(format!("Captura guardada en {}", path.display()))
                            }
                            Err(e) => {
                                log_step(&format!("panel: no pude guardar la captura: {e}"));
                                Msg::Status(format!("No pude guardar la captura: {e}"))
                            }
                        };
                        if !send(msg) {
                            return;
                        }
                    }
                }
            }

            if !live {
                n += 1;
                let objetivo = n as f64 / fps;
                let hecho = inicio.elapsed().as_secs_f64();
                if objetivo > hecho {
                    std::thread::sleep(Duration::from_secs_f64(objetivo - hecho));
                }
            }
        }
        if let Some(mut c) = restream_child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        drop(decoder);
        if !live {
            log_step("panel: el archivo terminó, lo repito");
            continue; // un archivo se repite solo
        }
        reconexiones += 1;
        log_step("panel: se cortó la señal, reconecto");
        let detalle = ffmpeg_log
            .lock()
            .ok()
            .map(|s| s.trim().lines().last().unwrap_or("").to_string())
            .unwrap_or_default();
        let aviso = if detalle.is_empty() {
            format!("Se cortó la señal de {}. Reconectando...", p.url)
        } else {
            format!("Se cortó la señal de {}. Reconectando... ({detalle})", p.url)
        };
        if !send(Msg::Status(aviso)) {
            return;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn save_capture(rgba: &[u8], w: usize, h: usize, dir: &PathBuf) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut rgb = vec![0u8; w * h * 3];
    for (i, px) in rgba.chunks_exact(4).enumerate() {
        rgb[i * 3] = px[0];
        rgb[i * 3 + 1] = px[1];
        rgb[i * 3 + 2] = px[2];
    }
    let img = image::RgbImage::from_raw(w as u32, h as u32, rgb).ok_or_else(|| "cuadro inválido".to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = dir.join(format!("captura_{stamp}.jpg"));
    img.save(&path).map_err(|e| e.to_string())?;
    Ok(path)
}

fn main() {
    // SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX
    unsafe { SetErrorMode(0x0001 | 0x8000) };
    let freed = storage::purge_tmp();
    log_step("panel: inicio");
    if freed > 0 {
        log_step(&format!("panel: limpié {:.1} MB de temporales de una sesión anterior", freed as f64 / 1_048_576.0));
    }
    let cfg = PanelConfig::load();
    storage::spawn_housekeeping(
        storage::Retention {
            dirs: vec![storage::data_dir().join("capturas")],
            max_age_days: cfg.retention_days,
            max_total_mb: cfg.max_storage_mb,
        },
        Duration::from_secs(3600),
        |m| log_step(&m),
    );
    std::panic::set_hook(Box::new(move |info| {
        log_step(&format!("ERROR: {info}"));
    }));

    // Un archivo pasado por consola (o arrastrado sobre el .exe) se abre solo.
    let initial = std::env::args().skip(1).find(|a| !a.starts_with("--"));
    let (tx, rx) = mpsc::sync_channel::<Msg>(4);

    application().with_quit_mode(QuitMode::LastWindowClosed).run(move |cx: &mut App| {
        keys::bind_keys(cx);

        let bounds = Bounds::centered(None, size(px(1180.0), px(900.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Vigía CCTV".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_, cx| cx.new(|cx| Panel::new(rx, tx, initial, cx)),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
