//! Cliente HTTPS mínimo (HTTP/1.1) sobre el mismo rustls que usa RTMPS. Suficiente
//! para las API, actualizaciones y descargas. Abre una conexión por petición,
//! salvo en las descargas seguidas de imágenes (`Downloads`).

use crate::i18n::tr;
use anyhow::{Context, Result, anyhow, bail};
use std::io::{Read, Write};
use std::sync::Arc;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(15);
/// Las respuestas de la API de Twitch ocupan unos pocos KB.
const MAX_RESPONSE: usize = 4 * 1024 * 1024;

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).context(tr("Respuesta JSON inesperada", "Unexpected JSON response"))
    }

    /// El campo `message` de los errores de Twitch, o el cuerpo tal cual.
    pub fn error_message(&self) -> String {
        #[derive(serde::Deserialize)]
        struct Error {
            message: String,
        }
        serde_json::from_slice::<Error>(&self.body)
            .map(|e| e.message)
            .unwrap_or_else(|_| String::from_utf8_lossy(&self.body).trim().chars().take(200).collect())
    }
}

/// Descarga un recurso pequeño validando el host en cada salto.
pub fn download_trusted(url: &str, allowed: fn(&str) -> bool) -> Result<Vec<u8>> {
    downloaded(fetch(None::<&mut Downloads>, "GET", url, &[], Body::None, MAX_RESPONSE, Some(allowed), &mut |_, _| {})?)
}

#[derive(Debug)]
struct DownloadStatus(u16);

impl std::fmt::Display for DownloadStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&trf!("Descarga fallida ({})", "Download failed ({})", self.0))
    }
}

impl std::error::Error for DownloadStatus {}

/// Los errores de transporte, las respuestas de servidor y los límites
/// temporales admiten reintentos. Una URL inexistente no debe saturar la cola.
pub fn retry_download(error: &anyhow::Error) -> bool {
    match error.downcast_ref::<DownloadStatus>() {
        Some(DownloadStatus(status)) => matches!(status, 408 | 425 | 429 | 500..=599),
        None => true,
    }
}

fn downloaded(resp: Response) -> Result<Vec<u8>> {
    if !resp.ok() {
        bail!(DownloadStatus(resp.status));
    }
    Ok(resp.body)
}

/// Lo que se guarda una conexión sin usar. Los servidores la mantienen más.
const KEEP: Duration = Duration::from_secs(30);
/// Servidores con conexión guardada: las imágenes de Twitch y las de YouTube.
const KEPT_SERVERS: usize = 2;
/// Una conexión guardada que no responde en este tiempo (cambió la red) se da
/// por perdida y se repite con una nueva.
const REUSED_TIMEOUT: Duration = Duration::from_secs(4);

/// Descargas seguidas (insignias, emojis y fotos del chat) que reutilizan la
/// conexión con cada servidor. Abrirla, con su TLS, son varios viajes de ida y
/// vuelta: más que la propia imagen.
pub struct Downloads<L = Tls> {
    connect: fn(&str, u16) -> Result<L>,
    kept: Vec<Kept<L>>,
}

struct Kept<L> {
    host: String,
    port: u16,
    link: L,
    expires: Instant,
}

impl Downloads {
    pub fn new() -> Self {
        Self { connect: |host, port| tls_connect_public(host, port, TIMEOUT), kept: Vec::new() }
    }
}

impl<L: Link> Downloads<L> {
    #[cfg(test)]
    pub fn download(&mut self, url: &str) -> Result<Vec<u8>> {
        downloaded(fetch(Some(self), "GET", url, &[], Body::None, MAX_RESPONSE, None, &mut |_, _| {})?)
    }

    pub fn download_trusted(&mut self, url: &str, allowed: fn(&str) -> bool) -> Result<Vec<u8>> {
        downloaded(fetch(Some(self), "GET", url, &[], Body::None, MAX_RESPONSE, Some(allowed), &mut |_, _| {})?)
    }

    /// Cuándo caduca la primera conexión guardada, si hay alguna.
    pub fn deadline(&self) -> Option<Instant> {
        self.kept.iter().map(|k| k.expires).min()
    }

    /// Cierra las conexiones caducadas.
    pub fn expire(&mut self) {
        let now = Instant::now();
        self.kept.retain(|k| k.expires > now);
    }

    fn get(&mut self, host: &str, port: u16, head: &str, max: usize) -> Result<Received> {
        self.expire();
        let kept = self.kept.iter().position(|k| k.port == port && k.host.eq_ignore_ascii_case(host));
        let reused = kept.map(|ix| self.kept.swap_remove(ix).link).and_then(|mut link| {
            let start = ask_again(&mut link, head)?;
            Some((link, start))
        });
        let (mut link, start) = match reused {
            Some(reused) => reused,
            None => {
                let mut link = (self.connect)(host, port)?;
                link.write_all(head.as_bytes())?;
                link.flush()?;
                (link, Vec::with_capacity(8 * 1024))
            }
        };
        let received = receive(&mut link, start, host, max, &mut |_, _| {})?;
        if received.reusable {
            self.kept.truncate(KEPT_SERVERS - 1);
            self.kept.insert(0, Kept { host: host.to_string(), port, link, expires: Instant::now() + KEEP });
        }
        Ok(received)
    }
}

/// Pide por una conexión ya usada y devuelve el principio de la respuesta.
/// `None` si el servidor la había cerrado o no contesta: como no ha llegado ni
/// un byte, se puede repetir con una nueva.
fn ask_again(link: &mut impl Link, head: &str) -> Option<Vec<u8>> {
    if !link.idle() {
        return None;
    }
    link.set_timeout(REUSED_TIMEOUT).ok()?;
    link.write_all(head.as_bytes()).and_then(|()| link.flush()).ok()?;
    let mut start = vec![0; 16 * 1024];
    let len = link.read(&mut start).ok().filter(|&len| len > 0)?;
    start.truncate(len);
    link.set_timeout(TIMEOUT).ok()?;
    Some(start)
}

/// Conexión que se puede guardar para otra petición (en los tests, sin TLS).
pub trait Link: Read + Write {
    /// Sigue abierta y no queda nada por leer de la respuesta anterior.
    fn idle(&mut self) -> bool;
    fn set_timeout(&self, timeout: Duration) -> std::io::Result<()>;
}

pub type Tls = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

impl Link for Tls {
    fn idle(&mut self) -> bool {
        let quiet = |conn: &mut rustls::ClientConnection| {
            conn.process_new_packets().is_ok_and(|s| s.plaintext_bytes_to_read() == 0 && !s.peer_has_closed())
        };
        if !quiet(&mut self.conn) || self.sock.set_nonblocking(true).is_err() {
            return false;
        }
        // Puede haber llegado algo de TLS que no es respuesta (claves de sesión).
        let open = loop {
            match self.conn.read_tls(&mut self.sock) {
                Ok(len) if len > 0 && quiet(&mut self.conn) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break true,
                _ => break false,
            }
        };
        self.sock.set_nonblocking(false).is_ok() && open
    }

    fn set_timeout(&self, timeout: Duration) -> std::io::Result<()> {
        self.sock.set_read_timeout(Some(timeout))
    }
}

/// Abre una conexión TLS con timeouts de lectura y escritura.
pub fn tls_connect(host: &str, port: u16, timeout: Duration) -> Result<Tls> {
    tls_connect_with(crate::tls::config(), host, port, timeout, false)
}

/// Abre una conexión TLS rechazando direcciones privadas, loopback o link-local.
fn tls_connect_public(host: &str, port: u16, timeout: Duration) -> Result<Tls> {
    tls_connect_with(crate::tls::config(), host, port, timeout, true)
}

fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            let cgnat = a == 100 && (b & 0xC0) == 64;
            let benchmark = a == 198 && (b == 18 || b == 19);
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || cgnat
                || benchmark)
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(std::net::IpAddr::V4(v4));
            }
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unique_local()
                || v6.is_unicast_link_local())
        }
    }
}

fn tls_connect_with(
    config: Arc<rustls::ClientConfig>,
    host: &str,
    port: u16,
    timeout: Duration,
    public_only: bool,
) -> Result<Tls> {
    let mut addrs: Vec<_> =
        (host, port).to_socket_addrs().with_context(|| trf!("No se pudo resolver {host}", "Could not resolve {host}"))?.collect();
    if public_only {
        addrs.retain(|addr| is_public_ip(addr.ip()));
        if addrs.is_empty() {
            bail!("{}", tr("Dirección IP no permitida", "Disallowed IP address"));
        }
    }
    let mut last_err = None;
    let per_addr = if addrs.len() > 1 { timeout.min(Duration::from_secs(4)) } else { timeout };
    let deadline = Instant::now() + timeout;
    let sock = addrs
        .iter()
        .find_map(|addr| {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            TcpStream::connect_timeout(addr, per_addr.min(left)).map_err(|e| last_err = Some(e)).ok()
        })
        .ok_or_else(|| {
            let reason = last_err.map(|e| e.to_string()).unwrap_or_else(|| tr("sin direcciones", "no addresses").into());
            anyhow!(trf!("No se pudo conectar a {host}:{port} ({reason})", "Could not connect to {host}:{port} ({reason})"))
        })?;
    sock.set_nodelay(true).ok();
    sock.set_read_timeout(Some(timeout))?;
    sock.set_write_timeout(Some(timeout))?;
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| anyhow!(tr("Nombre de servidor inválido para TLS", "Invalid server name for TLS")))?;
    let conn = rustls::ClientConnection::new(config, name)?;
    Ok(rustls::StreamOwned::new(conn, sock))
}

/// `https://host[:puerto]/ruta?consulta` → (host, puerto, "/ruta?consulta").
fn split_url(url: &str) -> Result<(&str, u16, &str)> {
    if url.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        bail!("{}", tr("URL no válida", "Invalid URL"));
    }
    let rest = url.strip_prefix("https://").ok_or_else(|| anyhow!(tr("Sólo se admiten URLs https", "Only https URLs are supported")))?;
    let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
    let (authority, path) = match rest.find('/') {
        Some(ix) => rest.split_at(ix),
        None => (rest, "/"),
    };
    if authority.contains(['@', '?', '#', '\\']) {
        bail!("{}", tr("URL no válida", "Invalid URL"));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().context(tr("Puerto inválido", "Invalid port"))?),
        None => (authority, 443),
    };
    if host.is_empty() || port == 0 {
        bail!("{}", tr("URL sin servidor", "URL without a server"));
    }
    Ok((host, port, path))
}

/// Codificación de porcentaje para formularios y consultas (RFC 3986, sin reservados).
pub fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Deshace `encode` y los `+` de los formularios. Un `%` sin dos cifras
/// hexadecimales detrás se queda tal cual.
pub fn decode(text: &str) -> String {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(high), Some(low)) => {
                    out.push(high * 16 + low);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parámetros de la consulta de una URL o ruta (`/?a=1&b=2`), decodificados y en orden.
pub fn query_params(target: &str) -> Vec<(String, String)> {
    let query = target.split_once('?').map(|(_, q)| q).unwrap_or_default();
    query
        .split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (decode(k), decode(v))
        })
        .collect()
}

/// Cuerpo `application/x-www-form-urlencoded`.
pub fn form(fields: &[(&str, &str)]) -> String {
    fields.iter().map(|(k, v)| format!("{}={}", encode(k), encode(v))).collect::<Vec<_>>().join("&")
}

pub enum Body<'a> {
    None,
    Form(String),
    Json(&'a serde_json::Value),
}

pub fn request(method: &str, url: &str, headers: &[(&str, &str)], body: Body) -> Result<Response> {
    fetch(None::<&mut Downloads>, method, url, headers, body, MAX_RESPONSE, None, &mut |_, _| {})
}

/// Descarga grande (p. ej. una versión nueva de la app) de hasta `max` bytes,
/// restringida a hosts permitidos en cada salto y sólo en el puerto 443.
pub fn download_with_progress_trusted(
    url: &str,
    max: usize,
    allowed: fn(&str) -> bool,
    progress: &mut dyn FnMut(usize, Option<usize>),
) -> Result<Vec<u8>> {
    downloaded(fetch(None::<&mut Downloads>, "GET", url, &[], Body::None, max, Some(allowed), progress)?)
}

/// Con `reuse`, la petición (un `GET` sin cuerpo) va por las conexiones guardadas.
#[allow(clippy::too_many_arguments)]
fn fetch<L: Link>(
    mut reuse: Option<&mut Downloads<L>>,
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Body,
    max: usize,
    allowed_host: Option<fn(&str) -> bool>,
    progress: &mut dyn FnMut(usize, Option<usize>),
) -> Result<Response> {
    let (content_type, payload) = match body {
        Body::None => (None, Vec::new()),
        Body::Form(text) => (Some("application/x-www-form-urlencoded"), text.into_bytes()),
        Body::Json(value) => (Some("application/json"), serde_json::to_vec(value)?),
    };
    let (origin_host, origin_port, _) = split_url(url)?;
    let origin_host = origin_host.to_string();
    let mut current_url = url.to_string();
    for _ in 0..=5 {
        let (host, port, path) = split_url(&current_url)?;
        if let Some(allowed) = allowed_host {
            let allow_test_port = cfg!(test) && host.eq_ignore_ascii_case("localhost");
            if !allowed(host) || (!allow_test_port && port != 443) {
                bail!("{}", tr("Servidor no permitido", "Disallowed host"));
            }
        }
        let same_origin = port == origin_port && host.eq_ignore_ascii_case(&origin_host);
        let host_header = if port == 443 { host.to_string() } else { format!("{host}:{port}") };
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: Midulive/{}\r\nAccept: application/json\r\nConnection: {}\r\n",
            env!("CARGO_PKG_VERSION"),
            if reuse.is_some() { "keep-alive" } else { "close" }
        );
        for (name, value) in headers {
            if !same_origin && name.eq_ignore_ascii_case("authorization") {
                continue;
            }
            let clean_name: String = name.chars().filter(|c| *c != '\r' && *c != '\n').collect();
            let clean_val: String = value.chars().filter(|c| *c != '\r' && *c != '\n').collect();
            head.push_str(&format!("{clean_name}: {clean_val}\r\n"));
        }
        if let Some(content_type) = content_type {
            head.push_str(&format!("Content-Type: {content_type}\r\n"));
        }
        if !payload.is_empty() || matches!(method, "POST" | "PATCH" | "PUT") {
            head.push_str(&format!("Content-Length: {}\r\n", payload.len()));
        }
        head.push_str("\r\n");

        let received = if let Some(downloads) = reuse.as_deref_mut() {
            downloads.get(host, port, &head, max)?
        } else {
            let mut stream = if allowed_host.is_some() {
                tls_connect_public(host, port, TIMEOUT)?
            } else {
                tls_connect(host, port, TIMEOUT)?
            };
            stream.write_all(head.as_bytes())?;
            stream.write_all(&payload)?;
            stream.flush()?;
            receive(&mut stream, Vec::with_capacity(8 * 1024), host, max, progress)?
        };
        if method == "GET"
            && matches!(received.response.status, 301 | 302 | 303 | 307 | 308)
            && let Some(loc) = received.location
        {
            current_url = if loc.starts_with("//") {
                format!("https:{loc}")
            } else if loc.starts_with('/') {
                if port == 443 { format!("https://{host}{loc}") } else { format!("https://{host}:{port}{loc}") }
            } else {
                loc
            };
            continue;
        }
        return Ok(received.response);
    }
    bail!("{}", tr("Demasiadas redirecciones HTTP", "Too many HTTP redirects"))
}

struct Received {
    response: Response,
    location: Option<String>,
    /// La conexión queda lista para otra petición.
    reusable: bool,
}

/// Lee una respuesta entera; `buf` es lo que ya se hubiera leído de ella.
fn receive(
    stream: &mut impl Read,
    mut buf: Vec<u8>,
    host: &str,
    max: usize,
    progress: &mut dyn FnMut(usize, Option<usize>),
) -> Result<Received> {
    let mut chunk = [0u8; 16 * 1024];
    let mut parsed_head: Option<Head> = None;
    let mut chunks = Chunks::default();
    loop {
        if parsed_head.is_none() {
            if let Some(h) = parse_head(&buf)? {
                if h.content_length.is_some_and(|len| len > max) {
                    bail!("{}", tr("Respuesta demasiado grande", "Response too large"));
                }
                parsed_head = Some(h);
            } else if buf.len() > 64 * 1024 {
                bail!("{}", tr("Cabeceras HTTP demasiado grandes", "HTTP headers too large"));
            }
        }
        if let Some(h) = &parsed_head {
            let received = buf.len();
            let complete = chunks.consume(h, &mut buf, max)?;
            if h.location.is_none() {
                let got = if h.chunked { chunks.written } else { buf.len() - h.body_start };
                progress(h.content_length.map_or(got, |total| got.min(total)), h.content_length);
            }
            if let Some((response, end)) = complete {
                let reusable = h.keep_alive && h.status >= 200 && end == received;
                return Ok(Received { response, location: h.location.clone(), reusable });
            }
        }
        if buf.len() > max.saturating_add(64 * 1024) {
            bail!("{}", tr("Respuesta demasiado grande", "Response too large"));
        }
        match stream.read(&mut chunk) {
            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            // Muchos servidores cierran sin close_notify: es el fin del cuerpo.
            Err(e) if e.kind() != std::io::ErrorKind::UnexpectedEof => {
                return Err(e).with_context(|| trf!("Error leyendo de {host}", "Error reading from {host}"));
            }
            _ => {
                let response = parse_response_eof(parsed_head.as_ref(), &buf, max)?;
                return Ok(Received { response, location: parsed_head.and_then(|h| h.location), reusable: false });
            }
        }
    }
}

struct Head {
    status: u16,
    body_start: usize,
    content_length: Option<usize>,
    chunked: bool,
    location: Option<String>,
    /// El servidor no cierra la conexión tras la respuesta.
    keep_alive: bool,
}

fn parse_head(buf: &[u8]) -> Result<Option<Head>> {
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else { return Ok(None) };
    let text = std::str::from_utf8(&buf[..end]).context(tr("Cabeceras HTTP no válidas", "Invalid HTTP headers"))?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!(trf!("Respuesta HTTP no válida: {status_line}", "Invalid HTTP response: {status_line}")))?;
    let (mut content_length, mut has_te, mut chunked, mut location) = (None, false, false, None);
    let mut keep_alive = status_line.starts_with("HTTP/1.1 ");
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let parsed: usize = value.parse().context(tr("Content-Length inválido", "Invalid Content-Length"))?;
            if let Some(prev) = content_length
                && prev != parsed
            {
                bail!("{}", tr("Content-Length conflictivo", "Conflicting Content-Length"));
            }
            content_length = Some(parsed);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            has_te = true;
            chunked |= value.to_ascii_lowercase().contains("chunked");
        } else if name.eq_ignore_ascii_case("location") && !value.is_empty() {
            if value.bytes().any(|b| b <= 0x20 || b == 0x7F) {
                bail!("{}", tr("Cabecera Location no válida", "Invalid Location header"));
            }
            location = Some(value.to_string());
        } else if name.eq_ignore_ascii_case("connection") && value.to_ascii_lowercase().contains("close") {
            keep_alive = false;
        }
    }
    if has_te && (!chunked || content_length.is_some()) {
        bail!("{}", tr("Cabeceras HTTP ambiguas", "Ambiguous HTTP framing headers"));
    }
    Ok(Some(Head { status, body_start: end + 4, content_length, chunked, location, keep_alive }))
}

/// Cursores absolutos del cuerpo chunked. Compacta cada trozo una sola vez
/// sobre la parte ya leída del búfer, sin conservar una segunda copia.
#[derive(Default)]
struct Chunks {
    cursor: usize,
    scan: usize,
    written: usize,
    pending: Option<usize>,
    trailers: bool,
}

impl Chunks {
    /// La posición final permite decidir si se puede reutilizar la conexión.
    fn consume(&mut self, head: &Head, buf: &mut Vec<u8>, max: usize) -> Result<Option<(Response, usize)>> {
        let status = head.status;
        let start = head.body_start;
        if matches!(status, 100..=199 | 204 | 304) {
            return Ok(Some((Response { status, body: Vec::new() }, start)));
        }
        if !head.chunked {
            return Ok(head.content_length.filter(|&len| len <= buf.len() - start).map(|len| {
                (Response { status, body: buf[start..start + len].to_vec() }, start + len)
            }));
        }
        self.cursor = self.cursor.max(start);
        loop {
            if let Some(size) = self.pending {
                let Some(end) = self.cursor.checked_add(size).and_then(|n| n.checked_add(2)) else {
                    bail!("{}", tr("Respuesta demasiado grande", "Response too large"));
                };
                if end > buf.len() { return Ok(None); }
                if &buf[end - 2..end] != b"\r\n" {
                    bail!("{}", tr("Trozo HTTP mal terminado", "HTTP chunk not properly terminated"));
                }
                buf.copy_within(self.cursor..end - 2, self.written);
                self.written += size;
                self.cursor = end;
                self.pending = None;
            }
            self.scan = self.scan.max(self.cursor);
            let Some(offset) = buf[self.scan..].windows(2).position(|w| w == b"\r\n") else {
                // El último byte puede ser el CR de una línea partida.
                self.scan = self.cursor.max(buf.len().saturating_sub(1));
                if buf.len() - self.cursor > 64 * 1024 {
                    bail!("{}", tr("Cabeceras HTTP demasiado grandes", "HTTP headers too large"));
                }
                return Ok(None);
            };
            let end = self.scan + offset;
            let line = &buf[self.cursor..end];
            self.cursor = end + 2;
            if self.trailers {
                if line.is_empty() {
                    let mut body = std::mem::take(buf);
                    body.truncate(self.written);
                    return Ok(Some((Response { status, body }, self.cursor)));
                }
                if !line.contains(&b':') {
                    bail!("{}", tr("Cabeceras HTTP no válidas", "Invalid HTTP headers"));
                }
                continue;
            }
            let size = line.split(|&b| b == b';').next().unwrap_or_default();
            let size = std::str::from_utf8(size).ok().map(str::trim)
                .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|s| usize::from_str_radix(s, 16).ok())
                .ok_or_else(|| anyhow!(tr("Tamaño de trozo inválido", "Invalid chunk size")))?;
            if size > max - self.written {
                bail!("{}", tr("Respuesta demasiado grande", "Response too large"));
            }
            if size == 0 {
                self.trailers = true;
            } else {
                self.pending = Some(size);
            }
        }
    }
}

#[cfg(test)]
fn parse_response(buf: &[u8]) -> Result<Option<Response>> {
    let Some(head) = parse_head(buf)? else { return Ok(None) };
    Ok(Chunks::default().consume(&head, &mut buf.to_vec(), MAX_RESPONSE)?.map(|(r, _)| r))
}

fn parse_response_eof(head: Option<&Head>, buf: &[u8], max: usize) -> Result<Response> {
    let head = head.ok_or_else(|| anyhow!(tr("La conexión se cerró antes de recibir la respuesta", "The connection closed before the response arrived")))?;
    if head.chunked || head.content_length.is_some() {
        bail!("{}", tr("La conexión se cerró a mitad de la respuesta", "The connection closed in the middle of the response"));
    }
    if buf.len() - head.body_start > max {
        bail!("{}", tr("Respuesta demasiado grande", "Response too large"));
    }
    Ok(Response { status: head.status, body: buf[head.body_start..].to_vec() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_urls() {
        assert_eq!(split_url("https://api.twitch.tv/helix/users?id=1").unwrap(), ("api.twitch.tv", 443, "/helix/users?id=1"));
        assert_eq!(split_url("https://localhost:8443").unwrap(), ("localhost", 8443, "/"));
        assert_eq!(split_url("https://api.twitch.tv/a#frag").unwrap(), ("api.twitch.tv", 443, "/a"));
        assert!(split_url("http://api.twitch.tv/").is_err());
        assert!(split_url("https://api.twitch.tv/a\r\nX-Injected: 1").is_err());
        assert!(split_url("https://api.twitch.tv/a b").is_err());
        assert!(split_url("https://user@api.twitch.tv/a").is_err());
        assert!(split_url("https://api.twitch.tv:0/a").is_err());
    }

    #[test]
    fn rejects_control_chars_in_location() {
        let raw = b"HTTP/1.1 302 Found\r\nLocation: /ok bad\r\nContent-Length: 0\r\n\r\n";
        assert!(parse_head(raw).is_err());
    }

    #[test]
    fn rejects_ambiguous_framing_and_non_public_ips() {
        assert!(parse_head(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Length: 5\r\n\r\n").is_err());
        assert!(parse_head(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 4\r\n\r\n").is_err());
        assert!(parse_head(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n").is_err());
        assert!(parse_head(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Length: 4\r\n\r\n").is_ok());

        use std::net::IpAddr;
        assert!(is_public_ip("1.1.1.1".parse::<IpAddr>().unwrap()));
        assert!(!is_public_ip("127.0.0.1".parse::<IpAddr>().unwrap()));
        assert!(!is_public_ip("10.0.0.1".parse::<IpAddr>().unwrap()));
        assert!(!is_public_ip("169.254.169.254".parse::<IpAddr>().unwrap()));
        assert!(!is_public_ip("100.64.0.1".parse::<IpAddr>().unwrap()));
        assert!(!is_public_ip("::1".parse::<IpAddr>().unwrap()));
        assert!(!is_public_ip("::ffff:127.0.0.1".parse::<IpAddr>().unwrap()));
    }

    #[test]
    fn encodes_forms() {
        assert_eq!(encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
        assert_eq!(form(&[("scope", "chat:read chat:edit"), ("id", "x")]), "scope=chat%3Aread%20chat%3Aedit&id=x");
    }

    #[test]
    fn decodes_redirect_query() {
        let params = query_params("/?state=abc&code=4%2F0AQ-x_y&scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fyoutube+x");
        assert_eq!(params[0], ("state".into(), "abc".into()));
        assert_eq!(params[1], ("code".into(), "4/0AQ-x_y".into()));
        assert_eq!(params[2].1, "https://www.googleapis.com/auth/youtube x");
        assert_eq!(decode("100%"), "100%");
    }

    #[test]
    fn parses_content_length() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhel";
        assert!(parse_response(raw).unwrap().is_none());
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
        let r = parse_response(raw).unwrap().unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"hello"[..]));
    }

    #[test]
    fn only_transient_http_errors_retry() {
        for (status, retry) in [(403, false), (404, false), (408, true), (429, true), (503, true)] {
            let error = downloaded(Response { status, body: Vec::new() }).unwrap_err();
            assert_eq!(retry_download(&error), retry);
        }
    }

    #[test]
    fn parses_chunked() {
        let raw = b"HTTP/1.1 400 Bad Request\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5;x=1\r\npedia\r\n";
        assert!(parse_response(raw).unwrap().is_none());
        let mut full = raw.to_vec();
        full.extend_from_slice(b"0\r\n\r\n");
        let r = parse_response(&full).unwrap().unwrap();
        assert_eq!((r.status, r.body.as_slice()), (400, &b"Wikipedia"[..]));
    }

    #[test]
    fn fragmented_chunks_resume_and_consume_trailers() {
        let header = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        let head = parse_head(header).unwrap().unwrap();
        let data = b"2;x=1\r\nab\r\n3\r\ncde\r\n0\r\nX-Test: yes\r\n\r\n";
        let mut buf = header.to_vec();
        let mut chunks = Chunks::default();
        for (i, &byte) in data.iter().enumerate() {
            buf.push(byte);
            let prev = chunks.cursor;
            let result = chunks.consume(&head, &mut buf, 5).unwrap();
            assert!(chunks.cursor >= prev);
            if i + 1 == data.len() {
                let (response, end) = result.unwrap();
                assert_eq!(response.body, b"abcde");
                assert_eq!(end, header.len() + data.len());
            } else {
                assert!(result.is_none());
            }
        }
        for bad in ["1\r\nx!!", "0\r\nX: y\r\n", "ffffffffffffffff\r\n", "3\r\nabc\r\n3\r\n"] {
            assert!(receive(&mut bad.as_bytes(), header.to_vec(), "test", 5, &mut |_, _| {}).is_err());
        }
    }

    #[test]
    fn no_content_and_eof() {
        let r = parse_response(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap().unwrap();
        assert_eq!(r.status, 204);
        assert!(parse_response(b"HTTP/1.1 200 OK\r\n\r\n{}").unwrap().is_none());
        assert_eq!(receive(&mut &b"HTTP/1.1 200 OK\r\n\r\n{}"[..], Vec::new(), "test", MAX_RESPONSE, &mut |_, _| {}).unwrap().response.body, b"{}");
    }

    #[test]
    fn error_messages() {
        let r = Response { status: 400, body: br#"{"status":400,"message":"authorization_pending"}"#.to_vec() };
        assert_eq!(r.error_message(), "authorization_pending");
    }
}

#[cfg(test)]
mod reuse_tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::Mutex;

    impl Link for TcpStream {
        fn idle(&mut self) -> bool {
            self.set_nonblocking(true).unwrap();
            let idle = self.peek(&mut [0]).is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock);
            self.set_nonblocking(false).unwrap();
            idle
        }

        fn set_timeout(&self, timeout: Duration) -> std::io::Result<()> {
            self.set_read_timeout(Some(timeout))
        }
    }

    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nfoto";

    /// Lee una petición y devuelve su ruta; `None` si el cliente cerró.
    fn read_request(stream: &mut impl Read) -> Option<String> {
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).ok()? == 0 {
                return None;
            }
            head.push(byte[0]);
        }
        Some(String::from_utf8(head).unwrap().split(' ').nth(1).unwrap().to_string())
    }

    /// Servidor que en cada conexión da sus respuestas, una por petición, y cierra.
    /// Una vacía cierra al recibir la petición. Anota (conexión, ruta).
    fn serve(connections: &'static [&'static [&'static str]]) -> (u16, Arc<Mutex<Vec<(usize, String)>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for (n, responses) in connections.iter().enumerate() {
                let (mut stream, _) = listener.accept().unwrap();
                for response in *responses {
                    let Some(path) = read_request(&mut stream) else { break };
                    log.lock().unwrap().push((n, path));
                    stream.write_all(response.as_bytes()).unwrap();
                }
            }
        });
        (port, seen)
    }

    fn plain() -> Downloads<TcpStream> {
        Downloads { connect: |_, port| Ok(TcpStream::connect(("127.0.0.1", port))?), kept: Vec::new() }
    }

    fn requests(seen: &Mutex<Vec<(usize, String)>>) -> Vec<(usize, String)> {
        seen.lock().unwrap().clone()
    }

    fn paths(expected: &[(usize, &str)]) -> Vec<(usize, String)> {
        expected.iter().map(|(n, path)| (*n, path.to_string())).collect()
    }

    #[test]
    fn downloads_from_the_same_server_share_the_connection() {
        const CHUNKED: &str = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nfoto\r\n0\r\n\r\n";
        const MOVED: &str = "HTTP/1.1 302 Found\r\nLocation: /b\r\nContent-Length: 0\r\n\r\n";
        const MISSING: &str = "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\n\r\nno";
        let (port, seen) = serve(&[&[OK, CHUNKED, MOVED, OK, MISSING, OK]]);
        let mut downloads = plain();
        let url = |path: &str| format!("https://localhost:{port}{path}");
        for path in ["/1", "/2", "/a"] {
            assert_eq!(downloads.download(&url(path)).unwrap(), b"foto", "{path}");
        }
        assert!(downloads.download(&url("/x")).is_err());
        assert_eq!(downloads.download(&url("/3")).unwrap(), b"foto");
        assert_eq!(requests(&seen), paths(&[(0, "/1"), (0, "/2"), (0, "/a"), (0, "/b"), (0, "/x"), (0, "/3")]));
    }

    /// Cualquier duda sobre la conexión guardada acaba en una nueva, nunca en
    /// una descarga fallida ni en la imagen de otra petición.
    #[test]
    fn an_unusable_connection_is_replaced() {
        for first in [
            // El servidor avisa de que cierra, o cierra sin avisar.
            &["HTTP/1.1 200 OK\r\nConnection: Close\r\nContent-Length: 4\r\n\r\nfoto", OK] as &'static [&'static str],
            &[OK],
            // Cierra justo al recibir la siguiente petición.
            &[OK, ""],
            // No se sabe dónde acaba, o llega algo de más.
            &["HTTP/1.0 200 OK\r\nContent-Length: 4\r\n\r\nfoto", OK],
            &["HTTP/1.1 200 OK\r\n\r\nfoto"],
            &["HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nfotoHTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nmala", OK],
            &["HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nfoto\r\n0\r\n\r\nmala", OK],
        ] {
            let (port, seen) = serve(Box::leak(Box::new([first, &[OK]])));
            let mut downloads = plain();
            assert_eq!(downloads.download(&format!("https://localhost:{port}/1")).unwrap(), b"foto", "{first:?}");
            assert_eq!(downloads.download(&format!("https://localhost:{port}/2")).unwrap(), b"foto", "{first:?}");
            assert_eq!(requests(&seen).last(), Some(&(1, "/2".to_string())), "{first:?}");
        }
    }

    #[test]
    fn unused_connections_expire_and_servers_do_not_mix() {
        let mut downloads = plain();
        assert_eq!(downloads.deadline(), None);
        let (a, seen_a) = serve(&[&[OK, OK], &[OK]]);
        let (b, seen_b) = serve(&[&[OK, OK]]);
        for port in [a, b, a, b] {
            downloads.download(&format!("https://localhost:{port}/")).unwrap();
        }
        assert_eq!((requests(&seen_a), requests(&seen_b)), (paths(&[(0, "/"), (0, "/")]), paths(&[(0, "/"), (0, "/")])));
        assert_eq!(downloads.kept.len(), KEPT_SERVERS);
        // Con un tercero se suelta la que lleva más sin usarse.
        let (c, _) = serve(&[&[OK]]);
        downloads.download(&format!("https://localhost:{c}/")).unwrap();
        assert_eq!(downloads.kept.iter().map(|k| k.port).collect::<Vec<_>>(), [c, b]);

        let deadline = downloads.deadline().unwrap();
        assert!(deadline > Instant::now() + KEEP / 2 && deadline <= Instant::now() + KEEP);
        downloads.kept[1].expires = Instant::now();
        downloads.expire();
        assert_eq!(downloads.kept.iter().map(|k| k.port).collect::<Vec<_>>(), [c]);
    }

    #[test]
    fn download_trusted_blocks_disallowed_initial_and_redirect_hosts() {
        let (port, _) = serve(&[&[
            "HTTP/1.1 302 Found\r\nLocation: https://evil.example/img.png\r\nContent-Length: 0\r\n\r\n",
        ]]);
        let mut downloads = plain();
        assert!(downloads.download_trusted("https://evil.example/x.png", |h| h == "localhost").is_err());
        assert!(
            downloads
                .download_trusted(&format!("https://localhost:{port}/start"), |h| h == "localhost")
                .is_err()
        );
    }

    #[test]
    fn cross_port_redirect_strips_authorization_header() {
        let listener_b = TcpListener::bind("127.0.0.1:0").unwrap();
        let port_b = listener_b.local_addr().unwrap().port();
        let listener_a = TcpListener::bind("127.0.0.1:0").unwrap();
        let port_a = listener_a.local_addr().unwrap().port();
        let seen_b = Arc::new(Mutex::new(String::new()));
        let seen_b_t = seen_b.clone();
        std::thread::spawn(move || {
            let (mut s, _) = listener_a.accept().unwrap();
            let _ = read_request(&mut s);
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: https://localhost:{port_b}/next\r\nContent-Length: 0\r\n\r\n"
            );
            s.write_all(resp.as_bytes()).unwrap();
        });
        std::thread::spawn(move || {
            let (mut s, _) = listener_b.accept().unwrap();
            let mut head = Vec::new();
            let mut byte = [0];
            while !head.ends_with(b"\r\n\r\n") {
                if s.read(&mut byte).unwrap() == 0 {
                    break;
                }
                head.push(byte[0]);
            }
            *seen_b_t.lock().unwrap() = String::from_utf8_lossy(&head).into_owned();
            s.write_all(OK.as_bytes()).unwrap();
        });
        let mut downloads = plain();
        let resp = fetch(
            Some(&mut downloads),
            "GET",
            &format!("https://localhost:{port_a}/start"),
            &[("Authorization", "Bearer secret-token")],
            Body::None,
            MAX_RESPONSE,
            None,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(resp.body, b"foto");
        let head_b = seen_b.lock().unwrap();
        assert!(!head_b.to_ascii_lowercase().contains("authorization"), "leaked auth across ports: {head_b}");
    }

    /// Certificado de usar y tirar para «localhost».
    fn certificate() -> (rustls::pki_types::CertificateDer<'static>, rustls::pki_types::PrivateKeyDer<'static>) {
        use rustls::pki_types::pem::PemObject;
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| dir.path().join(name);
        std::fs::write(file("conf"), "[req]\ndistinguished_name=dn\nx509_extensions=ext\n[dn]\n[ext]\nsubjectAltName=DNS:localhost\n").unwrap();
        // En Windows no viene con el sistema: se usa el que haya en el PATH.
        let openssl = if cfg!(windows) { "openssl" } else { "/usr/bin/openssl" };
        let made = std::process::Command::new(openssl)
            .args(["req", "-x509", "-nodes", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-pkeyopt", "ec_param_enc:named_curve", "-days", "2", "-subj", "/CN=localhost"])
            .arg("-config").arg(file("conf")).arg("-keyout").arg(file("key")).arg("-out").arg(file("cert"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        (PemObject::from_pem_file(file("cert")).unwrap(), PemObject::from_pem_file(file("key")).unwrap())
    }

    /// Con TLS de verdad: las claves de sesión que manda el servidor no estorban,
    /// y se nota que cierra (con aviso de TLS o sin él).
    #[test]
    fn tls_connections_are_reused_until_the_server_closes_them() {
        static CLIENT: std::sync::OnceLock<Arc<rustls::ClientConfig>> = std::sync::OnceLock::new();
        let (cert, key) = certificate();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.clone()).unwrap();
        CLIENT.set(Arc::new(rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth())).unwrap();
        let config = Arc::new(rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![cert], key).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (closed_tx, closed) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut served = Vec::new();
            for polite in [true, false, true] {
                let (sock, _) = listener.accept().unwrap();
                let mut stream = rustls::StreamOwned::new(rustls::ServerConnection::new(config.clone()).unwrap(), sock);
                let mut count = 0;
                while count < 3 && read_request(&mut stream).is_some() {
                    // El cuerpo ocupa varios registros de TLS.
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 50000\r\n\r\n").unwrap();
                    stream.write_all(&[b'x'; 50_000]).unwrap();
                    stream.flush().unwrap();
                    count += 1;
                }
                served.push(count);
                if polite {
                    stream.conn.send_close_notify();
                    let _ = stream.flush();
                }
                drop(stream);
                let _ = closed_tx.send(());
            }
            served
        });
        let mut downloads = Downloads {
            connect: |_, port| tls_connect_with(CLIENT.get().unwrap().clone(), "localhost", port, TIMEOUT, false),
            kept: Vec::new(),
        };
        for n in 0..7 {
            assert_eq!(downloads.download(&format!("https://localhost:{port}/{n}")).unwrap(), [b'x'; 50_000], "{n}");
            if n % 3 == 2 {
                closed.recv().unwrap();
            }
        }
        drop(downloads);
        assert_eq!(server.join().unwrap(), [3, 3, 1]);
    }
}

#[cfg(test)]
mod network_tests {
    use super::*;

    /// `cargo test -- --ignored twitch_endpoints` (necesita red).
    #[test]
    #[ignore]
    fn twitch_endpoints() {
        let r = request("POST", "https://id.twitch.tv/oauth2/device", &[], Body::Form(form(&[("client_id", "x"), ("scopes", "chat:read")]))).unwrap();
        println!("device: {} {}", r.status, r.error_message());
        assert_eq!(r.status / 100, 4);
        let r = request("GET", "https://id.twitch.tv/oauth2/validate", &[("Authorization", "OAuth nope")], Body::None).unwrap();
        println!("validate: {} {}", r.status, r.error_message());
        assert_eq!(r.status, 401);
        let r = request("GET", "https://api.twitch.tv/helix/users", &[("Client-Id", "x")], Body::None).unwrap();
        println!("helix: {} {}", r.status, r.error_message());
        assert_eq!(r.status, 401);
        // Insignia «broadcaster» del CDN de Twitch.
        let png = download_trusted(
            "https://static-cdn.jtvnw.net/badges/v1/5527c58c-fb7d-422d-b71b-f309dcb85cc1/2",
            |h| h == "static-cdn.jtvnw.net",
        )
        .unwrap();
        println!("badge: {} bytes", png.len());
        assert!(png.starts_with(b"\x89PNG"));
    }
}
