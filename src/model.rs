//! Búsqueda y descripción de modelos YOLO exportados a OpenVINO.
//!
//! - Lee `metadata.yaml` (lo deja Ultralytics al exportar) para saber el
//!   tamaño de entrada y los nombres de las clases. Así un modelo propio
//!   (cascos, vehículos, etc.) funciona sin tocar el código.
//! - Prefiere YOLO26 y cae a YOLO11 si no está.
//! - Detecta el formato de salida: YOLO26 es "end-to-end" ([1, N, 6] ya sin
//!   NMS) y YOLO11 entrega [1, 4+clases, anclas] y necesita NMS.

use std::path::{Path, PathBuf};

use crate::{decode_with, Det, Map, CLASES};

/// Un modelo listo para abrir.
#[derive(Clone, Debug)]
pub struct ModelInfo {
    pub xml: PathBuf,
    pub bin: PathBuf,
    /// Lado de la entrada cuadrada (320, 480, 640...).
    pub imgsz: usize,
    /// Nombres de las clases, en el orden del modelo.
    pub names: Vec<String>,
    /// Nombre corto para mostrar (por ejemplo "yolo26n 320 int8").
    pub label: String,
}

impl ModelInfo {
    /// Lee un modelo a partir de su `.xml`. El `.bin` debe estar al lado.
    pub fn from_xml(xml: &Path) -> Option<ModelInfo> {
        if !xml.is_file() {
            return None;
        }
        let bin = xml.with_extension("bin");
        if !bin.is_file() {
            return None;
        }
        let dir = xml.parent().unwrap_or(Path::new("."));
        let meta = std::fs::read_to_string(dir.join("metadata.yaml")).unwrap_or_default();
        let (imgsz_meta, names) = parse_metadata(&meta);
        let carpeta = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let imgsz = imgsz_meta.or_else(|| imgsz_from_name(&carpeta)).unwrap_or(320);
        let names = if names.is_empty() {
            CLASES.iter().map(|s| s.to_string()).collect()
        } else {
            names
        };
        let label = carpeta
            .trim_end_matches("_openvino_model")
            .replace('_', " ");
        Some(ModelInfo { xml: xml.to_path_buf(), bin, imgsz, names, label })
    }

    /// Familia del modelo según el nombre de la carpeta (para ordenar).
    fn rank(&self) -> u8 {
        let l = self.label.to_ascii_lowercase();
        if l.starts_with("yolo26") {
            0
        } else if l.starts_with("yolo11") {
            1
        } else {
            2
        }
    }

    pub fn class_name(&self, class: usize) -> &str {
        self.names.get(class).map(|s| s.as_str()).unwrap_or("objeto")
    }
}

/// Lee `imgsz` y `names` de un `metadata.yaml` de Ultralytics, sin depender de
/// una biblioteca de YAML (el formato que escribe Ultralytics es fijo y simple).
pub fn parse_metadata(text: &str) -> (Option<usize>, Vec<String>) {
    let mut imgsz = None;
    let mut names: Vec<(usize, String)> = Vec::new();
    let mut seccion = "";
    for raw in text.lines() {
        let indentada = raw.starts_with(' ') || raw.starts_with('\t');
        let linea = raw.trim();
        if linea.is_empty() || linea.starts_with('#') {
            continue;
        }
        if !indentada && !linea.starts_with('-') {
            seccion = "";
            if let Some(rest) = linea.strip_prefix("imgsz:") {
                let rest = rest.trim();
                if rest.is_empty() {
                    seccion = "imgsz";
                } else {
                    // imgsz: [320, 320] o imgsz: 320
                    imgsz = rest
                        .trim_matches(|c| c == '[' || c == ']')
                        .split(',')
                        .next()
                        .and_then(|v| v.trim().parse().ok());
                }
            } else if linea == "names:" {
                seccion = "names";
            }
            continue;
        }
        match seccion {
            "imgsz" => {
                if imgsz.is_none() {
                    imgsz = linea.trim_start_matches('-').trim().parse().ok();
                }
            }
            "names" => {
                if let Some((k, v)) = linea.split_once(':') {
                    if let Ok(i) = k.trim().parse::<usize>() {
                        let v = v.trim().trim_matches(|c| c == '\'' || c == '"').to_string();
                        names.push((i, v));
                    }
                }
            }
            _ => {}
        }
    }
    names.sort_by_key(|(i, _)| *i);
    (imgsz, names.into_iter().map(|(_, n)| n).collect())
}

fn imgsz_from_name(name: &str) -> Option<usize> {
    [640usize, 480, 416, 384, 320, 256]
        .into_iter()
        .find(|s| name.contains(&format!("_{s}")))
}

/// Junta todos los modelos OpenVINO que hay en `<base>/models/*/`.
pub fn scan(bases: &[PathBuf]) -> Vec<ModelInfo> {
    let mut out: Vec<ModelInfo> = Vec::new();
    for base in bases {
        let Ok(rd) = std::fs::read_dir(base.join("models")) else { continue };
        for dir in rd.flatten() {
            let p = dir.path();
            if !p.is_dir() {
                continue;
            }
            let Ok(files) = std::fs::read_dir(&p) else { continue };
            for f in files.flatten() {
                let fp = f.path();
                if fp.extension().map(|e| e.eq_ignore_ascii_case("xml")).unwrap_or(false) {
                    if let Some(m) = ModelInfo::from_xml(&fp) {
                        if !out.iter().any(|o| o.xml == m.xml) {
                            out.push(m);
                        }
                    }
                }
            }
        }
    }
    out
}

/// Elige el modelo: el indicado por el usuario si existe; si no, el mejor de
/// `models/` (YOLO26 antes que YOLO11) con el tamaño más cercano al pedido.
pub fn pick(bases: &[PathBuf], custom: Option<&str>, imgsz: usize) -> Option<ModelInfo> {
    if let Some(c) = custom.map(str::trim).filter(|c| !c.is_empty()) {
        let p = PathBuf::from(c);
        let candidatos: Vec<PathBuf> = if p.is_absolute() {
            vec![p]
        } else {
            bases.iter().map(|b| b.join(&p)).collect()
        };
        for c in candidatos {
            // Acepta el .xml o la carpeta del modelo.
            let xml = if c.is_dir() { first_xml(&c) } else { Some(c) };
            if let Some(m) = xml.and_then(|x| ModelInfo::from_xml(&x)) {
                return Some(m);
            }
        }
    }
    let mut todos = scan(bases);
    todos.sort_by_key(|m| (m.rank(), m.imgsz.abs_diff(imgsz), m.imgsz));
    todos.into_iter().next()
}

fn first_xml(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| {
        p.extension().map(|e| e.eq_ignore_ascii_case("xml")).unwrap_or(false)
    })
}

/// Cómo viene la salida del modelo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputKind {
    /// YOLO26 end-to-end: [1, N, 6] = x1, y1, x2, y2, puntaje, clase. Sin NMS.
    EndToEnd { rows: usize },
    /// YOLO11/v8: [1, 4+clases, anclas]. Necesita NMS.
    Raw { rows: usize, cols: usize },
}

impl OutputKind {
    pub fn from_dims(dims: &[i64]) -> Option<OutputKind> {
        if dims.len() < 3 {
            return None;
        }
        let a = dims[dims.len() - 2].max(0) as usize;
        let b = dims[dims.len() - 1].max(0) as usize;
        if b == 6 && a > 0 {
            Some(OutputKind::EndToEnd { rows: a })
        } else if a > 4 && b > 0 {
            Some(OutputKind::Raw { rows: a, cols: b })
        } else {
            None
        }
    }

    pub fn len(&self) -> usize {
        match *self {
            OutputKind::EndToEnd { rows } => rows * 6,
            OutputKind::Raw { rows, cols } => rows * cols,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Decodifica la salida del modelo, cualquiera sea su formato.
/// `out` debe tener al menos `kind.len()` valores.
pub fn decode_output(out: &[f32], kind: OutputKind, map: Map, conf: f32) -> Vec<Det> {
    match kind {
        OutputKind::Raw { rows, cols } => decode_with(out, rows, cols, map, conf),
        OutputKind::EndToEnd { rows } => decode_end2end(out, rows, map, conf),
    }
}

/// YOLO26: cada fila ya es una detección final (el modelo no repite cajas).
pub fn decode_end2end(out: &[f32], rows: usize, map: Map, conf: f32) -> Vec<Det> {
    let mut dets = Vec::with_capacity(16);
    for r in out.chunks_exact(6).take(rows) {
        let score = r[4];
        if !(score >= conf) {
            continue;
        }
        let x1 = (r[0] - map.ox) * map.sx;
        let y1 = (r[1] - map.oy) * map.sy;
        let x2 = (r[2] - map.ox) * map.sx;
        let y2 = (r[3] - map.oy) * map.sy;
        if x2 <= x1 || y2 <= y1 {
            continue;
        }
        let class = if r[5].is_finite() && r[5] >= 0.0 { r[5].round() as usize } else { 0 };
        dets.push(Det { x1, y1, x2, y2, score, class });
    }
    dets.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    dets.truncate(100);
    dets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lee_metadata_de_ultralytics() {
        let txt = "description: Ultralytics YOLO26n model\nstride: 32\nimgsz:\n- 480\n- 480\nnames:\n  0: person\n  1: bicycle\n  2: 'hard hat'\nargs:\n  batch: 1\n";
        let (sz, names) = parse_metadata(txt);
        assert_eq!(sz, Some(480));
        assert_eq!(names, vec!["person", "bicycle", "hard hat"]);
        let (sz, _) = parse_metadata("imgsz: [320, 320]\n");
        assert_eq!(sz, Some(320));
    }

    #[test]
    fn reconoce_el_formato_de_salida() {
        assert_eq!(OutputKind::from_dims(&[1, 300, 6]), Some(OutputKind::EndToEnd { rows: 300 }));
        assert_eq!(OutputKind::from_dims(&[1, 84, 2100]), Some(OutputKind::Raw { rows: 84, cols: 2100 }));
        // Modelo propio de 2 clases en formato viejo: 6 filas, no se confunde.
        assert_eq!(OutputKind::from_dims(&[1, 6, 2100]), Some(OutputKind::Raw { rows: 6, cols: 2100 }));
    }

    #[test]
    fn decodifica_end2end() {
        let out = [
            10.0, 20.0, 110.0, 220.0, 0.9, 0.0, // persona
            0.0, 0.0, 5.0, 5.0, 0.1, 2.0, // bajo el umbral
            50.0, 50.0, 40.0, 60.0, 0.8, 1.0, // caja inválida
        ];
        let map = Map::squeeze(640, 640, 320);
        let d = decode_end2end(&out, 3, map, 0.25);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].class, 0);
        assert!((d[0].x2 - 220.0).abs() < 1e-3);
        assert!((d[0].y2 - 440.0).abs() < 1e-3);
    }
}
