//! Envío HTTP simple. Acepta `http://` y `https://` (TLS con rustls).
//! Reutiliza un único `ureq::Agent` por hilo para mantener vivas las conexiones TLS.

use std::cell::RefCell;
use std::time::Duration;

thread_local! {
    /// Un agente por hilo: conserva el pool de conexiones (Keep-Alive) entre pedidos.
    static AGENT: RefCell<ureq::Agent> = RefCell::new(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(6)))
            .build()
            .into(),
    );
}

fn with_agent<T>(f: impl FnOnce(&ureq::Agent) -> T) -> T {
    AGENT.with(|cell| f(&cell.borrow()))
}

fn clean_key(api_key: Option<&str>) -> Option<&str> {
    api_key.map(str::trim).filter(|k| !k.is_empty())
}

/// POST de un cuerpo binario. Devuelve el código HTTP o el error en texto.
pub fn post(url: &str, content_type: &str, body: &[u8]) -> Result<u16, String> {
    post_with_key(url, content_type, body, None)
}

/// Igual que `post`, con cabecera opcional `x-api-key`.
pub fn post_with_key(
    url: &str,
    content_type: &str,
    body: &[u8],
    api_key: Option<&str>,
) -> Result<u16, String> {
    with_agent(|agent| {
        let mut req = agent.post(url).header("content-type", content_type);
        if let Some(k) = clean_key(api_key) {
            req = req.header("x-api-key", k);
        }
        match req.send(body) {
            Ok(res) => Ok(res.status().as_u16()),
            Err(e) => Err(e.to_string()),
        }
    })
}

/// GET que devuelve el cuerpo de la respuesta (para `/api/device/sync`).
pub fn get_json(url: &str, api_key: Option<&str>) -> Result<String, String> {
    with_agent(|agent| {
        let mut req = agent.get(url);
        if let Some(k) = clean_key(api_key) {
            req = req.header("x-api-key", k);
        }
        match req.call() {
            Ok(mut res) => res.body_mut().read_to_string().map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        }
    })
}

/// POST JSON que devuelve el cuerpo de la respuesta (para `/api/camera/config`).
pub fn post_json_response(url: &str, body: &str, api_key: Option<&str>) -> Result<String, String> {
    with_agent(|agent| {
        let mut req = agent.post(url).header("content-type", "application/json");
        if let Some(k) = clean_key(api_key) {
            req = req.header("x-api-key", k);
        }
        match req.send(body) {
            Ok(mut res) => res.body_mut().read_to_string().map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        }
    })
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
