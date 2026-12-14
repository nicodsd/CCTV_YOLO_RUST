//! Núcleo compartido del spike: OpenVINO, decodificación por ffmpeg, preprocesado y NMS.

pub mod model;
pub mod net;
pub mod onvif;
pub mod ov;
pub mod report;
pub mod storage;
pub mod track;

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// En Windows, `CREATE_NO_WINDOW`: ffmpeg y ffprobe no abren su propia consola.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Crea un comando que no muestra ventana de consola en Windows.
fn cmd(prog: &str) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(prog);
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    storage::child_env(&mut c);
    c
}

/// Nombres de las 80 clases que detecta el modelo (orden COCO / YOLO).
pub const CLASES: [&str; 80] = [
    "person", "bicycle", "car", "motorcycle", "airplane", "bus", "train", "truck", "boat",
    "traffic light", "fire hydrant", "stop sign", "parking meter", "bench", "bird", "cat",
    "dog", "horse", "sheep", "cow", "elephant", "bear", "zebra", "giraffe", "backpack",
    "umbrella", "handbag", "tie", "suitcase", "frisbee", "skis", "snowboard", "sports ball",
    "kite", "baseball bat", "baseball glove", "skateboard", "surfboard", "tennis racket",
    "bottle", "wine glass", "cup", "fork", "knife", "spoon", "bowl", "banana", "apple",
    "sandwich", "orange", "broccoli", "carrot", "hot dog", "pizza", "donut", "cake", "chair",
    "couch", "potted plant", "bed", "dining table", "toilet", "tv", "laptop", "mouse",
    "remote", "keyboard", "cell phone", "microwave", "oven", "toaster", "sink",
    "refrigerator", "book", "clock", "vase", "scissors", "teddy bear", "hair drier",
    "toothbrush",
];

pub const IN_W: usize = 320;
pub const IN_H: usize = 320;
pub const CONF: f32 = 0.25;
pub const IOU: f32 = 0.45;

#[derive(Clone, Copy, Debug)]
pub struct Det {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub score: f32,
    pub class: usize,
}

/// Datos de la fuente que da ffprobe.
#[derive(Clone, Debug)]
pub struct Probe {
    pub w: usize,
    pub h: usize,
    pub codec: String,
    pub fps: f64,
}

fn es_rtsp(video: &str) -> bool {
    video.starts_with("rtsp://") || video.starts_with("rtsps://")
}

/// Fuente por red: rtsp, http(s) (HLS de YouTube), tcp o udp.
fn es_red(video: &str) -> bool {
    let v = video.to_ascii_lowercase();
    v.starts_with("rtsp://")
        || v.starts_with("rtsps://")
        || v.starts_with("http://")
        || v.starts_with("https://")
        || v.starts_with("tcp://")
        || v.starts_with("udp://")
}

fn es_dshow(video: &str) -> bool {
    video.starts_with("dshow:")
}

/// Cómo viaja el video RTSP hasta el programa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Auto,
    Tcp,
    Udp,
}

impl Transport {
    pub fn from_str(s: &str) -> Transport {
        match s.to_ascii_lowercase().as_str() {
            "tcp" => Transport::Tcp,
            "udp" => Transport::Udp,
            _ => Transport::Auto,
        }
    }

    fn rtsp(self) -> &'static str {
        match self {
            Transport::Udp => "udp",
            _ => "tcp",
        }
    }
}

/// Milisegundos del reloj del sistema (solo para medir esperas).
fn ahora_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Opciones de RTSP para que ffmpeg no quede colgado si la cámara no responde.
/// `-timeout` es el tiempo máximo de espera de cada operación de socket (µs).
/// No se usa `-rw_timeout`: este ffmpeg no lo acepta en RTSP y no abre nada.
fn opciones_rtsp(c: &mut Command, transport: Transport) {
    c.args(["-rtsp_transport", transport.rtsp(), "-timeout", "5000000"]);
}

/// Segundos sin cuadros antes de cortar ffmpeg y reconectar.
pub const SIN_CUADROS_SEG: u64 = 10;

/// DLL de ffmpeg que faltan junto a `exe`. Vacío si está completo o si es estático.
pub fn faltantes_ffmpeg(exe: &str) -> Vec<String> {
    let Some(dir) = Path::new(exe).parent() else { return Vec::new() };
    if dir.as_os_str().is_empty() {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let dlls: Vec<String> = rd
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_lowercase())
        .filter(|n| n.ends_with(".dll"))
        .collect();
    if dlls.is_empty() {
        return Vec::new();
    }
    ["avcodec", "avformat", "avutil", "swscale", "swresample", "avfilter", "avdevice"]
        .iter()
        .filter(|r| !dlls.iter().any(|d| d.starts_with(*r)))
        .map(|r| format!("{r}-*.dll"))
        .collect()
}

pub fn probe_size(video: &str) -> (usize, usize) {
    probe_size_with("ffprobe", video)
}

pub fn probe_size_with(ffprobe: &str, video: &str) -> (usize, usize) {
    probe_size_try(ffprobe, video).unwrap_or_else(|e| panic!("{e}"))
}

fn probe_size_try(ffprobe: &str, video: &str) -> Result<(usize, usize), String> {
    let p = probe_info(ffprobe, video)?;
    Ok((p.w, p.h))
}

/// Lee tamaño, códec y cuadros por segundo de la fuente (archivo o cámara).
pub fn probe_info(ffprobe: &str, video: &str) -> Result<Probe, String> {
    probe_info_opts(ffprobe, video, Transport::Auto)
}

pub fn probe_info_opts(ffprobe: &str, video: &str, transport: Transport) -> Result<Probe, String> {
    let mut c = cmd(ffprobe);
    c.args(["-v", "error"]);
    if es_dshow(video) {
        c.args(["-f", "dshow"]);
    } else if es_rtsp(video) {
        // Muchas cámaras solo entregan el video por TCP.
        opciones_rtsp(&mut c, transport);
    }
    c.args([
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=width,height,codec_name,r_frame_rate",
        "-of",
        "default=noprint_wrappers=1",
    ]);
    if let Some(dev) = video.strip_prefix("dshow:") {
        c.args(["-i", &format!("video={dev}")]);
    } else {
        c.arg(video);
    }
    // ffprobe se cuelga con algunas señales en vivo (por ejemplo un HLS de
    // YouTube). Se le pone un tope: si no responde, se corta y se reintenta.
    let mut child = c
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("no se pudo ejecutar ffprobe ({ffprobe}): {e}"))?;
    let limite = if es_red(video) { 15 } else { 8 };
    let inicio = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if inicio.elapsed() >= std::time::Duration::from_secs(limite) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "ffprobe no respondió en {limite} s para {video}"
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(e) => return Err(format!("ffprobe falló: {e}")),
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("no se pudo leer la salida de ffprobe: {e}"))?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let err = err.lines().last().unwrap_or("").trim().to_string();
        return Err(if err.is_empty() {
            format!("ffprobe no devolvió datos de {video}")
        } else {
            format!("ffprobe: {err}")
        });
    }
    // Líneas "clave=valor", en el orden que quiera ffprobe.
    let campo = |k: &str| -> String {
        s.lines()
            .find_map(|l| l.trim().strip_prefix(k).and_then(|r| r.strip_prefix('=')))
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let w = campo("width").parse().unwrap_or(0);
    let h = campo("height").parse().unwrap_or(0);
    let codec = campo("codec_name");
    let rate = campo("r_frame_rate");
    let mut parts = rate.split('/');
    let num: f64 = parts.next().unwrap_or("0").trim().parse().unwrap_or(0.0);
    let den: f64 = parts.next().unwrap_or("1").trim().parse().unwrap_or(1.0);
    let fps = if num > 0.0 && den > 0.0 { num / den } else { 0.0 };
    if w == 0 || h == 0 {
        return Err(format!("ffprobe leyó datos incompletos de {video}"));
    }
    Ok(Probe { w, h, codec, fps })
}

/// Cuadros por segundo del video (0.0 si no se puede leer).
pub fn probe_fps(ffprobe: &str, video: &str) -> f64 {
    probe_info(ffprobe, video).map(|p| p.fps).unwrap_or(0.0)
}

/// Arranca ffmpeg y devuelve (proceso, receptor de frames rgb24, ancho, alto).
pub struct Decoder {
    child: Arc<Mutex<Child>>,
    pub rx: mpsc::Receiver<Vec<u8>>,
    pub w: usize,
    pub h: usize,
    pub fps: f64,
    pub codec: String,
    /// Últimas líneas de error de ffmpeg (para mostrarlas en pantalla).
    pub log: Arc<Mutex<String>>,
    /// Momento del último cuadro recibido, para el vigilante.
    ultimo: Arc<AtomicU64>,
    /// Se apaga al cerrar el decodificador.
    vivo: Arc<AtomicBool>,
}

impl Decoder {
    /// Corta ffmpeg ahora. El hilo lector termina y el receptor se cierra.
    pub fn stop(&self) {
        if let Ok(mut ch) = self.child.lock() {
            let _ = ch.kill();
        }
    }
}

impl Decoder {
    pub fn open(video: &str) -> Decoder {
        Decoder::open_with("ffmpeg", "ffprobe", video)
    }

    /// Igual que `open`, pero con la ruta de ffmpeg y ffprobe indicada.
    pub fn open_with(ffmpeg: &str, ffprobe: &str, video: &str) -> Decoder {
        Decoder::try_open_with(ffmpeg, ffprobe, video).unwrap_or_else(|e| panic!("{e}"))
    }

    /// Igual que `open_with`, pero devuelve el error en vez de cortar el programa.
    pub fn try_open_with(ffmpeg: &str, ffprobe: &str, video: &str) -> Result<Decoder, String> {
        Decoder::try_open_with_opts(ffmpeg, ffprobe, video, Transport::Auto)
    }

    pub fn try_open_with_opts(
        ffmpeg: &str,
        ffprobe: &str,
        video: &str,
        transport: Transport,
    ) -> Result<Decoder, String> {
        let probe = probe_info_opts(ffprobe, video, transport)?;
        let (w, h) = (probe.w, probe.h);
        if w == 0 || h == 0 {
            return Err(format!("no se pudo leer el tamaño del video: {video}"));
        }
        let frame_bytes = w * h * 3;
        let mut c = cmd(ffmpeg);
        c.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
        if es_dshow(video) {
            c.args(["-f", "dshow"]);
        } else if es_rtsp(video) {
            c.args(["-fflags", "nobuffer"]);
            opciones_rtsp(&mut c, transport);
        }
        if let Some(dev) = video.strip_prefix("dshow:") {
            c.args(["-i", &format!("video={dev}")]);
        } else {
            c.arg("-i").arg(video);
        }
        c.args(["-an", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"]);
        let mut child = c
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("no se pudo iniciar ffmpeg ({ffmpeg}): {e}"))?;
        // Guardamos el error de ffmpeg para poder mostrarlo si la fuente se corta.
        let log = Arc::new(Mutex::new(String::new()));
        if let Some(mut err) = child.stderr.take() {
            let log2 = log.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 1024];
                loop {
                    match err.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut s) = log2.lock() {
                                s.push_str(&String::from_utf8_lossy(&buf[..n]));
                                if s.len() > 4000 {
                                    let cut = s.len() - 4000;
                                    s.drain(..cut);
                                }
                            }
                        }
                    }
                }
            });
        }
        let mut stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(4);
        let ultimo = Arc::new(AtomicU64::new(ahora_ms()));
        let vivo = Arc::new(AtomicBool::new(true));
        let ultimo_lector = ultimo.clone();
        std::thread::spawn(move || loop {
            let mut buf = vec![0u8; frame_bytes];
            match stdout.read_exact(&mut buf) {
                Ok(()) => {
                    ultimo_lector.store(ahora_ms(), Ordering::Relaxed);
                    if tx.send(buf).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        });

        let child = Arc::new(Mutex::new(child));

        // Vigilante: un `read` colgado no se desbloquea solo. Si no llegan
        // cuadros en SIN_CUADROS_SEG, se corta ffmpeg para que el panel reconecte.
        // Vale para toda fuente de red: un HLS de YouTube también se cuelga.
        if es_red(video) {
            // Un HLS tarda más en arrancar que un RTSP: se le da más margen.
            let limite = if es_rtsp(video) { SIN_CUADROS_SEG } else { 20 };
            let (reloj, senal, proceso, log2) =
                (ultimo.clone(), vivo.clone(), child.clone(), log.clone());
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                if !senal.load(Ordering::Relaxed) {
                    return;
                }
                let quieto = ahora_ms().saturating_sub(reloj.load(Ordering::Relaxed)) / 1000;
                if quieto >= limite {
                    if let Ok(mut s) = log2.lock() {
                        s.push_str(&format!(
                            "sin cuadros por {quieto} s: corto ffmpeg para reconectar\n"
                        ));
                    }
                    if let Ok(mut ch) = proceso.lock() {
                        let _ = ch.kill();
                    }
                    return;
                }
            });
        }

        Ok(Decoder { child, rx, w, h, fps: probe.fps, codec: probe.codec, log, ultimo, vivo })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.vivo.store(false, Ordering::Relaxed);
        if let Ok(mut ch) = self.child.lock() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
    }
}

/// Bilineal RGB u8 -> NCHW f32 normalizado (0..1)
pub fn resize_nchw(src: &[u8], sw: usize, sh: usize, dst: &mut [f32], dw: usize, dh: usize) {
    let xr = sw as f32 / dw as f32;
    let yr = sh as f32 / dh as f32;
    let plane = dw * dh;
    for dy in 0..dh {
        let sy = (dy as f32 + 0.5) * yr - 0.5;
        let y0 = sy.floor().max(0.0) as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = (sy - y0 as f32).clamp(0.0, 1.0);
        for dx in 0..dw {
            let sx = (dx as f32 + 0.5) * xr - 0.5;
            let x0 = sx.floor().max(0.0) as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = (sx - x0 as f32).clamp(0.0, 1.0);
            let i00 = (y0 * sw + x0) * 3;
            let i01 = (y0 * sw + x1) * 3;
            let i10 = (y1 * sw + x0) * 3;
            let i11 = (y1 * sw + x1) * 3;
            let p = dy * dw + dx;
            for c in 0..3 {
                let top = src[i00 + c] as f32 * (1.0 - wx) + src[i01 + c] as f32 * wx;
                let bot = src[i10 + c] as f32 * (1.0 - wx) + src[i11 + c] as f32 * wx;
                dst[c * plane + p] = (top * (1.0 - wy) + bot * wy) / 255.0;
            }
        }
    }
}

/// Cómo pasar de las coordenadas del modelo a las del cuadro real.
#[derive(Clone, Copy, Debug)]
pub struct Map {
    /// Corrimiento del cuadro dentro de la entrada del modelo (relleno).
    pub ox: f32,
    pub oy: f32,
    /// Píxeles del cuadro por píxel del modelo.
    pub sx: f32,
    pub sy: f32,
}

impl Map {
    /// Cuadro estirado a un cuadrado (sin relleno).
    pub fn squeeze(w: usize, h: usize, imgsz: usize) -> Map {
        Map { ox: 0.0, oy: 0.0, sx: w as f32 / imgsz as f32, sy: h as f32 / imgsz as f32 }
    }

    fn x(&self, v: f32) -> f32 {
        (v - self.ox) * self.sx
    }

    fn y(&self, v: f32) -> f32 {
        (v - self.oy) * self.sy
    }
}

pub fn iou(a: &Det, b: &Det) -> f32 {
    let x1 = a.x1.max(b.x1);
    let y1 = a.y1.max(b.y1);
    let x2 = a.x2.min(b.x2);
    let y2 = a.y2.min(b.y2);
    let inter = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
    let union = (a.x2 - a.x1) * (a.y2 - a.y1) + (b.x2 - b.x1) * (b.y2 - b.y1) - inter;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}

/// Dibuja el borde de una caja sobre un buffer RGBA.
/// Recorta la caja al tamaño del cuadro para que no se corte en los bordes.
pub fn draw_box(rgba: &mut [u8], w: usize, h: usize, x1: f32, y1: f32, x2: f32, y2: f32, color: (u8, u8, u8)) {
    if w == 0 || h == 0 {
        return;
    }
    let x1 = x1.max(0.0).min(w as f32 - 1.0);
    let y1 = y1.max(0.0).min(h as f32 - 1.0);
    let x2 = x2.max(0.0).min(w as f32 - 1.0);
    let y2 = y2.max(0.0).min(h as f32 - 1.0);
    if x2 <= x1 || y2 <= y1 {
        return;
    }
    let x1 = x1 as usize;
    let y1 = y1 as usize;
    let x2 = x2 as usize;
    let y2 = y2 as usize;
    let put = |rgba: &mut [u8], x: usize, y: usize| {
        let i = (y * w + x) * 4;
        if i + 3 < rgba.len() {
            rgba[i] = color.0;
            rgba[i + 1] = color.1;
            rgba[i + 2] = color.2;
            rgba[i + 3] = 255;
        }
    };
    for x in x1..=x2 {
        for dy in 0..2 {
            if y1 + dy < h {
                put(rgba, x, y1 + dy);
            }
            if y2 >= dy {
                put(rgba, x, y2 - dy);
            }
        }
    }
    for y in y1..=y2 {
        for dx in 0..2 {
            if x1 + dx < w {
                put(rgba, x1 + dx, y);
            }
            if x2 >= dx {
                put(rgba, x2 - dx, y);
            }
        }
    }
}

/// Salida [1,84,2100] -> cajas en coordenadas del frame original.
pub fn decode(out: &[f32], rows: usize, cols: usize, map: Map) -> Vec<Det> {
    decode_with(out, rows, cols, map, CONF)
}

/// Igual que `decode`, con el umbral de confianza indicado.
/// `map` pasa de la entrada del modelo (320 o 480) al frame real.
pub fn decode_with(out: &[f32], rows: usize, cols: usize, map: Map, conf: f32) -> Vec<Det> {
    let mut dets: Vec<Det> = Vec::with_capacity(32);
    for a in 0..cols {
        let mut best = 0.0f32;
        let mut best_c = 0usize;
        for c in 4..rows {
            let s = out[c * cols + a];
            if s > best {
                best = s;
                best_c = c - 4;
            }
        }
        if best < conf {
            continue;
        }
        let cx = map.x(out[a]);
        let cy = map.y(out[cols + a]);
        let w = out[2 * cols + a] * map.sx;
        let h = out[3 * cols + a] * map.sy;
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        dets.push(Det { x1: cx - w / 2.0, y1: cy - h / 2.0, x2: cx + w / 2.0, y2: cy + h / 2.0, score: best, class: best_c });
    }
    dets.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    let mut keep: Vec<Det> = Vec::new();
    'outer: for d in dets {
        for k in &keep {
            if d.class == k.class && iou(&d, k) > IOU {
                continue 'outer;
            }
        }
        keep.push(d);
        if keep.len() >= 100 {
            break;
        }
    }
    keep
}
