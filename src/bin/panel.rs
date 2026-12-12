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

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{
    self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError, TrySendError,
};
use std::time::{Duration, Instant};

use cctv_spike::onvif::{self, Device};
use cctv_spike::{decode_with, draw_box, faltantes_ffmpeg, ov, resize_nchw, Decoder, Map};
use gpui::{
    div, img, prelude::*, px, rgb, size, App, AppContext, Bounds, Context, Div, Entity,
    Focusable, FontWeight, MouseButton, MouseDownEvent, ObjectFit, QuitMode, Render, RenderImage,
    SharedString, Stateful, Styled, Window, WindowBounds, WindowOptions,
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
    },
    /// Datos de la fuente que se abrió (códec, tamaño, FPS de la cámara).
    Info { w: u32, h: u32, codec: String, src_fps: f32 },
    Status(String),
    Error(String),
    Devices(Vec<Device>),
    Uri(String, String),
    Captured(String),
}

enum Cmd {
    Capture,
}

struct Params {
    url: String,
    imgsz: usize,
    conf: f32,
    detect: bool,
    night: bool,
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
    detect: bool,
    sens: u32,
    night: bool,
    privacy: bool,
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
}

impl Panel {
    fn new(msg_rx: Receiver<Msg>, msg_tx: SyncSender<Msg>, initial: Option<String>, cx: &mut Context<Self>) -> Self {
        let url_input = cx.new(|cx| TextInput::new("rtsp://usuario:clave@192.168.0.10:554/stream1", cx));
        let user_input = cx.new(|cx| TextInput::new("usuario", cx));
        let pass_input = cx.new(|cx| TextInput::new("clave", cx));

        cx.spawn(async move |this, cx| loop {
            let _ = this.update(cx, |panel, cx| {
                let mut changed = false;
                loop {
                    match panel.msg_rx.try_recv() {
                        Ok(Msg::Frame { pixels, w, h, fps, infer_ms, objs, leidos, bytes, drops, reconexiones }) => {
                            if panel.frame.is_none() {
                                panel.status = "En vivo".into();
                            }
                            panel.connected = true;
                            panel.leidos = leidos;
                            panel.bytes_total = bytes;
                            panel.drops = drops;
                            panel.reconexiones = reconexiones;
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
                        Ok(Msg::Info { w, h, codec, src_fps }) => {
                            panel.fw = w;
                            panel.fh = h;
                            panel.codec = codec;
                            panel.src_fps = src_fps;
                            panel.connected = true;
                            changed = true;
                        }
                        Ok(Msg::Status(s)) => {
                            panel.status = s;
                            changed = true;
                        }
                        Ok(Msg::Error(e)) => {
                            panel.error = Some(e);
                            panel.frame = None;
                            panel.connected = false;
                            panel.cmd_tx = None;
                            changed = true;
                        }
                        Ok(Msg::Devices(list)) => {
                            panel.busy_onvif = false;
                            panel.status = if list.is_empty() {
                                "No apareció ninguna cámara ONVIF. Revisá que estén en la misma red.".into()
                            } else {
                                format!("{} cámara(s) ONVIF encontradas.", list.len())
                            };
                            panel.devices = list;
                            changed = true;
                        }
                        Ok(Msg::Uri(name, url)) => {
                            panel.pending_url = Some(url);
                            panel.status = format!("{name}: dirección RTSP lista. Tocá Abrir.");
                            panel.error = None;
                            changed = true;
                        }
                        Ok(Msg::Captured(path)) => {
                            panel.captures += 1;
                            panel.status = path;
                            changed = true;
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            changed = true;
                            break;
                        }
                    }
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
            cameras: Vec::new(),
            selected: 0,
            quality: 0,
            detect: true,
            sens: 70,
            night: false,
            privacy: false,
            dirty: false,
            busy_onvif: false,
            devices: Vec::new(),
            url_input,
            user_input,
            pass_input,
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
            panel.cameras.push(Camera { name, url });
            panel.selected = 0;
            panel.start(cx);
        }
        panel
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
        let params = Params {
            url: cam.url.clone(),
            imgsz: self.imgsz(),
            conf: self.conf(),
            detect: self.detect,
            night: self.night,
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
            self.cameras.push(Camera { name, url });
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
            self.cameras.push(Camera { name, url: path });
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
        if self.privacy {
            self.stop(cx);
            self.status = "Modo privacidad: la cámara está en pausa.".into();
        } else if !self.cameras.is_empty() {
            self.start(cx);
        }
        cx.notify();
    }
}

fn name_from_url(url: &str) -> String {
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
                                        panel.dirty = true;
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
                            cx.notify();
                        }))),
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
                                        div().flex_1().child(button("open", "Abrir", true, cx.listener(
                                            |panel, _: &MouseDownEvent, _w, cx| panel.open_url(cx),
                                        ))),
                                    )
                                    .child(
                                        div().flex_1().child(button("file", "Archivo...", false, cx.listener(
                                            |panel, _: &MouseDownEvent, _w, cx| panel.pick_file(cx),
                                        ))),
                                    ),
                            )
                            .child(button_bad("disconnect", "Desconectar", cx.listener(
                                |panel, _: &MouseDownEvent, _w, cx| panel.disconnect(cx),
                            )))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(div().flex_1().child(input_box(self.user_input.clone())))
                                    .child(div().flex_1().child(input_box(self.pass_input.clone()))),
                            )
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
                    .child(
                        div().mt_3().child(button("save", "Guardar cambios", true, cx.listener(
                            |panel, _: &MouseDownEvent, _w, cx| {
                                panel.privacy = false;
                                panel.start(cx);
                            },
                        ))),
                    ),
            );

        // Columna derecha: video, datos y gráfico.
        let ratio = if self.fh > 0 { self.fw as f32 / self.fh as f32 } else { 16.0 / 9.0 };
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
                                    .h_full()
                                    .aspect_ratio(ratio)
                                    .overflow_hidden()
                                    .rounded_lg()
                                    .when_some(self.frame.clone(), |d, frame| {
                                        d.child(img(frame).size_full().object_fit(ObjectFit::Contain))
                                    })
                                    .when(self.frame.is_none(), |d| {
                                        d.flex().items_center().justify_center().px(px(16.)).child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(rgb(0x9aa3af))
                                                .child(SharedString::from(if self.privacy {
                                                    "Modo privacidad activo".to_string()
                                                } else {
                                                    "Sin video. Elegí una fuente y tocá Abrir.".to_string()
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
                            } else {
                                format!(
                                    "{} · {}x{} · {:.1} FPS · inferencia {:.1} ms · {} objetos",
                                    quality_label, self.fw, self.fh, self.fps, self.infer_ms, self.objs
                                )
                            })),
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

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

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

/// Escribe una línea con hora en `cctv.log`, junto al programa.
/// Si esa carpeta no se puede escribir, usa la carpeta temporal.
fn log_step(msg: &str) {
    use std::io::Write as _;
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
    let junto_al_exe = exe_dir().join("cctv.log");
    let archivo = if junto_al_exe.exists() {
        junto_al_exe
    } else {
        match std::fs::OpenOptions::new().create(true).append(true).open(&junto_al_exe) {
            Ok(mut f) => {
                let _ = f.write_all(linea.as_bytes());
                return;
            }
            Err(_) => std::env::temp_dir().join("cctv.log"),
        }
    };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&archivo) {
        let _ = f.write_all(linea.as_bytes());
    }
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
            Ok(Cmd::Capture) => continue,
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

    let modelos_320 = |()| {
        buscar(&[
            "models/yolo11n_320_int8_openvino_model/yolo11n.xml",
            "models/yolo11n_int8_openvino_model/yolo11n.xml",
            "../CCTV_YOLO/yolo11n_int8_openvino_model/yolo11n.xml",
        ])
    };
    // El tamaño de entrada sale del modelo que se abre, no del ajuste.
    // Si no está el de 480, se usa el de 320 para no escribir fuera del buffer.
    let (model_xml, imgsz) = if p.imgsz >= 480 {
        match buscar(&[
            "models/yolo11n_480_int8_openvino_model/yolo11n_480.xml",
            "../CCTV_SPIKE_RUST/models/yolo11n_480_int8_openvino_model/yolo11n_480.xml",
            "../CCTV_YOLO/yolo11n_480_int8_openvino_model/yolo11n_480.xml",
        ]) {
            Some(m) => (Some(m), 480),
            None => {
                log_step("panel: falta el modelo de 480, uso el de 320");
                (modelos_320(()), 320)
            }
        }
    } else {
        (modelos_320(()), 320)
    };
    let Some(model_xml) = model_xml else {
        send(Msg::Error("No encuentro el modelo. Revisá que la carpeta models esté junto al programa.".into()));
        return;
    };
    let Some(dll_dir) = buscar(&["openvino", "../CCTV_YOLO/.venv/Lib/site-packages/openvino/libs"]) else {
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

    let xml = model_xml.to_string_lossy().to_string();
    let bin = xml.replace(".xml", ".bin");
    log_step(&format!("panel: cargo modelo {xml}"));
    log_step(&format!("panel: abro modelo {xml} con {imgsz} píxeles"));
    let ovi = ov::OpenVino::load(dll_dir.to_string_lossy().as_ref(), &xml, &bin, "CPU");
    let input = unsafe { std::slice::from_raw_parts_mut(ovi.input_ptr(), 3 * imgsz * imgsz) };
    let live = p.url.starts_with("rtsp://") || p.url.starts_with("http://") || p.url.starts_with("https://");
    let capture_dir = exe_dir().join("capturas");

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
    loop {
        let mut abierto = None;
        let mut ultimo_err = String::new();
        for (ff, fp) in &candidatos {
            match Decoder::try_open_with(ff, fp, &p.url) {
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

        while let Ok(rgb) = decoder.rx.recv() {
            let t = Instant::now();
            let mut dets = Vec::new();
            if p.detect {
                resize_nchw(&rgb, w, h, input, imgsz, imgsz);
                let (dims, out) = unsafe { ovi.infer() };
                let rows = dims.get(1).copied().unwrap_or(84) as usize;
                let cols = dims.get(2).copied().unwrap_or(2100) as usize;
                dets = decode_with(
                    unsafe { std::slice::from_raw_parts(out, rows * cols) },
                    rows,
                    cols,
                    Map::squeeze(w, h, imgsz),
                    p.conf,
                );
            }
            infer_acc += t.elapsed().as_secs_f64() * 1000.0;

            // La ventana espera RGBA: el cuadro de ffmpeg ya viene RGB.
            let mut rgba = vec![0u8; w * h * 4];
            if p.night {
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
            for d in &dets {
                draw_box(&mut rgba, w, h, d.x1, d.y1, d.x2, d.y2, (0, 235, 120));
            }
            last_pixels = rgba.clone();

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
                objs: dets.len(),
                leidos,
                bytes,
                drops,
                reconexiones,
            }) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => drops += 1,
                Err(TrySendError::Disconnected(_)) => return,
            }

            while cmd_rx.try_recv().is_ok() {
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

            if !live {
                n += 1;
                let objetivo = n as f64 / fps;
                let hecho = inicio.elapsed().as_secs_f64();
                if objetivo > hecho {
                    std::thread::sleep(Duration::from_secs_f64(objetivo - hecho));
                }
            }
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
    log_step("panel: inicio");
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
