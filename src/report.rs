//! Arma los datos que espera el dashboard web (`/api/events` y `/api/preview`).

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

/// Paquete del dashboard: totales de la cámara y solo los cruces nuevos.
pub fn packet_json(
    camera: &str,
    source: &str,
    inside: u32,
    count_in: u32,
    count_out: u32,
    timestamp: &str,
    events: &[String],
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
        "{{\"camera\":\"{}\",\"source\":\"{}\",\"inside_count\":{},\"count_in\":{},\"count_out\":{},\"occupancy\":{},\"timestamp\":\"{}\",\"events\":{}}}",
        json_escape(camera),
        json_escape(source),
        inside,
        count_in,
        count_out,
        inside,
        json_escape(timestamp),
        lista
    )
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
        let json = packet_json("Cámara \"patio\"", "rtsp://x", 5, 7, 2, "2026-12-13T16:00:00", &eventos);
        assert!(json.contains("\"camera\":\"Cámara \\\"patio\\\"\""));
        assert!(json.contains("\"inside_count\":5"));
        assert!(json.contains("\"count_in\":7"));
        assert!(json.contains("\"count_out\":2"));
        assert!(json.contains("\"events\":[{\"event_type\":\"in\",\"track_id\":3},{\"event_type\":\"out\",\"track_id\":4}]"));
    }

    #[test]
    fn ruta_de_la_vista_previa() {
        assert_eq!(preview_url("https://x.vercel.app/api/events"), "https://x.vercel.app/api/preview");
        assert_eq!(preview_url("https://x.vercel.app/events/"), "https://x.vercel.app/preview");
        assert_eq!(preview_url("http://127.0.0.1:8080"), "http://127.0.0.1:8080/preview");
    }
}
