//! Archivos de la app: dónde se guardan, cuánto ocupan y cuándo se borran.
//!
//! - **Carpeta de datos**: junto al programa si se puede escribir (modo
//!   portátil); si no (por ejemplo en `Program Files`), en
//!   `%LOCALAPPDATA%\VigiaCCTV`. Nunca en `%TEMP%`.
//! - **Temporal propio** (`<datos>/tmp`): ffmpeg, ffprobe y yt-dlp reciben
//!   `TEMP`/`TMP` apuntando acá. yt-dlp.exe es un PyInstaller que descomprime
//!   ~40 MB en `_MEIxxxx` en cada uso y, si se lo corta, no los borra. Como la
//!   carpeta es solo nuestra, se vacía entera al arrancar y se barre cada hora.
//! - **Log rotativo**: `cctv.log` hasta 2 MB, con una copia `cctv.log.1`.
//! - **Retención**: capturas (y a futuro clips y exportaciones) se borran por
//!   antigüedad y por tope de tamaño total, en un hilo que duerme casi siempre.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

/// Nombre de la carpeta en `%LOCALAPPDATA%` cuando no se puede escribir junto al programa.
pub const APP_DIR: &str = "VigiaCCTV";
/// Tamaño máximo del log antes de rotarlo.
pub const LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".escritura_ok");
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Carpeta donde la app guarda log, temporales, capturas y clips.
pub fn data_dir() -> &'static Path {
    DATA_DIR.get_or_init(|| {
        let junto = exe_dir();
        // Si el programa corre desde %TEMP% (abierto dentro del zip), no se
        // escribe ahí: Windows borra o acumula esa carpeta.
        if !running_from_temp() && writable(&junto) {
            return junto;
        }
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let d = base.join(APP_DIR);
        let _ = std::fs::create_dir_all(&d);
        d
    })
}

/// Carpeta temporal propia de la app (la crea si falta).
pub fn tmp_dir() -> PathBuf {
    let d = data_dir().join("tmp");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Vacía el temporal propio. Se llama al arrancar: lo que quedó es de una
/// sesión anterior (cortes, cierres forzados). Devuelve los bytes liberados.
pub fn purge_tmp() -> u64 {
    let d = tmp_dir();
    let mut liberado = 0;
    if let Ok(rd) = std::fs::read_dir(&d) {
        for e in rd.flatten() {
            liberado += remove_any(&e.path());
        }
    }
    liberado
}

/// Barre en el temporal propio lo que tenga más de `edad` (no toca lo que
/// está en uso: Windows no deja borrar archivos abiertos).
pub fn sweep_tmp(edad: Duration) -> u64 {
    let d = tmp_dir();
    let mut liberado = 0;
    let ahora = SystemTime::now();
    if let Ok(rd) = std::fs::read_dir(&d) {
        for e in rd.flatten() {
            let viejo = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| ahora.duration_since(t).ok())
                .map(|age| age >= edad)
                .unwrap_or(false);
            if viejo {
                liberado += remove_any(&e.path());
            }
        }
    }
    liberado
}

fn remove_any(p: &Path) -> u64 {
    let size = dir_size(p);
    let r = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
    if r.is_ok() {
        size
    } else {
        0
    }
}

fn dir_size(p: &Path) -> u64 {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => std::fs::read_dir(p)
            .map(|rd| rd.flatten().map(|e| dir_size(&e.path())).sum())
            .unwrap_or(0),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}

/// Hace que un proceso hijo use el temporal propio en vez de `%TEMP%`.
pub fn child_env(c: &mut Command) {
    let d = tmp_dir();
    c.env("TEMP", &d).env("TMP", &d).env("TMPDIR", &d);
}

/// El programa corre desde la carpeta temporal: casi siempre porque se abrió
/// el `.exe` dentro del zip sin descomprimirlo. Windows copia todo el paquete a
/// `%TEMP%` en cada apertura y no lo borra.
pub fn running_from_temp() -> bool {
    let norm = |p: PathBuf| -> String {
        std::fs::canonicalize(&p)
            .unwrap_or(p)
            .to_string_lossy()
            .to_lowercase()
            .trim_start_matches(r"\\?\")
            .to_string()
    };
    let exe = norm(exe_dir());
    let tmp = norm(std::env::temp_dir());
    !tmp.is_empty() && exe.starts_with(&tmp)
}

/// Agrega una línea al log y lo rota si pasa de `max`.
pub fn append_log(path: &Path, linea: &str, max: u64) {
    use std::io::Write as _;
    if let Ok(m) = std::fs::metadata(path) {
        if m.len() >= max {
            let viejo = path.with_extension("log.1");
            let _ = std::fs::remove_file(&viejo);
            let _ = std::fs::rename(path, &viejo);
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(linea.as_bytes());
    }
}

/// Ruta del log principal.
pub fn log_path(nombre: &str) -> PathBuf {
    data_dir().join(nombre)
}

/// Reglas de limpieza de una carpeta de salida (capturas, clips, exportaciones).
#[derive(Clone, Debug)]
pub struct Retention {
    pub dirs: Vec<PathBuf>,
    /// Días que se guardan los archivos (0 = sin límite de edad).
    pub max_age_days: u32,
    /// Tope de tamaño total en MB entre todas las carpetas (0 = sin tope).
    pub max_total_mb: u64,
}

/// Resultado de una pasada de limpieza.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sweep {
    pub files: usize,
    pub bytes: u64,
}

impl Retention {
    /// Borra lo vencido y, si todavía se pasa del tope, lo más viejo primero.
    pub fn enforce(&self) -> Sweep {
        self.enforce_at(SystemTime::now())
    }

    pub fn enforce_at(&self, ahora: SystemTime) -> Sweep {
        let mut res = Sweep::default();
        let mut archivos: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        for d in &self.dirs {
            collect_files(d, 2, &mut archivos);
        }
        let limite_edad = Duration::from_secs(self.max_age_days as u64 * 86_400);
        archivos.retain(|(t, len, p)| {
            let vencido = self.max_age_days > 0
                && ahora.duration_since(*t).map(|a| a > limite_edad).unwrap_or(false);
            if vencido && std::fs::remove_file(p).is_ok() {
                res.files += 1;
                res.bytes += len;
                return false;
            }
            true
        });
        if self.max_total_mb > 0 {
            let tope = self.max_total_mb * 1024 * 1024;
            let mut total: u64 = archivos.iter().map(|(_, l, _)| *l).sum();
            archivos.sort_by_key(|(t, _, _)| *t);
            for (_, len, p) in &archivos {
                if total <= tope {
                    break;
                }
                if std::fs::remove_file(p).is_ok() {
                    total = total.saturating_sub(*len);
                    res.files += 1;
                    res.bytes += len;
                }
            }
        }
        res
    }
}

fn collect_files(dir: &Path, depth: u32, out: &mut Vec<(SystemTime, u64, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            if depth > 0 {
                collect_files(&e.path(), depth - 1, out);
                // Borra carpetas de día que quedaron vacías.
                let _ = std::fs::remove_dir(e.path());
            }
        } else if m.is_file() {
            let t = m.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            out.push((t, m.len(), e.path()));
        }
    }
}

/// Hilo de mantenimiento: limpia al arrancar y después cada `cada`.
/// `log` recibe un resumen cuando se borra algo.
pub fn spawn_housekeeping<F>(ret: Retention, cada: Duration, log: F)
where
    F: Fn(String) + Send + 'static,
{
    std::thread::Builder::new()
        .name("limpieza".into())
        .spawn(move || loop {
            let s = ret.enforce();
            let t = sweep_tmp(Duration::from_secs(6 * 3600));
            if s.files > 0 || t > 0 {
                log(format!(
                    "limpieza: borré {} archivo(s) vencidos ({:.1} MB) y {:.1} MB de temporales",
                    s.files,
                    s.bytes as f64 / 1_048_576.0,
                    t as f64 / 1_048_576.0
                ));
            }
            std::thread::sleep(cada);
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn carpeta(nombre: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cctv_test_{nombre}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn rota_el_log() {
        let d = carpeta("log");
        let p = d.join("cctv.log");
        for _ in 0..50 {
            append_log(&p, "0123456789\n", 100);
        }
        assert!(std::fs::metadata(&p).unwrap().len() <= 100 + 11);
        assert!(p.with_extension("log.1").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn respeta_el_tope_de_tamano() {
        let d = carpeta("tope");
        for i in 0..10 {
            std::fs::write(d.join(format!("c{i}.jpg")), vec![0u8; 300 * 1024]).unwrap();
            std::thread::sleep(Duration::from_millis(15));
        }
        let r = Retention { dirs: vec![d.clone()], max_age_days: 0, max_total_mb: 1 };
        let s = r.enforce();
        assert!(s.files >= 6, "borró {}", s.files);
        let quedan: u64 = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.metadata().unwrap().len()).sum();
        assert!(quedan <= 1024 * 1024);
        // Quedan los más nuevos.
        assert!(d.join("c9.jpg").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn borra_lo_vencido() {
        let d = carpeta("edad");
        std::fs::write(d.join("a.jpg"), b"x").unwrap();
        let r = Retention { dirs: vec![d.clone()], max_age_days: 1, max_total_mb: 0 };
        // Hoy no vence; en 3 días sí.
        assert_eq!(r.enforce().files, 0);
        let futuro = SystemTime::now() + Duration::from_secs(3 * 86_400);
        assert_eq!(r.enforce_at(futuro).files, 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
