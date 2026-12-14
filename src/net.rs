//! Envío HTTP simple. Acepta `http://` y `https://` (TLS con rustls).

use std::time::Duration;

/// POST de un cuerpo binario. Devuelve el código HTTP o el error en texto.
pub fn post(url: &str, content_type: &str, body: &[u8]) -> Result<u16, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(6)))
        .build()
        .into();
    match agent
        .post(url)
        .header("content-type", content_type)
        .send(body)
    {
        Ok(res) => Ok(res.status().as_u16()),
        Err(e) => Err(e.to_string()),
    }
}

/// Escapa un texto para usarlo como valor de una consulta en la URL.
pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
