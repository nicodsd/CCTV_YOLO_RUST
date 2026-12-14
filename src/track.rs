//! Seguimiento de objetos con ID estable, conteo por línea A→B y dibujo de
//! la línea y de los IDs sobre el cuadro.

use crate::Det;

/// Un objeto seguido entre cuadros. `prev_*` es su centro en el cuadro anterior.
pub struct Track {
    pub id: u64,
    pub det: Det,
    pub cx: f32,
    pub cy: f32,
    pub prev_cx: f32,
    pub prev_cy: f32,
    /// Cuántos cuadros seguidos quedó sin detección.
    pub missed: u32,
}

/// Asocia detecciones a IDs: la detección más cercana al centro anterior.
pub struct Tracker {
    pub tracks: Vec<Track>,
    next_id: u64,
    pub max_dist: f32,
    pub max_missed: u32,
}

impl Tracker {
    pub fn new() -> Tracker {
        Tracker { tracks: Vec::new(), next_id: 1, max_dist: 140.0, max_missed: 60 }
    }

    /// Igual que `new`, pero ajusta la distancia de reenganche al tamaño del cuadro.
    /// Un cuadro de 1080 píxeles necesita más margen que uno de 480.
    pub fn for_frame(w: usize, h: usize) -> Tracker {
        let max_dist = (w.max(h) as f32 * 0.15).clamp(60.0, 400.0);
        Tracker { tracks: Vec::new(), next_id: 1, max_dist, max_missed: 60 }
    }

    pub fn clear(&mut self) {
        self.tracks.clear();
    }

    /// Actualiza los IDs y devuelve (id, detección) de los objetos vistos ahora.
    pub fn update(&mut self, dets: &[Det]) -> Vec<(u64, Det)> {
        for t in &mut self.tracks {
            t.missed += 1;
        }
        let mut used = vec![false; dets.len()];
        for t in &mut self.tracks {
            if t.missed > self.max_missed {
                continue;
            }
            let mut best: Option<usize> = None;
            let mut best_d = self.max_dist;
            for (i, d) in dets.iter().enumerate() {
                if used[i] {
                    continue;
                }
                let cx = (d.x1 + d.x2) * 0.5;
                let cy = (d.y1 + d.y2) * 0.5;
                let dist = ((cx - t.cx).powi(2) + (cy - t.cy).powi(2)).sqrt();
                if dist < best_d {
                    best_d = dist;
                    best = Some(i);
                }
            }
            if let Some(i) = best {
                used[i] = true;
                let d = dets[i];
                t.prev_cx = t.cx;
                t.prev_cy = t.cy;
                t.cx = (d.x1 + d.x2) * 0.5;
                t.cy = (d.y1 + d.y2) * 0.5;
                t.det = d;
                t.missed = 0;
            }
        }
        for (i, d) in dets.iter().enumerate() {
            if used[i] {
                continue;
            }
            let cx = (d.x1 + d.x2) * 0.5;
            let cy = (d.y1 + d.y2) * 0.5;
            self.tracks.push(Track {
                id: self.next_id,
                det: *d,
                cx,
                cy,
                prev_cx: cx,
                prev_cy: cy,
                missed: 0,
            });
            self.next_id += 1;
        }
        self.tracks.retain(|t| t.missed <= self.max_missed);
        self.tracks
            .iter()
            .filter(|t| t.missed == 0)
            .map(|t| (t.id, t.det))
            .collect()
    }

    /// IDs que cruzaron la línea en este cuadro y el sentido (+1 entra, -1 sale).
    pub fn crossing_tracks(&self, ax: f32, ay: f32, bx: f32, by: f32) -> Vec<(u64, i8)> {
        let mut cruces = Vec::new();
        for t in &self.tracks {
            if t.missed != 0 {
                continue;
            }
            if let Some(dir) = cruza(ax, ay, bx, by, t.prev_cx, t.prev_cy, t.cx, t.cy) {
                cruces.push((t.id, dir));
            }
        }
        cruces
    }

    /// Entradas y salidas que ocurrieron en este cuadro contra la línea A→B.
    pub fn crossings(&self, ax: f32, ay: f32, bx: f32, by: f32) -> (u32, u32) {
        let mut entran = 0u32;
        let mut salen = 0u32;
        for (_, dir) in self.crossing_tracks(ax, ay, bx, by) {
            if dir > 0 {
                entran += 1;
            } else {
                salen += 1;
            }
        }
        (entran, salen)
    }
}

/// Dice si el tramo (p→c) cruza el tramo (a→b). +1 si va del lado negativo al
/// positivo, -1 al revés, None si no cruza.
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

    #[test]
    fn cruce_de_linea() {
        // Línea vertical en x=50; el objeto pasa de x=40 a x=60.
        let dir = cruza(50.0, 0.0, 50.0, 100.0, 40.0, 50.0, 60.0, 50.0);
        assert!(dir.is_some());
        // Movimiento paralelo: no cruza.
        assert!(cruza(50.0, 0.0, 50.0, 100.0, 10.0, 10.0, 20.0, 20.0).is_none());
    }
}
