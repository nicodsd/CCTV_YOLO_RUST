//! Arma los datos que espera el dashboard web (`/api/events`, `/api/preview`,
//! `/api/device/sync` y `/api/camera/config`).

pub fn json_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " ")
}

/// El envío de conteo va a /api/events; la imagen va a /api/preview.
pub fn preview_url(server: &str) -> String {
    let s = server.trim().trim_end_matches('/');
    if let Some(base) = s.strip_suffix("/api/events") {
        return format!("{base}/api/preview");
    }
    if let Some(base) = s.strip_suffix("/events") {
        return format!("{base}/preview");
    }
    format!("{s}/preview")
}

/// Sincronización del dispositivo: `/api/device/sync`.
pub fn sync_url(server: &str) -> String {
    let s = server.trim().trim_end_matches('/');
    if let Some(base) = s.strip_suffix("/api/events") {
        return format!("{base}/api/device/sync");
    }
    if let Some(base) = s.strip_suffix("/events") {
        return format!("{base}/device/sync");
    }
    format!("{s}/api/device/sync")
}

/// Configuración de la cámara: `/api/camera/config`.
pub fn config_url(server: &str) -> String {
    let s = server.trim().trim_end_matches('/');
    if let Some(base) = s.strip_suffix("/api/events") {
        return format!("{base}/api/camera/config");
    }
    if let Some(base) = s.strip_suffix("/events") {
        return format!("{base}/camera/config");
    }
    format!("{s}/api/camera/config")
}

/// Paquete del dashboard: totales de la cámara y solo los cruces nuevos.
/// Ya no reenvía la URL RTSP (`source`); incluye la versión de configuración.
pub fn packet_json(
    camera: &str,
    inside: u32,
    count_in: u32,
    count_out: u32,
    timestamp: &str,
    events: &[String],
    config_version: u64,
) -> String {
    let mut lista = String::from("[");
    for (i, ev) in events.iter().enumerate() {
        if i > 0 {
            lista.push(',');
        }
        lista.push_str(ev);
    }
    lista.push(']');
    format!(
        "{{\"camera\":\"{}\",\"inside_count\":{},\"count_in\":{},\"count_out\":{},\"occupancy\":{},\"timestamp\":\"{}\",\"config_version\":{},\"events\":{}}}",
        json_escape(camera),
        inside,
        count_in,
        count_out,
        inside,
        json_escape(timestamp),
        config_version,
        lista
    )
}

/// Configuración remota de la cámara (mismos campos que el dashboard).
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteConfig {
    pub config_version: u64,
    pub active_camera: String,
    pub available_cameras: Vec<String>,
    pub quality: String,
    pub detect: bool,
    pub sensitivity: u32,
    pub track: bool,
    pub night: bool,
    pub line_flip: bool,
    pub infer_every: u32,
    pub privacy: bool,
    pub event_batch_sec: u64,
    pub heartbeat_sec: u64,
    pub sync_poll_sec: u64,
    pub preview_fps: u64,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            config_version: 0,
            active_camera: String::new(),
            available_cameras: Vec::new(),
            quality: "480p".into(),
            detect: true,
            sensitivity: 85,
            track: true,
            night: false,
            line_flip: false,
            infer_every: 1,
            privacy: false,
            event_batch_sec: 3,
            heartbeat_sec: 60,
            sync_poll_sec: 5,
            preview_fps: 2,
        }
    }
}

/// Respuesta de `GET /api/device/sync`.
#[derive(Clone, Debug, Default)]
pub struct SyncResponse {
    pub preview_active: Option<bool>,
    pub preview_until_ms: Option<u64>,
    pub preview_fps: Option<u64>,
    pub config_version: Option<u64>,
    pub config: Option<RemoteConfig>,
}

/// Serializa la configuración local del escritorio para `POST /api/camera/config`.
pub fn config_json(cfg: &RemoteConfig, updated_by: &str, base_version: u64) -> String {
    let cams = cfg
        .available_cameras
        .iter()
        .map(|c| format!("\"{}\"", json_escape(c)))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"updated_by\":\"{}\",\"base_version\":{},\"active_camera\":\"{}\",\"available_cameras\":[{}],\"quality\":\"{}\",\"detect\":{},\"sensitivity\":{},\"track\":{},\"night\":{},\"line_flip\":{},\"infer_every\":{},\"privacy\":{},\"event_batch_sec\":{},\"heartbeat_sec\":{},\"sync_poll_sec\":{},\"preview_fps\":{}}}",
        json_escape(updated_by),
        base_version,
        json_escape(&cfg.active_camera),
        cams,
        json_escape(&cfg.quality),
        cfg.detect,
        cfg.sensitivity,
        cfg.track,
        cfg.night,
        cfg.line_flip,
        cfg.infer_every,
        cfg.privacy,
        cfg.event_batch_sec,
        cfg.heartbeat_sec,
        cfg.sync_poll_sec,
        cfg.preview_fps
    )
}

/// Aviso mínimo del escritorio para activar o detener la vista previa de 2 min.
pub fn preview_control_json(active: bool, base_version: u64) -> String {
    format!(
        "{{\"updated_by\":\"desktop\",\"base_version\":{},\"preview_active\":{}}}",
        base_version, active
    )
}

// ---------- JSON mínimo (sin dependencias) ----------

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(v) => v.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            Json::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            Json::Num(n) => Some(*n != 0.0),
            Json::Str(s) => match s.trim().to_lowercase().as_str() {
                "true" | "1" | "yes" | "on" | "si" | "sí" => Some(true),
                "false" | "0" | "no" | "off" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }
    fn as_str_vec(&self) -> Option<Vec<String>> {
        match self {
            Json::Arr(v) => Some(
                v.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect(),
            ),
            _ => None,
        }
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Self { s: s.as_bytes(), i: 0 }
    }
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }
    fn value(&mut self) -> Option<Json> {
        match self.peek()? {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => self.string().map(Json::Str),
            b't' => self.literal("true", Json::Bool(true)),
            b'f' => self.literal("false", Json::Bool(false)),
            b'n' => self.literal("null", Json::Null),
            _ => self.number(),
        }
    }
    fn literal(&mut self, word: &str, val: Json) -> Option<Json> {
        let w = word.as_bytes();
        if self.s.len() >= self.i + w.len() && &self.s[self.i..self.i + w.len()] == w {
            self.i += w.len();
            Some(val)
        } else {
            None
        }
    }
    fn number(&mut self) -> Option<Json> {
        self.ws();
        let start = self.i;
        while self.i < self.s.len()
            && matches!(
                self.s[self.i],
                b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
            )
        {
            self.i += 1;
        }
        if start == self.i {
            return None;
        }
        let txt = std::str::from_utf8(&self.s[start..self.i]).ok()?;
        txt.parse::<f64>().ok().map(Json::Num)
    }
    fn string(&mut self) -> Option<String> {
        if self.s.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        let mut out = String::new();
        while self.i < self.s.len() {
            let b = self.s[self.i];
            self.i += 1;
            match b {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = *self.s.get(self.i)?;
                    self.i += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(self.s.get(self.i..self.i + 4)?).ok()?;
                            self.i += 4;
                            let code = u32::from_str_radix(hex, 16).ok()?;
                            out.push(char::from_u32(code).unwrap_or('?'));
                        }
                        other => out.push(other as char),
                    }
                }
                other => out.push(other as char),
            }
        }
        None
    }
    fn array(&mut self) -> Option<Json> {
        self.i += 1; // [
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Some(Json::Arr(items));
        }
        loop {
            items.push(self.value()?);
            match self.peek()? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Some(Json::Arr(items));
                }
                _ => return None,
            }
        }
    }
    fn object(&mut self) -> Option<Json> {
        self.i += 1; // {
        let mut items = Vec::new();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Some(Json::Obj(items));
        }
        loop {
            self.ws();
            let key = self.string()?;
            if self.peek()? != b':' {
                return None;
            }
            self.i += 1;
            let val = self.value()?;
            items.push((key, val));
            match self.peek()? {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    return Some(Json::Obj(items));
                }
                _ => return None,
            }
        }
    }
}

fn parse_json(body: &str) -> Option<Json> {
    let mut p = Parser::new(body);
    p.value()
}

/// Busca un campo en `config`, `device`, `camera` o en la raíz.
fn find<'a>(root: &'a Json, nested: &[&'a Json], key: &str) -> Option<&'a Json> {
    for obj in nested {
        if let Some(v) = obj.get(key) {
            return Some(v);
        }
    }
    root.get(key)
}

fn nested_objects<'a>(root: &'a Json) -> Vec<&'a Json> {
    ["config", "device", "camera_config", "settings"]
        .iter()
        .filter_map(|k| root.get(k))
        .filter(|j| matches!(j, Json::Obj(_)))
        .collect()
}

/// Interpreta la configuración remota. Devuelve `None` si el JSON no trae
/// ningún campo de configuración.
pub fn parse_remote_config(body: &str) -> Option<RemoteConfig> {
    let root = parse_json(body)?;
    let nested = nested_objects(&root);
    let has_config = root.get("config").is_some()
        || root.get("active_camera").is_some()
        || root.get("available_cameras").is_some()
        || root.get("detect").is_some()
        || root.get("sensitivity").is_some()
        || root.get("quality").is_some();
    if !has_config {
        return None;
    }
    let mut cfg = RemoteConfig::default();
    if let Some(v) = find(&root, &nested, "config_version").and_then(|v| v.as_f64()) {
        cfg.config_version = v.max(0.0) as u64;
    } else if let Some(v) = find(&root, &nested, "v").and_then(|v| v.as_f64()) {
        cfg.config_version = v.max(0.0) as u64;
    }
    if let Some(s) = find(&root, &nested, "active_camera").and_then(|v| v.as_str()) {
        cfg.active_camera = s.to_string();
    }
    if let Some(list) = find(&root, &nested, "available_cameras").and_then(|v| v.as_str_vec()) {
        cfg.available_cameras = list;
    }
    if let Some(q) = find(&root, &nested, "quality").and_then(|v| v.as_str()) {
        let q = q.trim().to_lowercase();
        if matches!(q.as_str(), "480p" | "720p" | "1080p") {
            cfg.quality = q;
        }
    }
    if let Some(b) = find(&root, &nested, "detect").and_then(|v| v.as_bool()) {
        cfg.detect = b;
    }
    if let Some(n) = find(&root, &nested, "sensitivity").and_then(|v| v.as_f64()) {
        let v = if n <= 1.0 { n * 100.0 } else { n };
        cfg.sensitivity = v.round().clamp(0.0, 100.0) as u32;
    }
    if let Some(b) = find(&root, &nested, "track").and_then(|v| v.as_bool()) {
        cfg.track = b;
    }
    if let Some(b) = find(&root, &nested, "night").and_then(|v| v.as_bool()) {
        cfg.night = b;
    }
    if let Some(b) = find(&root, &nested, "line_flip").and_then(|v| v.as_bool()) {
        cfg.line_flip = b;
    }
    if let Some(n) = find(&root, &nested, "infer_every").and_then(|v| v.as_f64()) {
        cfg.infer_every = (n.round() as i64).clamp(1, 10) as u32;
    }
    if let Some(b) = find(&root, &nested, "privacy").and_then(|v| v.as_bool()) {
        cfg.privacy = b;
    }
    if let Some(n) = find(&root, &nested, "event_batch_sec").and_then(|v| v.as_f64()) {
        cfg.event_batch_sec = (n.round() as i64).clamp(1, 60) as u64;
    }
    if let Some(n) = find(&root, &nested, "heartbeat_sec").and_then(|v| v.as_f64()) {
        cfg.heartbeat_sec = (n.round() as i64).clamp(5, 600) as u64;
    }
    if let Some(n) = find(&root, &nested, "sync_poll_sec").and_then(|v| v.as_f64()) {
        cfg.sync_poll_sec = (n.round() as i64).clamp(2, 60) as u64;
    }
    if let Some(n) = find(&root, &nested, "preview_fps").and_then(|v| v.as_f64()) {
        cfg.preview_fps = (n.round() as i64).clamp(1, 10) as u64;
    }
    Some(cfg)
}

/// Interpreta la respuesta de `GET /api/device/sync`.
pub fn parse_sync(body: &str) -> Option<SyncResponse> {
    let root = parse_json(body)?;
    let mut nested = nested_objects(&root);
    if let Some(sync) = root.get("sync").filter(|j| matches!(j, Json::Obj(_))) {
        nested.push(sync);
    }
    if let Some(state) = root.get("state").filter(|j| matches!(j, Json::Obj(_))) {
        nested.push(state);
    }
    let preview_obj = root.get("preview").filter(|j| matches!(j, Json::Obj(_)));
    let preview_active = find(&root, &nested, "preview_active")
        .and_then(|v| v.as_bool())
        .or_else(|| preview_obj.and_then(|p| p.get("active")).and_then(|v| v.as_bool()));
    let preview_until_ms = find(&root, &nested, "preview_until_ms")
        .and_then(|v| v.as_f64())
        .map(|v| v.max(0.0) as u64)
        .or_else(|| {
            find(&root, &nested, "preview_until")
                .and_then(|v| v.as_f64())
                .map(|v| {
                    let v = v.max(0.0);
                    if v > 100_000_000_000.0 {
                        v as u64
                    } else {
                        (v * 1000.0) as u64
                    }
                })
        })
        .or_else(|| {
            preview_obj
                .and_then(|p| p.get("until_ms"))
                .and_then(|v| v.as_f64())
                .map(|v| v.max(0.0) as u64)
        });
    let preview_fps = find(&root, &nested, "preview_fps").and_then(|v| v.as_f64()).map(|v| v.clamp(1.0, 10.0) as u64);
    let config_version = find(&root, &nested, "config_version")
        .and_then(|v| v.as_f64())
        .map(|v| v.max(0.0) as u64);
    let config = parse_remote_config(body);
    Some(SyncResponse {
        preview_active,
        preview_until_ms,
        preview_fps,
        config_version,
        config,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arma_el_paquete() {
        let eventos = vec![
            "{\"event_type\":\"in\",\"track_id\":3}".to_string(),
            "{\"event_type\":\"out\",\"track_id\":4}".to_string(),
        ];
        let json = packet_json(
            "Cámara \"patio\"",
            5,
            7,
            2,
            "2026-12-13T16:00:00",
            &eventos,
            9,
        );
        assert!(json.contains("\"camera\":\"Cámara \\\"patio\\\"\""));
        assert!(json.contains("\"inside_count\":5"));
        assert!(json.contains("\"count_in\":7"));
        assert!(json.contains("\"count_out\":2"));
        assert!(json.contains("\"config_version\":9"));
        assert!(!json.contains("\"source\""));
        assert!(json.contains("\"events\":[{\"event_type\":\"in\",\"track_id\":3},{\"event_type\":\"out\",\"track_id\":4}]"));
    }

    #[test]
    fn rutas_del_dashboard() {
        assert_eq!(preview_url("https://x.vercel.app/api/events"), "https://x.vercel.app/api/preview");
        assert_eq!(preview_url("https://x.vercel.app/events/"), "https://x.vercel.app/preview");
        assert_eq!(preview_url("http://127.0.0.1:8080"), "http://127.0.0.1:8080/preview");
        assert_eq!(sync_url("https://x.vercel.app/api/events"), "https://x.vercel.app/api/device/sync");
        assert_eq!(sync_url("https://x.vercel.app/events/"), "https://x.vercel.app/device/sync");
        assert_eq!(config_url("https://x.vercel.app/api/events"), "https://x.vercel.app/api/camera/config");
        assert_eq!(config_url("https://x.vercel.app/events/"), "https://x.vercel.app/camera/config");
    }

    #[test]
    fn parsea_config_remota() {
        let body = r#"{"ok":true,"config":{"config_version":4,"active_camera":"Patio","available_cameras":["Patio","Frente"],"quality":"720p","detect":false,"sensitivity":62,"track":true,"night":true,"line_flip":true,"infer_every":2,"privacy":false,"event_batch_sec":5,"heartbeat_sec":30,"sync_poll_sec":10,"preview_fps":3}}"#;
        let cfg = parse_remote_config(body).unwrap();
        assert_eq!(cfg.config_version, 4);
        assert_eq!(cfg.active_camera, "Patio");
        assert_eq!(cfg.available_cameras, vec!["Patio", "Frente"]);
        assert_eq!(cfg.quality, "720p");
        assert!(!cfg.detect);
        assert_eq!(cfg.sensitivity, 62);
        assert!(cfg.track && cfg.night && cfg.line_flip);
        assert_eq!(cfg.infer_every, 2);
        assert!(!cfg.privacy);
        assert_eq!(cfg.event_batch_sec, 5);
        assert_eq!(cfg.heartbeat_sec, 30);
        assert_eq!(cfg.sync_poll_sec, 10);
        assert_eq!(cfg.preview_fps, 3);
    }

    #[test]
    fn parsea_sync_y_serializa_config() {
        let body = r#"{"preview_active":true,"preview_until_ms":1700000000000,"preview_fps":2,"config_version":7,"config":{"quality":"480p","sensitivity":0.75}}"#;
        let s = parse_sync(body).unwrap();
        assert_eq!(s.preview_active, Some(true));
        assert_eq!(s.preview_until_ms, Some(1700000000000));
        assert_eq!(s.preview_fps, Some(2));
        assert_eq!(s.config_version, Some(7));
        let cfg = s.config.unwrap();
        assert_eq!(cfg.sensitivity, 75);
        assert_eq!(cfg.quality, "480p");

        let json = config_json(&cfg, "desktop", 7);
        assert!(json.contains("\"updated_by\":\"desktop\""));
        assert!(json.contains("\"base_version\":7"));
        assert!(json.contains("\"quality\":\"480p\""));
        assert!(json.contains("\"sensitivity\":75"));
    }
}
