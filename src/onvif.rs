//! ONVIF: descubrimiento de cámaras en la red local (WS-Discovery) y pedido
//! de la dirección RTSP de la cámara (GetProfiles + GetStreamUri).
//! Sin dependencias: usa UDP/TCP de la librería estándar.

use std::io::{Read, Write};
use std::net::{TcpStream, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct Device {
    /// Nombre que informa la cámara (o su IP).
    pub name: String,
    /// Dirección del servicio ONVIF, por ejemplo http://192.168.0.10/onvif/device_service
    pub xaddr: String,
}

/// Envía un Probe de WS-Discovery por multicast y junta las cámaras que responden.
pub fn discover(timeout: Duration) -> Vec<Device> {
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(300)));
    let _ = sock.set_multicast_ttl_v4(2);
    let msg_id = format!("uuid:{:08x}-0000-4000-8000-{:012x}", now_secs(), now_secs());
    let probe = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<e:Envelope xmlns:e="http://www.w3.org/2003/05/soap-envelope"
 xmlns:w="http://schemas.xmlsoap.org/ws/2004/08/addressing"
 xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery"
 xmlns:dn="http://www.onvif.org/ver10/network/wsdl">
<e:Header><w:MessageID>{msg_id}</w:MessageID>
<w:To e:mustUnderstand="true">urn:schemas-xmlsoap-org:ws:2005:04:discovery</w:To>
<w:Action e:mustUnderstand="true">http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</w:Action>
</e:Header><e:Body><d:Probe><d:Types>dn:NetworkVideoTransmitter</d:Types></d:Probe></e:Body></e:Envelope>"#
    );
    if sock.send_to(probe.as_bytes(), "239.255.255.250:3702").is_err() {
        return Vec::new();
    }

    let mut devices: Vec<Device> = Vec::new();
    let mut buf = [0u8; 65535];
    let fin = Instant::now() + timeout;
    while Instant::now() < fin {
        let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
        let text = String::from_utf8_lossy(&buf[..n]).to_string();
        let Some(xaddr) = tag(&text, "XAddrs").and_then(|v| v.split_whitespace().next().map(|s| s.to_string())) else {
            continue;
        };
        if devices.iter().any(|d| d.xaddr == xaddr) {
            continue;
        }
        let name = tag(&text, "Scopes")
            .and_then(|scopes| {
                scopes
                    .split_whitespace()
                    .find_map(|s| s.strip_prefix("onvif://www.onvif.org/name/").map(|v| decode_uri(v)))
            })
            .unwrap_or_else(|| from.ip().to_string());
        devices.push(Device { name, xaddr });
    }
    devices.sort_by(|a, b| a.name.cmp(&b.name));
    devices
}

/// Pide a la cámara la dirección de video (rtsp://...). Si usuario y clave están
/// vacíos, se prueba sin autenticación.
pub fn stream_uri(xaddr: &str, user: &str, pass: &str) -> Result<String, String> {
    let (host, port, path) = parse_http_url(xaddr)?;
    let profiles = soap_call(&host, port, &path, envelope("GetProfiles", "", user, pass, None), user, pass)?;
    if let Some(err) = soap_error(&profiles) {
        return Err(format!("la cámara rechazó GetProfiles: {err}"));
    }
    let token = attr(&profiles, "Profiles", "token")
        .or_else(|| attr(&profiles, "Profiles", "Token"))
        .ok_or_else(|| "la cámara no informó ningún perfil de video".to_string())?;
    let body = format!("<trt:ProfileToken>{token}</trt:ProfileToken>");
    for digest in [true, false] {
        let req = envelope("GetStreamUri", &body, user, pass, Some(digest));
        let resp = soap_call(&host, port, &path, req, user, pass)?;
        if let Some(err) = soap_error(&resp) {
            if !digest {
                return Err(format!("la cámara rechazó GetStreamUri: {err}"));
            }
            continue;
        }
        if let Some(uri) = tag(&resp, "Uri") {
            let uri = uri.trim().to_string();
            if uri.starts_with("rtsp") {
                return Ok(uri);
            }
        }
        if !digest {
            break;
        }
    }
    Err("la cámara respondió, pero sin una dirección rtsp".to_string())
}

fn envelope(action: &str, body: &str, user: &str, pass: &str, digest: Option<bool>) -> String {
    let security = if user.is_empty() {
        String::new()
    } else if digest == Some(false) {
        format!(
            r#"<s:Header><Security s:mustUnderstand="1" xmlns="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd"><UsernameToken><Username>{}</Username><Password Type="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordText">{}</Password></UsernameToken></Security></s:Header>"#,
            escape(user),
            escape(pass)
        )
    } else {
        let nonce = format!("{:016x}", now_secs() ^ 0x5a5a_1234_abcd_0001);
        let created = iso_time();
        let mut seed = nonce.clone().into_bytes();
        seed.extend_from_slice(created.as_bytes());
        seed.extend_from_slice(pass.as_bytes());
        let digest_b64 = base64(&sha1(&seed));
        format!(
            r#"<s:Header><Security s:mustUnderstand="1" xmlns="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd"><UsernameToken><Username>{}</Username><Password Type="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordDigest">{}</Password><Nonce EncodingType="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-soap-message-security-1.0#Base64Binary">{}</Nonce><Created>{}</Created></UsernameToken></Security></s:Header>"#,
            escape(user),
            digest_b64,
            base64(nonce.as_bytes()),
            created
        )
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"
 xmlns:trt="http://www.onvif.org/ver10/media/wsdl"
 xmlns:tt="http://www.onvif.org/ver10/schema">
{security}
<s:Body><trt:{action}>{body}</trt:{action}></s:Body></s:Envelope>"#
    )
}

fn soap_call(host: &str, port: u16, path: &str, body: String, user: &str, pass: &str) -> Result<String, String> {
    let mut resp = http_post(host, port, path, &body, None)?;
    if resp.starts_with("HTTP/1.1 401") || resp.starts_with("HTTP/1.0 401") {
        if user.is_empty() {
            return Err("la cámara pide usuario y clave".into());
        }
        let auth = www_authenticate(&resp);
        let header = match auth {
            Some((realm, nonce)) if !nonce.is_empty() => {
                Some(digest_auth_header(user, pass, &nonce, &realm, host, path))
            }
            _ => Some(format!("Basic {}", base64(format!("{user}:{pass}").as_bytes()))),
        };
        resp = http_post(host, port, path, &body, header.as_deref())?;
        if resp.starts_with("HTTP/1.1 401") || resp.starts_with("HTTP/1.0 401") {
            return Err("usuario o clave incorrectos".into());
        }
    }
    Ok(resp)
}

fn http_post(host: &str, port: u16, path: &str, body: &str, auth: Option<&str>) -> Result<String, String> {
    let addr = format!("{host}:{port}");
    let sock_addr = std::net::ToSocketAddrs::to_socket_addrs(&addr)
        .map_err(|e| format!("no pude resolver {addr}: {e}"))?
        .next()
        .ok_or_else(|| format!("no pude resolver {addr}"))?;
    let mut stream = TcpStream::connect_timeout(&sock_addr, Duration::from_secs(4))
        .map_err(|e| format!("no pude conectar con {addr}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(6)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(6)));
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/soap+xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(auth) = auth {
        req.push_str(&format!("Authorization: {auth}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    stream.write_all(req.as_bytes()).map_err(|e| format!("no pude enviar el pedido: {e}"))?;
    let mut out = Vec::new();
    // La cámara puede cortar la conexión sin cerrarla bien: se guarda lo leído.
    let _ = stream.read_to_end(&mut out);
    if out.is_empty() {
        return Err("la cámara no respondió".into());
    }
    Ok(String::from_utf8_lossy(&out).to_string())
}

fn www_authenticate(resp: &str) -> Option<(String, String)> {
    let line = resp
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("www-authenticate:"))?;
    let lower = line.to_ascii_lowercase();
    let at = lower.find("digest")?;
    let params = &line[at + 6..];
    let pick = |key: &str| {
        params.split(',').find_map(|p| {
            let p = p.trim();
            let (k, v) = p.split_once('=')?;
            if k.trim().eq_ignore_ascii_case(key) {
                Some(v.trim().trim_matches('"').to_string())
            } else {
                None
            }
        })
    };
    Some((pick("realm").unwrap_or_default(), pick("nonce").unwrap_or_default()))
}

fn digest_auth_header(user: &str, pass: &str, nonce: &str, realm: &str, _host: &str, path: &str) -> String {
    let ha1 = hex(&md5(format!("{user}:{realm}:{pass}").as_bytes()));
    let ha2 = hex(&md5(format!("POST:{path}").as_bytes()));
    let response = hex(&md5(format!("{ha1}:{nonce}:{ha2}").as_bytes()));
    format!(
        r#"Digest username="{user}", realm="{realm}", nonce="{nonce}", uri="{path}", response="{response}""#
    )
}

fn parse_http_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("HTTP://"))
        .unwrap_or(url);
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/onvif/device_service"),
    };
    match hostport.rsplit_once(':') {
        Some((h, p)) => Ok((h.to_string(), p.parse().unwrap_or(80), path.to_string())),
        None => Ok((hostport.to_string(), 80, path.to_string())),
    }
}

/// Texto entre la etiqueta y su cierre, sin importar el prefijo (tt:Uri, d:XAddrs, ...).
fn tag(xml: &str, name: &str) -> Option<String> {
    let mut from = 0;
    while let Some(open) = xml[from..].find(name) {
        let start = from + open;
        let before_ok = start == 0 || !xml.as_bytes()[start - 1].is_ascii_alphanumeric();
        if before_ok {
            let Some(gt) = xml[start..].find('>') else { return None };
            let body_start = start + gt + 1;
            let close = format!("</");
            let rest = &xml[body_start..];
            if let Some(end) = rest.find(&close) {
                let rest_after = rest[end..].to_string();
                if rest_after.starts_with(&format!("</")) && rest_after[2..].contains(name) {
                    return Some(unescape(rest[..end].trim()));
                }
            }
        }
        from = start + name.len();
    }
    None
}

fn attr(xml: &str, tag_name: &str, attr_name: &str) -> Option<String> {
    let mut from = 0;
    while let Some(open) = xml[from..].find(tag_name) {
        let start = from + open;
        let gt = xml[start..].find('>')?;
        let head = &xml[start..start + gt];
        if let Some(at) = head.find(attr_name) {
            let after = &head[at + attr_name.len()..];
            let after = after.trim_start();
            if let Some(rest) = after.strip_prefix('=') {
                let rest = rest.trim_start();
                let rest = rest.trim_start_matches('"').trim_start_matches('\'');
                let end = rest.find(['"', '\'', ' ', '>']).unwrap_or(rest.len());
                return Some(rest[..end].to_string());
            }
        }
        from = start + tag_name.len();
    }
    None
}

fn soap_error(xml: &str) -> Option<String> {
    if let Some(text) = tag(xml, "Text") {
        if !text.trim().is_empty() {
            return Some(text);
        }
    }
    tag(xml, "faultstring")
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn decode_uri(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn iso_time() -> String {
    let secs = now_secs();
    let (y, m, d) = civil_from_days((secs / 86400) as i64);
    let rem = secs % 86400;
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
        14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15,
        21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64)
        .map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32)
        .collect();
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for block in msg.chunks(64) {
        let mut m = [0u32; 16];
        for (i, w) in block.chunks(4).enumerate() {
            m[i] = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let tmp = d;
            d = c;
            c = b;
            let sum = a
                .wrapping_add(f)
                .wrapping_add(k[i])
                .wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = tmp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            let b = &block[i * 4..i * 4 + 4];
            w[i] = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => ((b & c) | (!b & d), 0x5A827999),
                1 => (b ^ c ^ d, 0x6ED9EBA1),
                2 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for i in 0..5 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_conocido() {
        assert_eq!(base64(b"abc"), "YWJj");
        assert_eq!(base64(b"ab"), "YWI=");
    }

    #[test]
    fn sha1_conocido() {
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn etiquetas_xml() {
        let xml = "<d:XAddrs>http://1.2.3.4/onvif/device_service http://otra</d:XAddrs>";
        assert_eq!(tag(xml, "XAddrs").unwrap(), "http://1.2.3.4/onvif/device_service http://otra");
        assert_eq!(tag("<tt:Uri>rtsp://x/y</tt:Uri>", "Uri").unwrap(), "rtsp://x/y");
        assert_eq!(attr(r#"<trt:Profiles token="abc" fixed="true">"#, "Profiles", "token").unwrap(), "abc");
    }

    #[test]
    #[ignore]
    fn descubrir_en_la_red() {
        let list = discover(Duration::from_secs(2));
        println!("encontradas: {}", list.len());
        for d in &list {
            println!("{} -> {}", d.name, d.xaddr);
        }
    }

    #[test]
    fn url_http() {
        assert_eq!(parse_http_url("http://192.168.0.2/onvif/device_service").unwrap(), ("192.168.0.2".into(), 80, "/onvif/device_service".into()));
        assert_eq!(parse_http_url("http://10.0.0.5:8080/onvif/device_service").unwrap(), ("10.0.0.5".into(), 8080, "/onvif/device_service".into()));
    }
}
