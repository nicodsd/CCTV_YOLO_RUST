//! Seguimiento de objetos con ID estable, conteo por línea A→B ligado al ID
//! y dibujo de la línea y de los IDs sobre el cuadro.
//!
//! Reglas del conteo:
//! - Cada ID cuenta como máximo **una entrada y una salida**. Si una persona
//!   entra, sale y vuelve a entrar sin perderse de vista, no suma otra entrada.
//! - Hay una banda de histéresis alrededor de la línea: quedarse parado encima
//!   de ella (o el temblor de la caja) no cuenta nada.
//! - Memoria liviana: si un ID se pierde *dentro* del cuadro (alguien lo tapa,
//!   el detector falla unos cuadros) se guarda su última posición, velocidad y
//!   estado de conteo. Si reaparece cerca, recupera el mismo ID y no vuelve a
//!   contar. Si se pierde tocando el *borde* del cuadro, se considera que salió
//!   de la cámara: al volver es una visita nueva y cuenta otra vez.
//!
//! Costo: O(tracks × detecciones) con listas chicas y memoria acotada
//! (`MEMORY_CAP`). No hay Kalman ni ReID por apariencia: no suma CPU.

use std::collections::VecDeque;

use crate::Det;

/// Máximo de IDs perdidos que se recuerdan.
pub const MEMORY_CAP: usize = 64;

/// Un objeto seguido entre cuadros.
#[derive(Clone, Debug)]
pub struct Track {
    pub id: u64,
    pub det: Det,
    pub cx: f32,
    pub cy: f32,
    /// Velocidad suavizada, en píxeles por segundo.
    pub vx: f32,
    pub vy: f32,
    /// Momento (s) del último cuadro en que se vio.
    pub last_t: f64,
    /// Cuántas veces se asoció a una detección.
    pub hits: u32,
    /// Cuántas actualizaciones seguidas quedó sin detección.
    pub missed: u32,
    /// Lado confirmado de la línea: -1, +1, o 0 si todavía no se sabe.
    side: i8,
    /// Ya contó un cruce hacia el lado positivo / negativo.
    counted_pos: bool,
    counted_neg: bool,
}

impl Track {
    fn new(id: u64, d: Det, now: f64) -> Track {
        let (cx, cy) = center(&d);
        Track {
            id,
            det: d,
            cx,
            cy,
            vx: 0.0,
            vy: 0.0,
            last_t: now,
            hits: 1,
            missed: 0,
            side: 0,
            counted_pos: false,
            counted_neg: false,
        }
    }

    /// Posición esperada en `now`, sin extrapolar más de `max_s` segundos.
    fn predict(&self, now: f64, max_s: f64) -> (f32, f32) {
        let dt = (now - self.last_t).clamp(0.0, max_s) as f32;
        (self.cx + self.vx * dt, self.cy + self.vy * dt)
    }

    fn absorb(&mut self, d: Det, now: f64) {
        let (cx, cy) = center(&d);
        let dt = (now - self.last_t) as f32;
        if dt > 1e-3 {
            let (ivx, ivy) = ((cx - self.cx) / dt, (cy - self.cy) / dt);
            // Suavizado: una caja que tiembla no se lleva la predicción.
            self.vx = 0.6 * self.vx + 0.4 * ivx;
            self.vy = 0.6 * self.vy + 0.4 * ivy;
        }
        self.cx = cx;
        self.cy = cy;
        self.det = d;
        self.last_t = now;
        self.hits += 1;
        self.missed = 0;
    }

    fn reset_count(&mut self) {
        self.side = 0;
        self.counted_pos = false;
        self.counted_neg = false;
    }
}

/// Un cruce confirmado de la línea.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crossing {
    pub id: u64,
    /// +1: del lado negativo al positivo; -1: al revés.
    pub dir: i8,
    pub class: usize,
    pub score: f32,
}

/// Asocia detecciones a IDs y lleva el conteo por línea.
pub struct Tracker {
    pub tracks: Vec<Track>,
    /// IDs perdidos dentro del cuadro, del más viejo al más nuevo.
    memory: VecDeque<Track>,
    next_id: u64,
    /// Distancia base (px) para seguir a un objeto entre dos inferencias.
    pub max_dist: f32,
    /// Segundos que un track sigue activo (predicho) sin detección.
    pub coast_s: f64,
    /// Segundos que se recuerda un ID perdido dentro del cuadro.
    pub memory_s: f64,
    frame_w: f32,
    frame_h: f32,
    /// Línea A→B en píxeles.
    line: Option<(f32, f32, f32, f32)>,
}

impl Default for Tracker {
    fn default() -> Self {
        Tracker::new()
    }
}

impl Tracker {
    pub fn new() -> Tracker {
        Tracker {
            tracks: Vec::new(),
            memory: VecDeque::with_capacity(MEMORY_CAP),
            next_id: 1,
            max_dist: 140.0,
            coast_s: 1.0,
            memory_s: 10.0,
            frame_w: 0.0,
            frame_h: 0.0,
            line: None,
        }
    }

    /// Igual que `new`, pero ajusta la distancia de reenganche al tamaño del cuadro.
    /// Un cuadro de 1080 píxeles necesita más margen que uno de 480.
    pub fn for_frame(w: usize, h: usize) -> Tracker {
        let mut t = Tracker::new();
        t.max_dist = (w.max(h) as f32 * 0.15).clamp(60.0, 400.0);
        t.frame_w = w as f32;
        t.frame_h = h as f32;
        t
    }

    /// Cambia el tamaño del cuadro (por ejemplo, al reconectar) sin perder los IDs.
    pub fn resize(&mut self, w: usize, h: usize) {
        self.max_dist = (w.max(h) as f32 * 0.15).clamp(60.0, 400.0);
        self.frame_w = w as f32;
        self.frame_h = h as f32;
    }

    pub fn clear(&mut self) {
        self.tracks.clear();
        self.memory.clear();
    }

    /// IDs perdidos que todavía se recuerdan.
    pub fn memory_len(&self) -> usize {
        self.memory.len()
    }

    /// Nueva línea (en píxeles) o `None`. Si cambia, el conteo por ID arranca de cero.
    pub fn set_line(&mut self, line: Option<(f32, f32, f32, f32)>) {
        if self.line != line {
            self.line = line;
            self.reset_counts();
        }
    }

    /// Olvida qué IDs ya contaron (por ejemplo, al invertir la línea).
    pub fn reset_counts(&mut self) {
        for t in self.tracks.iter_mut().chain(self.memory.iter_mut()) {
            t.reset_count();
        }
    }

    /// Actualiza los IDs con las detecciones de una inferencia.
    /// `now` son segundos de un reloj que solo avanza.
    /// Devuelve (id, detección) de los objetos vistos ahora.
    pub fn update(&mut self, dets: &[Det], now: f64) -> Vec<(u64, Det)> {
        self.associate(dets, now);
        self.tracks
            .iter()
            .filter(|t| t.missed == 0)
            .map(|t| (t.id, t.det))
            .collect()
    }

    /// Igual que `update`, y además devuelve los cruces de la línea que se
    /// confirmaron en esta actualización (como mucho uno por dirección y por ID).
    pub fn update_count(&mut self, dets: &[Det], now: f64) -> (Vec<(u64, Det)>, Vec<Crossing>) {
        let vistos = self.update(dets, now);
        let cruces = self.count();
        (vistos, cruces)
    }

    fn associate(&mut self, dets: &[Det], now: f64) {
        // 1) Pares posibles (track, detección) con su costo.
        let mut pares: Vec<(f32, usize, usize)> = Vec::new();
        for (ti, t) in self.tracks.iter().enumerate() {
            let (px, py) = t.predict(now, self.coast_s);
            // El margen crece un poco si el track viene perdiendo cuadros.
            let gate = self.max_dist * (1.0 + 0.5 * t.missed.min(2) as f32);
            for (di, d) in dets.iter().enumerate() {
                if d.class != t.det.class {
                    continue;
                }
                let (cx, cy) = center(d);
                // La menor distancia entre la posición predicha y la última vista:
                // así una media vuelta no rompe el seguimiento.
                let dist = hypot(cx - px, cy - py).min(hypot(cx - t.cx, cy - t.cy));
                if dist >= gate {
                    continue;
                }
                let cost = dist / gate - 0.5 * crate::iou(d, &t.det);
                pares.push((cost, ti, di));
            }
        }
        // 2) Asignación global: primero los pares más baratos.
        pares.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut track_ok = vec![false; self.tracks.len()];
        let mut det_ok = vec![false; dets.len()];
        for (_, ti, di) in pares {
            if track_ok[ti] || det_ok[di] {
                continue;
            }
            track_ok[ti] = true;
            det_ok[di] = true;
            self.tracks[ti].absorb(dets[di], now);
        }
        // 3) Tracks sin detección: se predicen un rato; después van a la memoria
        //    (si se perdieron adentro) o se olvidan (si salieron por el borde).
        let mut i = 0;
        while i < self.tracks.len() {
            if !track_ok[i] {
                self.tracks[i].missed += 1;
                if now - self.tracks[i].last_t > self.coast_s {
                    let t = self.tracks.swap_remove(i);
                    track_ok.swap_remove(i);
                    if !self.near_edge(&t.det) {
                        if self.memory.len() >= MEMORY_CAP {
                            self.memory.pop_front();
                        }
                        self.memory.push_back(t);
                    }
                    continue;
                }
            }
            i += 1;
        }
        let memory_s = self.memory_s;
        self.memory.retain(|t| now - t.last_t <= memory_s);
        // 4) Detecciones nuevas: primero se busca un ID perdido cerca; si no, ID nuevo.
        for (di, d) in dets.iter().enumerate() {
            if det_ok[di] {
                continue;
            }
            match self.revive(d, now) {
                Some(mut t) => {
                    let (cx, cy) = center(d);
                    t.cx = cx;
                    t.cy = cy;
                    t.vx = 0.0;
                    t.vy = 0.0;
                    t.det = *d;
                    t.last_t = now;
                    t.missed = 0;
                    t.hits += 1;
                    self.tracks.push(t);
                }
                None => {
                    self.tracks.push(Track::new(self.next_id, *d, now));
                    self.next_id += 1;
                }
            }
        }
    }

    /// Saca de la memoria el ID perdido que mejor encaja con `d`, si hay uno.
    fn revive(&mut self, d: &Det, now: f64) -> Option<Track> {
        let (cx, cy) = center(d);
        let area = box_area(d);
        let mut best: Option<(usize, f32)> = None;
        for (i, t) in self.memory.iter().enumerate() {
            if t.det.class != d.class {
                continue;
            }
            let ratio = area / box_area(&t.det).max(1.0);
            if !(0.4..=2.5).contains(&ratio) {
                continue;
            }
            let lost_s = (now - t.last_t).max(0.0);
            // Predice como mucho 0.5 s; el margen crece con el tiempo perdido.
            let (px, py) = t.predict(now, 0.5);
            let gate = self.max_dist * (1.0 + lost_s as f32 * 0.5).min(3.0);
            let dist = hypot(cx - px, cy - py).min(hypot(cx - t.cx, cy - t.cy));
            if dist < gate && best.map(|(_, b)| dist < b).unwrap_or(true) {
                best = Some((i, dist));
            }
        }
        best.and_then(|(i, _)| self.memory.remove(i))
    }

    /// La caja toca el borde del cuadro: el objeto está saliendo de la cámara.
    fn near_edge(&self, d: &Det) -> bool {
        if self.frame_w <= 0.0 || self.frame_h <= 0.0 {
            return false;
        }
        let mx = self.frame_w * 0.02;
        let my = self.frame_h * 0.02;
        d.x1 <= mx || d.y1 <= my || d.x2 >= self.frame_w - mx || d.y2 >= self.frame_h - my
    }

    /// Revisa de qué lado de la línea está cada track visto ahora y devuelve
    /// los cruces nuevos. Un ID cuenta como mucho una vez en cada dirección.
    fn count(&mut self) -> Vec<Crossing> {
        let Some((ax, ay, bx, by)) = self.line else { return Vec::new() };
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = dx * dx + dy * dy;
        if len2 < 1.0 {
            return Vec::new();
        }
        let len = len2.sqrt();
        // Banda muerta alrededor de la línea: evita contar el temblor de la caja.
        let band = (self.frame_w.max(self.frame_h) * 0.015).max(3.0);
        let mut cruces = Vec::new();
        for t in self.tracks.iter_mut().filter(|t| t.missed == 0) {
            let obs = side_of(ax, ay, dx, dy, len, len2, band, t.cx, t.cy);
            if obs == 0 {
                continue;
            }
            if t.side == 0 {
                // Primer lado conocido: es el origen, no es un cruce.
                t.side = obs;
                continue;
            }
            if obs == t.side {
                continue;
            }
            t.side = obs;
            let ya = if obs > 0 { &mut t.counted_pos } else { &mut t.counted_neg };
            if !*ya {
                *ya = true;
                cruces.push(Crossing { id: t.id, dir: obs, class: t.det.class, score: t.det.score });
            }
        }
        cruces
    }

    /// Compatibilidad: entradas y salidas de la última actualización.
    pub fn crossings_now(&mut self) -> (u32, u32) {
        let mut entran = 0;
        let mut salen = 0;
        for c in self.count() {
            if c.dir > 0 {
                entran += 1;
            } else {
                salen += 1;
            }
        }
        (entran, salen)
    }
}

/// Lado del punto respecto del segmento A→B: +1, -1, o 0 si está dentro de la
/// banda o fuera del largo del segmento. Mismo signo que [`cruza`].
#[allow(clippy::too_many_arguments)]
fn side_of(ax: f32, ay: f32, dx: f32, dy: f32, len: f32, len2: f32, band: f32, px: f32, py: f32) -> i8 {
    let (rx, ry) = (px - ax, py - ay);
    // Posición a lo largo del segmento (0 = A, 1 = B), con un pequeño margen.
    let along = (rx * dx + ry * dy) / len2;
    let extra = band / len;
    if along < -extra || along > 1.0 + extra {
        return 0;
    }
    let dist = (dx * ry - dy * rx) / len;
    if dist > band {
        1
    } else if dist < -band {
        -1
    } else {
        0
    }
}

fn hypot(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

fn center(d: &Det) -> (f32, f32) {
    ((d.x1 + d.x2) * 0.5, (d.y1 + d.y2) * 0.5)
}

fn box_area(d: &Det) -> f32 {
    ((d.x2 - d.x1) * (d.y2 - d.y1)).max(0.0)
}

/// Dice si el tramo (p→c) cruza el tramo (a→b). +1 si va del lado negativo al
/// positivo, -1 al revés, None si no cruza.
#[allow(clippy::too_many_arguments)]
pub fn cruza(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32, cx: f32, cy: f32) -> Option<i8> {
    let o = |x1: f32, y1: f32, x2: f32, y2: f32, x3: f32, y3: f32| {
        (x2 - x1) * (y3 - y1) - (y2 - y1) * (x3 - x1)
    };
    let o1 = o(ax, ay, bx, by, px, py);
    let o2 = o(ax, ay, bx, by, cx, cy);
    let o3 = o(px, py, cx, cy, ax, ay);
    let o4 = o(px, py, cx, cy, bx, by);
    if (o1 > 0.0) != (o2 > 0.0) && (o3 > 0.0) != (o4 > 0.0) {
        Some(if o1 < 0.0 { 1 } else { -1 })
    } else {
        None
    }
}

fn put(rgba: &mut [u8], w: usize, h: usize, x: i32, y: i32, color: (u8, u8, u8)) {
    if x < 0 || y < 0 || x as usize >= w || y as usize >= h {
        return;
    }
    let i = (y as usize * w + x as usize) * 4;
    if i + 3 < rgba.len() {
        rgba[i] = color.0;
        rgba[i + 1] = color.1;
        rgba[i + 2] = color.2;
        rgba[i + 3] = 255;
    }
}

/// Línea de Bresenham con 2 píxeles de grosor.
#[allow(clippy::too_many_arguments)]
pub fn draw_line(
    rgba: &mut [u8],
    w: usize,
    h: usize,
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    color: (u8, u8, u8),
) {
    let (mut x0, mut y0) = (ax.round() as i32, ay.round() as i32);
    let (x1, y1) = (bx.round() as i32, by.round() as i32);
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        for oy in 0..2 {
            for ox in 0..2 {
                put(rgba, w, h, x0 + ox, y0 + oy, color);
            }
        }
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

/// Círculo pequeño relleno (marca los extremos A y B).
pub fn draw_dot(rgba: &mut [u8], w: usize, h: usize, x: f32, y: f32, color: (u8, u8, u8)) {
    let (cx, cy) = (x.round() as i32, y.round() as i32);
    for dy in -4..=4 {
        for dx in -4..=4 {
            if dx * dx + dy * dy <= 16 {
                put(rgba, w, h, cx + dx, cy + dy, color);
            }
        }
    }
}

const FONT: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b001, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

/// Escribe un número con un fondo oscuro para que se lea sobre el video.
pub fn draw_label(
    rgba: &mut [u8],
    w: usize,
    h: usize,
    x: f32,
    y: f32,
    text: &str,
    color: (u8, u8, u8),
) {
    let (bx, by) = (x.round() as i32, y.round() as i32);
    let ancho = text.chars().count() as i32 * 8 + 4;
    for dy in 0..14 {
        for dx in 0..ancho {
            put(rgba, w, h, bx + dx, by + dy, (12, 14, 18));
        }
    }
    let mut cx = bx + 2;
    for ch in text.chars() {
        if let Some(d) = ch.to_digit(10) {
            for (row, bits) in FONT[d as usize].iter().enumerate() {
                for col in 0..3 {
                    if bits & (1 << (2 - col)) != 0 {
                        for sy in 0..2 {
                            for sx in 0..2 {
                                put(rgba, w, h, cx + col * 2 + sx, by + 2 + row as i32 * 2 + sy, color);
                            }
                        }
                    }
                }
            }
        }
        cx += 8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caja(cx: f32, cy: f32) -> Det {
        Det { x1: cx - 20.0, y1: cy - 40.0, x2: cx + 20.0, y2: cy + 40.0, score: 0.9, class: 0 }
    }

    /// Cuadro 1000x1000 con una línea horizontal en y=500 de x=100 a x=900.
    fn tracker() -> Tracker {
        let mut t = Tracker::for_frame(1000, 1000);
        t.set_line(Some((100.0, 500.0, 900.0, 500.0)));
        t
    }

    /// Mueve un solo objeto por las posiciones `ys` (x fija) y junta los cruces.
    fn recorrer(t: &mut Tracker, ys: &[f32], t0: f64) -> (Vec<Crossing>, Vec<u64>) {
        let mut cruces = Vec::new();
        let mut ids = Vec::new();
        for (i, y) in ys.iter().enumerate() {
            let (vistos, c) = t.update_count(&[caja(500.0, *y)], t0 + i as f64 * 0.1);
            ids.extend(vistos.iter().map(|(id, _)| *id));
            cruces.extend(c);
        }
        (cruces, ids)
    }

    #[test]
    fn cruce_de_linea() {
        // Línea vertical en x=50; el objeto pasa de x=40 a x=60.
        let dir = cruza(50.0, 0.0, 50.0, 100.0, 40.0, 50.0, 60.0, 50.0);
        assert!(dir.is_some());
        // Movimiento paralelo: no cruza.
        assert!(cruza(50.0, 0.0, 50.0, 100.0, 10.0, 10.0, 20.0, 20.0).is_none());
    }

    #[test]
    fn un_cruce_cuenta_una_vez() {
        let mut t = tracker();
        let (c, _) = recorrer(&mut t, &[300.0, 380.0, 460.0, 540.0, 620.0, 700.0], 0.0);
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn entrar_salir_y_volver_a_entrar_no_suma_otra_entrada() {
        let mut t = tracker();
        let ys = [300.0, 400.0, 480.0, 560.0, 640.0, 560.0, 480.0, 400.0, 480.0, 560.0, 640.0];
        let (c, ids) = recorrer(&mut t, &ys, 0.0);
        // Una vez en cada dirección: la segunda entrada del mismo ID no cuenta.
        assert_eq!(c.len(), 2, "cruces: {c:?}");
        assert_ne!(c[0].dir, c[1].dir);
        assert!(ids.iter().all(|id| *id == ids[0]), "cambió el ID: {ids:?}");
    }

    #[test]
    fn temblor_sobre_la_linea_no_cuenta() {
        let mut t = tracker();
        // Oscila ±8 px alrededor de la línea: dentro de la banda muerta.
        let ys = [300.0, 420.0, 492.0, 508.0, 494.0, 506.0, 492.0, 508.0];
        let (c, _) = recorrer(&mut t, &ys, 0.0);
        assert!(c.is_empty(), "cruces: {c:?}");
    }

    #[test]
    fn oclusion_recupera_el_id_y_no_recuenta() {
        let mut t = tracker();
        let (c1, ids1) = recorrer(&mut t, &[300.0, 400.0, 480.0, 560.0], 0.0);
        assert_eq!(c1.len(), 1);
        // Desaparece 3 s en el medio del cuadro (alguien lo tapa).
        for k in 0..30 {
            t.update_count(&[], 0.3 + k as f64 * 0.1);
        }
        assert!(t.tracks.is_empty());
        assert_eq!(t.memory_len(), 1);
        // Reaparece cerca, vuelve a cruzar hacia arriba y otra vez hacia abajo.
        let (c2, ids2) = recorrer(&mut t, &[580.0, 480.0, 400.0, 480.0, 560.0], 3.5);
        assert_eq!(ids2[0], ids1[0], "no recuperó el ID");
        // Solo la salida es nueva; la segunda entrada ya estaba contada.
        assert_eq!(c2.len(), 1, "cruces: {c2:?}");
        assert_eq!(c2[0].dir, -c1[0].dir);
    }

    #[test]
    fn salir_del_cuadro_es_visita_nueva() {
        let mut t = tracker();
        let ys = [300.0, 400.0, 480.0, 560.0, 640.0, 720.0, 800.0, 880.0, 960.0];
        let (c1, ids1) = recorrer(&mut t, &ys, 0.0);
        assert_eq!(c1.len(), 1);
        // Se pierde tocando el borde de abajo: salió de la cámara.
        for k in 0..20 {
            t.update_count(&[], 0.5 + k as f64 * 0.1);
        }
        assert_eq!(t.memory_len(), 0);
        // Vuelve a entrar desde arriba: ID nuevo y cuenta de nuevo.
        let (c2, ids2) = recorrer(&mut t, &[300.0, 400.0, 480.0, 560.0], 3.0);
        assert_ne!(ids2[0], ids1[0]);
        assert_eq!(c2.len(), 1);
    }

    #[test]
    fn memoria_acotada() {
        let mut t = Tracker::for_frame(10_000, 10_000);
        // 100 objetos separados que desaparecen a la vez en el medio.
        let dets: Vec<Det> = (0..100).map(|i| caja(1000.0 + i as f32 * 80.0, 5000.0)).collect();
        t.update(&dets, 0.0);
        t.update(&[], 2.0);
        assert!(t.memory_len() <= MEMORY_CAP);
        // Pasado `memory_s` se olvidan todos.
        t.update(&[], 20.0);
        assert_eq!(t.memory_len(), 0);
    }

    #[test]
    fn fuera_del_largo_del_segmento_no_cuenta() {
        let mut t = Tracker::for_frame(1000, 1000);
        // Línea corta en el centro: el objeto pasa por x=950, a un costado.
        t.set_line(Some((400.0, 500.0, 600.0, 500.0)));
        let mut cruces = Vec::new();
        for (i, y) in [300.0f32, 400.0, 480.0, 560.0, 640.0].iter().enumerate() {
            let d = Det { x1: 930.0, y1: y - 40.0, x2: 970.0, y2: y + 40.0, score: 0.9, class: 0 };
            cruces.extend(t.update_count(&[d], i as f64 * 0.1).1);
        }
        assert!(cruces.is_empty());
    }
}
