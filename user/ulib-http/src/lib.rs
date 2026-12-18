//! HTTP/1.1 over the network server's TCP connections, and HTTPS through
//! rustls (unbuffered, so no `std`) with ring's cryptography: what fetch
//! and tpkg share.
//!
//! A GET resolves the URL's host, connects, sends the request and reads
//! until the response is whole (its Content-Length, its last chunk, or the
//! end of the connection). Over `https:` the server's certificate is
//! checked against [`Roots`], for the CMOS clock's time and the URL's host.
#![no_std]

extern crate alloc;

mod shim;

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use rustls::client::UnbufferedClientConnection;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::unbuffered::{AppDataRecord, ConnectionState, EncodeError, EncryptError, UnbufferedStatus};
use rustls::{ClientConfig, RootCertStore};
use ulib::proto::net::{ShowIp, parse_ip};
use ulib::*;

pub type Res<T> = core::result::Result<T, String>;

/// The largest response kept.
pub const MAX_BODY: usize = 32 << 20;
/// How long a read may wait for the server.
const READ_MS: u64 = 30_000;
/// The memory object the bytes go through: what one SEND_MEM or RECV_MEM
/// moves at most.
const WINDOW: u64 = 64 * 1024;

/// The entropy driver, for random numbers on a CPU without RDRAND.
pub fn use_rng(h: u64) {
    shim::RNG.store(h, Ordering::Relaxed);
}

/// My handle `argN` (spawn's extra handles) that speaks `protocol`: the
/// `nth` one, counting from 0.
///
/// A program started by glaze's permission popup, or by the shell, gets
/// its handles by what they mean instead (`ulib::permission`, `root`): the
/// first of each is found that way before looking at `argN`.
pub fn arg_handle(protocol: &str, nth: usize) -> u64 {
    let named = match (protocol, nth) {
        ("net", 0) => permission("network").unwrap_or(0),
        ("rng", 0) => permission("random").unwrap_or(0),
        ("fs", 0) => handle("root"),
        ("fs", 1) => permission("disk").unwrap_or(0),
        _ => 0,
    };
    if named != 0 {
        return named;
    }
    let mut seen = 0;
    for i in 1..=8u8 {
        let mut name = String::from("arg");
        name.push((b'0' + i) as char);
        let h = handle(&name);
        if h == 0 {
            break;
        }
        let mut hi = HandleInfo::default();
        if handle_info(h, &mut hi) == 0 {
            let p = hi.protocol.split(|&c| c == 0).next().unwrap_or(&[]);
            if p == protocol.as_bytes() {
                if seen == nth {
                    return h;
                }
                seen += 1;
            }
        }
    }
    0
}

// --- Trust and time --------------------------------------------------------------

#[derive(Debug)]
struct Clock;

impl rustls::time_provider::TimeProvider for Clock {
    fn current_time(&self) -> Option<UnixTime> {
        let mut si = SysInfo::default();
        sysinfo(&mut si);
        if si.rtc_ns == 0 || si.rtc_secs < 0 {
            return None; // no clock: no certificate can be checked
        }
        let ns = si.uptime_ns.saturating_sub(si.rtc_ns);
        let secs = si.rtc_secs as u64 + ns / 1_000_000_000;
        Some(UnixTime::since_unix_epoch(core::time::Duration::from_secs(secs)))
    }
}

/// Which certificate authorities to trust.
pub enum Roots<'a> {
    /// The web's (webpki-roots).
    Web,
    /// Only those in a PEM file (`what` names it in errors).
    Pem { pem: &'a [u8], what: &'a str },
}

/// A TLS client configuration trusting `roots`.
pub fn tls_config(roots: Roots) -> Res<Arc<ClientConfig>> {
    let roots = match roots {
        Roots::Web => RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() },
        Roots::Pem { pem, what } => {
            let mut roots = RootCertStore::empty();
            for cert in CertificateDer::pem_slice_iter(pem) {
                let cert = cert.map_err(|e| format!("{}: {:?}", what, e))?;
                roots.add(cert).map_err(|e| format!("{}: {}", what, e))?;
            }
            if roots.is_empty() {
                return Err(format!("{}: no certificates in it", what));
            }
            roots
        }
    };
    // ring's provider: rustls marks it deprecated only because it has no
    // post-quantum key exchange (aws-lc-rs has, but is far more C to port).
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_details(provider, Arc::new(Clock))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS: {}", e))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

// --- A TCP connection -------------------------------------------------------------

struct Tcp {
    conn: u64,
    mem: u64,
    window: &'static mut [u8],
}

impl Tcp {
    fn open(net: u64, ip: u32, port: u16) -> Res<Tcp> {
        let conn = proto::net::connect(net, ip, port, 0).map_err(|e| format!("connect to {}:{}: {}", ShowIp(ip), port, e.detail()))?;
        let mem = mem_create(WINDOW / 4096);
        if is_err(mem) {
            let _ = proto::net::close(conn);
            handle_close(conn);
            return Err(format!("no memory for a buffer ({})", err_name(mem)));
        }
        let va = mem_map(mem);
        if is_err(va) {
            return Err(format!("can't map the buffer ({})", err_name(va)));
        }
        let window = unsafe { core::slice::from_raw_parts_mut(va as *mut u8, WINDOW as usize) };
        Ok(Tcp { conn, mem, window })
    }

    fn send(&mut self, mut data: &[u8]) -> Res<()> {
        while !data.is_empty() {
            let n = data.len().min(WINDOW as usize);
            self.window[..n].copy_from_slice(&data[..n]);
            let sent = proto::net::send_mem(self.conn, self.mem, 0, n as u64).map_err(|e| format!("send: {}", e.detail()))?;
            data = &data[sent as usize..];
        }
        Ok(())
    }

    /// Bytes that arrived; 0 at the end.
    fn recv(&mut self, buf: &mut [u8]) -> Res<usize> {
        let want = buf.len().min(WINDOW as usize) as u64;
        let n = proto::net::recv_mem(self.conn, self.mem, 0, want, READ_MS).map_err(|e| match e.code {
            E_TIMEOUT => String::from("the server sent nothing for 30 s"),
            _ => format!("receive: {}", e.detail()),
        })? as usize;
        buf[..n].copy_from_slice(&self.window[..n]);
        Ok(n)
    }
}

impl Drop for Tcp {
    fn drop(&mut self) {
        mem_unmap(self.window.as_ptr() as u64);
        handle_close(self.mem);
        let _ = proto::net::close(self.conn);
        handle_close(self.conn);
    }
}

// --- One exchange: the request out, everything the server sends back ------------

fn too_big(resp: &[u8]) -> Res<()> {
    if resp.len() > MAX_BODY { Err(format!("the response is larger than {} MiB", MAX_BODY >> 20)) } else { Ok(()) }
}

/// Over plain TCP: until the response is whole or the server closes.
fn exchange_plain(tcp: &mut Tcp, request: &[u8]) -> Res<Vec<u8>> {
    tcp.send(request)?;
    let mut resp = Vec::new();
    let mut buf = vec![0u8; WINDOW as usize];
    loop {
        if complete(&resp) {
            return Ok(resp);
        }
        let n = tcp.recv(&mut buf)?;
        if n == 0 {
            return Ok(resp);
        }
        resp.extend_from_slice(&buf[..n]);
        too_big(&resp)?;
    }
}

/// Over TLS: rustls's unbuffered client turns the bytes that arrive into
/// states, each saying what it needs: bytes to send, more bytes in, or
/// application data to hand over.
fn exchange_tls(tcp: &mut Tcp, config: Arc<ClientConfig>, host: &str, request: &[u8]) -> Res<Vec<u8>> {
    let name = ServerName::try_from(String::from(host)).map_err(|_| format!("'{}' is not a host name", host))?;
    let mut conn = UnbufferedClientConnection::new(config, name).map_err(|e| format!("TLS: {}", e))?;
    let mut incoming = vec![0u8; 32 * 1024];
    let mut used = 0;
    let mut outgoing = vec![0u8; 32 * 1024];
    let mut out_used = 0;
    let mut resp = Vec::new();
    let mut sent = false;
    let mut handshake_done = false;
    loop {
        let UnbufferedStatus { mut discard, state } = conn.process_tls_records(&mut incoming[..used]);
        let mut need_read = false;
        let mut done = false;
        match state.map_err(|e| format!("TLS: {}", e))? {
            ConnectionState::ReadTraffic(mut r) => {
                while let Some(rec) = r.next_record() {
                    let AppDataRecord { discard: d, payload } = rec.map_err(|e| format!("TLS: {}", e))?;
                    discard += d;
                    resp.extend_from_slice(payload);
                }
                too_big(&resp)?;
            }
            ConnectionState::EncodeTlsData(mut e) => loop {
                match e.encode(&mut outgoing[out_used..]) {
                    Ok(n) => {
                        out_used += n;
                        break;
                    }
                    Err(EncodeError::InsufficientSize(s)) => outgoing.resize(out_used + s.required_size, 0),
                    Err(e) => return Err(format!("TLS: {}", e)),
                }
            },
            ConnectionState::TransmitTlsData(t) => {
                tcp.send(&outgoing[..out_used])?;
                out_used = 0;
                t.done();
            }
            ConnectionState::BlockedHandshake => need_read = true,
            ConnectionState::WriteTraffic(mut w) => {
                handshake_done = true;
                if !sent {
                    let n = loop {
                        match w.encrypt(request, &mut outgoing[out_used..]) {
                            Ok(n) => break n,
                            Err(EncryptError::InsufficientSize(s)) => outgoing.resize(out_used + s.required_size, 0),
                            Err(e) => return Err(format!("TLS: {}", e)),
                        }
                    };
                    tcp.send(&outgoing[out_used..out_used + n])?;
                    sent = true;
                } else if complete(&resp) {
                    done = true;
                } else {
                    need_read = true;
                }
            }
            ConnectionState::PeerClosed | ConnectionState::Closed => done = true,
            _ => return Err(String::from("TLS: an unexpected state")),
        }
        incoming.copy_within(discard..used, 0);
        used -= discard;
        if done {
            return Ok(resp);
        }
        if need_read {
            if used == incoming.len() {
                incoming.resize(incoming.len() * 2, 0);
            }
            let n = tcp.recv(&mut incoming[used..])?;
            if n == 0 {
                // Closed without TLS's close_notify: a truncation attack,
                // unless HTTP says the response is whole.
                if handshake_done && complete(&resp) {
                    return Ok(resp);
                }
                return Err(String::from(if handshake_done { "the server closed the connection early" } else { "the server closed the connection during the handshake" }));
            }
            used += n;
        }
    }
}

// --- HTTP ---------------------------------------------------------------------------

pub struct Url<'a> {
    pub tls: bool,
    pub host: &'a str,
    pub port: u16,
    pub path: &'a str,
}

pub fn parse_url(url: &str) -> Res<Url<'_>> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("'{}': only http:// and https:// URLs", url));
    };
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| format!("bad port '{}'", p))?),
        None => (hostport, if tls { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(format!("'{}': no host", url));
    }
    Ok(Url { tls, host, port, path })
}

pub struct Response {
    pub status: u32,
    pub reason: String,
    pub head: String,
    pub body: Vec<u8>,
    pub location: Option<String>,
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|l| {
        let (n, v) = l.split_once(':')?;
        n.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// Whether `resp` holds a whole response by its own account (a length, or
/// a last chunk), so the end of the connection isn't needed.
fn complete(resp: &[u8]) -> bool {
    let Some(end) = find(resp, b"\r\n\r\n") else { return false };
    let Ok(head) = core::str::from_utf8(&resp[..end]) else { return false };
    let body = &resp[end + 4..];
    if let Some(n) = header(head, "content-length").and_then(|v| v.parse::<usize>().ok()) {
        return body.len() >= n;
    }
    if header(head, "transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        return dechunk(body).is_some();
    }
    false
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// A chunked body's bytes, if all of it is there.
fn dechunk(mut b: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = find(b, b"\r\n")?;
        let size = core::str::from_utf8(&b[..eol]).ok()?.split(';').next()?.trim();
        let n = usize::from_str_radix(size, 16).ok()?;
        b = &b[eol + 2..];
        if n == 0 {
            return Some(out);
        }
        if b.len() < n + 2 {
            return None;
        }
        out.extend_from_slice(&b[..n]);
        b = &b[n + 2..];
    }
}

fn parse_response(resp: Vec<u8>) -> Res<Response> {
    let end = find(&resp, b"\r\n\r\n").ok_or("the response has no end of its headers")?;
    let head = String::from(core::str::from_utf8(&resp[..end]).map_err(|_| "the response's headers aren't text")?);
    let status_line = head.lines().next().unwrap_or("");
    let mut parts = status_line.splitn(3, ' ');
    let (Some(version), Some(code)) = (parts.next(), parts.next()) else { return Err(format!("not an HTTP response: '{}'", status_line)) };
    if !version.starts_with("HTTP/1.") {
        return Err(format!("not an HTTP/1 response: '{}'", status_line));
    }
    let status = code.parse::<u32>().map_err(|_| format!("bad status '{}'", code))?;
    let reason = String::from(parts.next().unwrap_or(""));
    let raw = &resp[end + 4..];
    let body = if header(&head, "transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        dechunk(raw).ok_or("the chunked body is cut short")?
    } else if let Some(n) = header(&head, "content-length").and_then(|v| v.parse::<usize>().ok()) {
        if raw.len() < n {
            return Err(format!("the body is cut short: {} of {} bytes", raw.len(), n));
        }
        raw[..n].to_vec()
    } else {
        raw.to_vec()
    };
    let location = header(&head, "location").map(String::from);
    Ok(Response { status, reason, head, body, location })
}

/// One GET of `url` (no redirects followed).
pub fn get(net: u64, config: &Arc<ClientConfig>, url: &Url) -> Res<Response> {
    let ip = match parse_ip(url.host) {
        Some(ip) => ip,
        None => match proto::net::resolve(net, url.host) {
            Ok((a, n)) if n > 0 => a[0],
            Ok(_) => return Err(format!("{}: no address", url.host)),
            Err(e) => return Err(format!("{}: {}", url.host, e.detail())),
        },
    };
    let default = if url.tls { 443 } else { 80 };
    let host = if url.port == default { String::from(url.host) } else { format!("{}:{}", url.host, url.port) };
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: kiln-fetch/0.1\r\nAccept: */*\r\nConnection: close\r\n\r\n",
        url.path, host
    );
    let mut tcp = Tcp::open(net, ip, url.port)?;
    let resp = if url.tls {
        exchange_tls(&mut tcp, config.clone(), url.host, request.as_bytes())?
    } else {
        exchange_plain(&mut tcp, request.as_bytes())?
    };
    parse_response(resp)
}

/// A redirect's target, made absolute from `base`.
pub fn redirect(base: &Url, loc: &str) -> String {
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return String::from(loc);
    }
    let scheme = if base.tls { "https" } else { "http" };
    if loc.starts_with('/') {
        format!("{}://{}:{}{}", scheme, base.host, base.port, loc)
    } else {
        let dir = base.path.rsplit_once('/').map_or("", |(d, _)| d);
        format!("{}://{}:{}{}/{}", scheme, base.host, base.port, dir, loc)
    }
}
