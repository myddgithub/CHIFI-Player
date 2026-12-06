//! Push the current local file to a UPnP MediaRenderer, and discover Chromecast.
//!
//! The player serves one file over HTTP on the LAN address facing the device,
//! then calls AVTransport `SetAVTransportURI` + `Play`. Chromecast devices are
//! found with mDNS. A Cast LOAD is attempted on the same URL. Newer Chromecasts
//! ask for device authentication first; that handshake is reported and playback
//! stays on this PC.
//!
//! SACD ISO, DSF and DFF stay on the local output.

use anyhow::{anyhow, bail, Context, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CastTarget {
    Upnp { name: String, location: String },
    Chromecast { name: String, host: String, port: u16 },
}

impl CastTarget {
    pub fn label(&self) -> &str {
        match self {
            Self::Upnp { name, .. } | Self::Chromecast { name, .. } => name,
        }
    }
}

pub fn format_cast_target(target: &CastTarget) -> String {
    match target {
        CastTarget::Upnp { name, location } => format!("upnp\t{location}\t{name}"),
        CastTarget::Chromecast { name, host, port } => format!("cc\t{host}\t{port}\t{name}"),
    }
}

pub fn parse_cast_target(raw: &str) -> Option<CastTarget> {
    let mut parts = raw.split('\t');
    match parts.next()? {
        "upnp" => {
            let location = parts.next()?.trim();
            if location.is_empty() {
                return None;
            }
            let name = parts.next().unwrap_or("").trim();
            let name = if name.is_empty() {
                location.to_string()
            } else {
                name.to_string()
            };
            Some(CastTarget::Upnp {
                name,
                location: location.to_string(),
            })
        }
        "cc" => {
            let host = parts.next()?.trim();
            let port: u16 = parts.next()?.trim().parse().ok()?;
            if host.is_empty() || port == 0 {
                return None;
            }
            let name = parts.next().unwrap_or("").trim();
            let name = if name.is_empty() {
                format!("Chromecast {host}")
            } else {
                name.to_string()
            };
            Some(CastTarget::Chromecast {
                name,
                host: host.to_string(),
                port,
            })
        }
        _ => None,
    }
}

/// SACD / DSD stay local. Missing files also stay on the local path.
pub fn local_only_reason(path: &Path) -> Option<&'static str> {
    if crate::engine::dsd::parse_sacd_path(path).is_some() {
        return Some("SACD ISO 仍在本机播放");
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if ext.eq_ignore_ascii_case("dsf") || ext.eq_ignore_ascii_case("dff") {
            return Some("DSD 文件仍在本机播放");
        }
    }
    if !path.is_file() {
        return Some("文件不在本机，改走原来的播放");
    }
    None
}

pub fn audio_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "flac" => "audio/flac",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "opus" => "audio/ogg",
        "m4a" | "mp4" | "aac" => "audio/mp4",
        "aif" | "aiff" => "audio/aiff",
        "wma" => "audio/x-ms-wma",
        "ape" => "audio/x-ape",
        _ => "application/octet-stream",
    }
}

#[derive(Clone, Debug)]
struct AvEndpoint {
    control_url: String,
}

pub fn av_transport_from_xml(xml: &str, device_location: &str) -> Result<String> {
    let lower = xml.to_ascii_lowercase();
    let needle = "urn:schemas-upnp-org:service:avtransport:";
    let svc_idx = lower
        .find(needle)
        .ok_or_else(|| anyhow!("这台设备没有 AVTransport"))?;
    let window_start = xml[..svc_idx].rfind("<service").unwrap_or(svc_idx);
    let window_end = (window_start + 2500).min(xml.len());
    let window = &xml[window_start..window_end];
    let control = crate::network::xml_tag_text(window, "controlURL")
        .ok_or_else(|| anyhow!("AVTransport 没有 controlURL"))?;
    let base = crate::network::base_from_url(device_location);
    Ok(crate::network::resolve_url(&base, &control))
}

fn soap_body(inner: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body>{inner}</s:Body></s:Envelope>"
    )
}

pub fn set_uri_inner(uri: &str, title: &str, mime: &str) -> String {
    let meta = didl_metadata(title, uri, mime);
    format!(
        "<u:SetAVTransportURI xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
         <InstanceID>0</InstanceID><CurrentURI>{}</CurrentURI>\
         <CurrentURIMetaData>{}</CurrentURIMetaData></u:SetAVTransportURI>",
        crate::network::xml_escape(uri),
        crate::network::xml_escape(&meta)
    )
}

pub fn transport_inner(action: &str, extra: &str) -> String {
    format!(
        "<u:{action} xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
         <InstanceID>0</InstanceID>{extra}</u:{action}>"
    )
}

fn didl_metadata(title: &str, uri: &str, mime: &str) -> String {
    format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">\
         <item id=\"0\" parentID=\"-1\" restricted=\"1\">\
         <dc:title>{}</dc:title>\
         <upnp:class>object.item.audioItem.musicTrack</upnp:class>\
         <res protocolInfo=\"http-get:*:{mime}:*\">{uri}</res>\
         </item></DIDL-Lite>",
        crate::network::xml_escape(title),
        uri = crate::network::xml_escape(uri),
    )
}

fn soap_call(control_url: &str, action: &str, inner: &str) -> Result<String> {
    let resp = ureq::post(control_url)
        .set("Content-Type", "text/xml; charset=\"utf-8\"")
        .set(
            "SOAPACTION",
            &format!("\"urn:schemas-upnp-org:service:AVTransport:1#{action}\""),
        )
        .timeout(Duration::from_secs(8))
        .send_string(&soap_body(inner))
        .with_context(|| format!("{action} {control_url}"))?;
    let text = resp.into_string().context("AVTransport response")?;
    let lower = text.to_ascii_lowercase();
    if lower.contains("faultcode") || lower.contains("upnperror") {
        bail!("AVTransport {action} 被拒绝");
    }
    Ok(text)
}

fn resolve_av(location: &str) -> Result<AvEndpoint> {
    let resp = ureq::get(location)
        .timeout(Duration::from_secs(6))
        .call()
        .with_context(|| format!("GET {location}"))?;
    let xml = resp.into_string().context("device description")?;
    Ok(AvEndpoint {
        control_url: av_transport_from_xml(&xml, location)?,
    })
}

pub fn parse_rel_time(raw: &str) -> Option<f64> {
    let text = raw.trim();
    if text.is_empty() || text == "NOT_IMPLEMENTED" {
        return None;
    }
    let mut parts = text.split(':').collect::<Vec<_>>();
    if parts.len() == 2 {
        parts.insert(0, "0");
    }
    if parts.len() != 3 {
        return None;
    }
    let h: f64 = parts[0].parse().ok()?;
    let m: f64 = parts[1].parse().ok()?;
    let s: f64 = parts[2].parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + s)
}

fn position_from_soap(xml: &str) -> (f64, f64) {
    let rel = crate::network::xml_tag_text(xml, "RelTime")
        .and_then(|s| parse_rel_time(&s))
        .unwrap_or(0.0);
    let dur = crate::network::xml_tag_text(xml, "TrackDuration")
        .and_then(|s| parse_rel_time(&s))
        .unwrap_or(0.0);
    (rel, dur)
}

struct FileHost {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    url: String,
}

impl Drop for FileHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

static HOST_SEQ: AtomicU64 = AtomicU64::new(1);

fn serve_file(path: &Path, toward: &str) -> Result<FileHost> {
    let listener = TcpListener::bind("0.0.0.0:0").context("bind file host")?;
    listener.set_nonblocking(true).ok();
    let port = listener.local_addr().context("file host port")?.port();
    let ip = lan_ipv4_toward(toward);
    let token = format!("{:016x}", HOST_SEQ.fetch_add(1, Ordering::Relaxed));
    let url = format!("http://{ip}:{port}/{token}");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_t = stop.clone();
    let path_owned = path.to_path_buf();
    let mime = audio_mime(path).to_string();
    let join = thread::Builder::new()
        .name("cast-file".into())
        .spawn(move || file_host_loop(listener, stop_t, path_owned, token, mime))
        .context("spawn cast-file")?;
    Ok(FileHost {
        stop,
        join: Some(join),
        url,
    })
}

fn file_host_loop(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    path: std::path::PathBuf,
    token: String,
    mime: String,
) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                let _ = serve_one(stream, &path, &token, &mime);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(40));
            }
            Err(_) => thread::sleep(Duration::from_millis(40)),
        }
    }
}

fn serve_one(mut stream: TcpStream, path: &Path, token: &str, mime: &str) -> Result<()> {
    let mut buf = [0u8; 2048];
    let n = stream.read(&mut buf).unwrap_or(0);
    if n == 0 {
        return Ok(());
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let mut lines = req.lines();
    let request = lines.next().unwrap_or("");
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let want = format!("/{token}");
    if target.split('?').next().unwrap_or("") != want {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return Ok(());
    }
    if method != "GET" && method != "HEAD" {
        let _ = stream.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return Ok(());
    }
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut start = 0u64;
    let mut end = len.saturating_sub(1);
    let mut partial = false;
    for line in req.lines() {
        if let Some(v) = line.split_once(':').and_then(|(k, v)| {
            if k.eq_ignore_ascii_case("range") {
                Some(v.trim())
            } else {
                None
            }
        }) {
            if let Some((s, e)) = parse_byte_range(v, len) {
                start = s;
                end = e;
                partial = true;
            }
        }
    }
    if len == 0 || start > end || start >= len {
        let _ = stream.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return Ok(());
    }
    let count = end - start + 1;
    let status = if partial { "206 Partial Content" } else { "200 OK" };
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {count}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n"
    );
    if partial {
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{len}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if method == "HEAD" {
        return Ok(());
    }
    file.seek(SeekFrom::Start(start))?;
    let mut left = count;
    let mut chunk = [0u8; 64 * 1024];
    while left > 0 {
        let want = left.min(chunk.len() as u64) as usize;
        let n = file.read(&mut chunk[..want])?;
        if n == 0 {
            break;
        }
        stream.write_all(&chunk[..n])?;
        left -= n as u64;
    }
    Ok(())
}

pub fn parse_byte_range(header: &str, len: u64) -> Option<(u64, u64)> {
    let v = header.trim().strip_prefix("bytes=")?.trim();
    let (a, b) = v.split_once('-')?;
    if len == 0 {
        return None;
    }
    if a.is_empty() {
        let tail: u64 = b.parse().ok()?;
        if tail == 0 {
            return None;
        }
        let start = len.saturating_sub(tail);
        return Some((start, len - 1));
    }
    let start: u64 = a.parse().ok()?;
    if start >= len {
        return None;
    }
    let end = if b.is_empty() {
        len - 1
    } else {
        b.parse::<u64>().ok()?.min(len - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

pub fn lan_ipv4_toward(host: &str) -> String {
    let host = host.trim();
    if host.is_empty() {
        return "127.0.0.1".into();
    }
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return "127.0.0.1".into(),
    };
    let dest = if host.parse::<SocketAddr>().is_ok() || host.contains(':') {
        host.to_string()
    } else {
        format!("{host}:9")
    };
    if sock.connect(dest).is_ok() {
        if let Ok(addr) = sock.local_addr() {
            if let IpAddr::V4(v) = addr.ip() {
                if !v.is_unspecified() && !v.is_loopback() {
                    return v.to_string();
                }
            }
        }
    }
    "127.0.0.1".into()
}

pub struct CastSession {
    target: CastTarget,
    endpoint: Option<AvEndpoint>,
    /// Kept so the renderer can keep reading the file until this session drops.
    #[allow(dead_code)]
    host: FileHost,
    paused: bool,
    position: f64,
    duration: f64,
    stopped: bool,
}

impl CastSession {
    pub fn label(&self) -> &str {
        self.target.label()
    }
    pub fn paused(&self) -> bool {
        self.paused
    }
    pub fn position(&self) -> f64 {
        self.position
    }
    pub fn duration(&self) -> f64 {
        self.duration
    }

    pub fn pause(&mut self) -> Result<()> {
        if let Some(ep) = &self.endpoint {
            soap_call(&ep.control_url, "Pause", &transport_inner("Pause", ""))?;
        }
        self.paused = true;
        Ok(())
    }

    pub fn resume(&mut self) -> Result<()> {
        if let Some(ep) = &self.endpoint {
            soap_call(
                &ep.control_url,
                "Play",
                &transport_inner("Play", "<Speed>1</Speed>"),
            )?;
        }
        self.paused = false;
        Ok(())
    }

    pub fn seek(&mut self, secs: f64) -> Result<()> {
        let Some(ep) = &self.endpoint else {
            bail!("Chromecast 这一版不跳转");
        };
        let stamp = format_rel_time(secs);
        let extra = format!(
            "<Unit>REL_TIME</Unit><Target>{}</Target>",
            crate::network::xml_escape(&stamp)
        );
        soap_call(&ep.control_url, "Seek", &transport_inner("Seek", &extra))?;
        self.position = secs.max(0.0);
        Ok(())
    }

    pub fn poll(&mut self) {
        let Some(ep) = &self.endpoint else {
            return;
        };
        let Ok(xml) = soap_call(
            &ep.control_url,
            "GetPositionInfo",
            &transport_inner("GetPositionInfo", ""),
        ) else {
            return;
        };
        let (pos, dur) = position_from_soap(&xml);
        self.position = pos;
        if dur > 0.0 {
            self.duration = dur;
        }
    }
}

impl Drop for CastSession {
    fn drop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        if let Some(ep) = &self.endpoint {
            let _ = soap_call(&ep.control_url, "Stop", &transport_inner("Stop", ""));
        } else if let CastTarget::Chromecast { host, port, .. } = &self.target {
            let _ = chromecast_stop(host, *port);
        }
    }
}

pub fn format_rel_time(secs: f64) -> String {
    let total = secs.max(0.0) as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    format!("{h}:{m:02}:{s:02}")
}

pub fn start(target: &CastTarget, path: &Path) -> Result<CastSession> {
    if let Some(reason) = local_only_reason(path) {
        bail!(reason);
    }
    let title = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "track".into());
    let mime = audio_mime(path);
    let toward = match target {
        CastTarget::Upnp { location, .. } => host_from_url(location).unwrap_or_else(|| "127.0.0.1".into()),
        CastTarget::Chromecast { host, .. } => host.clone(),
    };
    let host = serve_file(path, &toward)?;
    let url = host.url.clone();
    match target {
        CastTarget::Upnp { location, .. } => {
            let endpoint = resolve_av(location)?;
            soap_call(
                &endpoint.control_url,
                "SetAVTransportURI",
                &set_uri_inner(&url, &title, mime),
            )?;
            soap_call(
                &endpoint.control_url,
                "Play",
                &transport_inner("Play", "<Speed>1</Speed>"),
            )?;
            Ok(CastSession {
                target: target.clone(),
                endpoint: Some(endpoint),
                host,
                paused: false,
                position: 0.0,
                duration: 0.0,
                stopped: false,
            })
        }
        CastTarget::Chromecast { host: ip, port, .. } => {
            chromecast_load(ip, *port, &url, mime)?;
            Ok(CastSession {
                target: target.clone(),
                endpoint: None,
                host,
                paused: false,
                position: 0.0,
                duration: 0.0,
                stopped: false,
            })
        }
    }
}

fn host_from_url(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let hostport = rest.split('/').next()?;
    let host = hostport.rsplit_once(':').map(|(h, _)| h).unwrap_or(hostport);
    let host = host.trim_matches(['[', ']']);
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

#[derive(Clone, Debug)]
pub struct ChromecastDevice {
    pub name: String,
    pub host: String,
    pub port: u16,
}

pub fn discover_chromecast(timeout: Duration) -> Result<Vec<ChromecastDevice>> {
    let sock = UdpSocket::bind("0.0.0.0:0").context("bind mDNS")?;
    sock.set_read_timeout(Some(Duration::from_millis(200)))?;
    let _ = sock.join_multicast_v4(&Ipv4Addr::new(224, 0, 0, 251), &Ipv4Addr::UNSPECIFIED);
    let query = mdns_query("_googlecast._tcp.local");
    let dest: SocketAddr = "224.0.0.251:5353".parse().unwrap();
    let _ = sock.send_to(&query, dest);
    let deadline = std::time::Instant::now() + timeout;
    let mut found: Vec<ChromecastDevice> = Vec::new();
    let mut buf = [0u8; 2048];
    while std::time::Instant::now() < deadline {
        match sock.recv_from(&mut buf) {
            Ok((n, _)) => {
                for dev in parse_mdns_cast(&buf[..n]) {
                    if !found.iter().any(|d| d.host == dev.host && d.port == dev.port) {
                        found.push(dev);
                    }
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }
    }
    Ok(found)
}

pub fn mdns_query(name: &str) -> Vec<u8> {
    let mut out = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    write_dns_name(&mut out, name);
    out.extend_from_slice(&12u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out
}

fn write_dns_name(out: &mut Vec<u8>, name: &str) {
    for label in name.split('.') {
        if label.is_empty() {
            continue;
        }
        let bytes = label.as_bytes();
        out.push(bytes.len().min(63) as u8);
        out.extend_from_slice(&bytes[..bytes.len().min(63)]);
    }
    out.push(0);
}

pub fn parse_mdns_cast(packet: &[u8]) -> Vec<ChromecastDevice> {
    if packet.len() < 12 {
        return Vec::new();
    }
    let qd = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let an = u16::from_be_bytes([packet[6], packet[7]]) as usize;
    let ns = u16::from_be_bytes([packet[8], packet[9]]) as usize;
    let ar = u16::from_be_bytes([packet[10], packet[11]]) as usize;
    let mut off = 12usize;
    for _ in 0..qd {
        let (_, next) = match read_dns_name(packet, off) {
            Some(v) => v,
            None => return Vec::new(),
        };
        off = next + 4;
        if off > packet.len() {
            return Vec::new();
        }
    }
    #[derive(Default)]
    struct Rr {
        port: u16,
        host: String,
        ip: String,
        txt_name: String,
    }
    let mut by_name: std::collections::BTreeMap<String, Rr> = std::collections::BTreeMap::new();
    let mut ptr_targets: Vec<String> = Vec::new();
    for _ in 0..(an + ns + ar) {
        let Some((name, next)) = read_dns_name(packet, off) else {
            break;
        };
        off = next;
        if off + 10 > packet.len() {
            break;
        }
        let typ = u16::from_be_bytes([packet[off], packet[off + 1]]);
        let rdlen = u16::from_be_bytes([packet[off + 8], packet[off + 9]]) as usize;
        off += 10;
        if off + rdlen > packet.len() {
            break;
        }
        let rdata = &packet[off..off + rdlen];
        off += rdlen;
        match typ {
            12 => {
                if let Some((target, _)) = read_dns_name(packet, off - rdlen) {
                    ptr_targets.push(target);
                }
            }
            33 => {
                if rdata.len() >= 6 {
                    let port = u16::from_be_bytes([rdata[4], rdata[5]]);
                    if let Some((host, _)) = read_dns_name(packet, off - rdlen + 6) {
                        let e = by_name.entry(name).or_default();
                        e.port = port;
                        e.host = host;
                    }
                }
            }
            1 if rdata.len() == 4 => {
                let ip = format!("{}.{}.{}.{}", rdata[0], rdata[1], rdata[2], rdata[3]);
                by_name.entry(name).or_default().ip = ip;
            }
            16 => {
                if let Some(fn_name) = txt_fn(rdata) {
                    by_name.entry(name).or_default().txt_name = fn_name;
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    let keys: Vec<String> = if ptr_targets.is_empty() {
        by_name.keys().cloned().collect()
    } else {
        ptr_targets
    };
    for key in keys {
        let Some(rr) = by_name.get(&key) else {
            continue;
        };
        let port = if rr.port == 0 { 8009 } else { rr.port };
        let host = if !rr.ip.is_empty() {
            rr.ip.clone()
        } else if !rr.host.is_empty() {
            by_name
                .get(&rr.host)
                .map(|h| h.ip.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| rr.host.trim_end_matches('.').to_string())
        } else {
            continue;
        };
        let name = if !rr.txt_name.is_empty() {
            rr.txt_name.clone()
        } else {
            key.trim_end_matches('.').to_string()
        };
        if !out.iter().any(|d: &ChromecastDevice| d.host == host && d.port == port) {
            out.push(ChromecastDevice { name, host, port });
        }
    }
    out
}

fn txt_fn(rdata: &[u8]) -> Option<String> {
    let mut i = 0usize;
    while i < rdata.len() {
        let n = rdata[i] as usize;
        i += 1;
        if n == 0 || i + n > rdata.len() {
            break;
        }
        let s = std::str::from_utf8(&rdata[i..i + n]).unwrap_or("");
        i += n;
        if let Some(v) = s.strip_prefix("fn=") {
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn read_dns_name(packet: &[u8], mut off: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut jumped = false;
    let mut end = off;
    for _ in 0..16 {
        if off >= packet.len() {
            return None;
        }
        let len = packet[off];
        if len == 0 {
            if !jumped {
                end = off + 1;
            }
            break;
        }
        if len & 0xC0 == 0xC0 {
            if off + 1 >= packet.len() {
                return None;
            }
            let ptr = (((len as usize) & 0x3F) << 8) | packet[off + 1] as usize;
            if !jumped {
                end = off + 2;
            }
            off = ptr;
            jumped = true;
            continue;
        }
        off += 1;
        if off + len as usize > packet.len() {
            return None;
        }
        labels.push(std::str::from_utf8(&packet[off..off + len as usize]).ok()?.to_string());
        off += len as usize;
        if !jumped {
            end = off;
        }
    }
    Some((labels.join("."), end))
}

const NS_CONN: &str = "urn:x-cast:com.google.cast.tp.connection";
const NS_RECV: &str = "urn:x-cast:com.google.cast.receiver";
const NS_MEDIA: &str = "urn:x-cast:com.google.cast.media";
const NS_AUTH: &str = "urn:x-cast:com.google.cast.tp.deviceauth";

pub fn encode_cast_message(source: &str, dest: &str, namespace: &str, payload: &str) -> Vec<u8> {
    let mut msg = Vec::new();
    proto_varint_field(1, 0, &mut msg);
    proto_string_field(2, source, &mut msg);
    proto_string_field(3, dest, &mut msg);
    proto_string_field(4, namespace, &mut msg);
    proto_varint_field(5, 0, &mut msg);
    proto_string_field(6, payload, &mut msg);
    let mut frame = Vec::with_capacity(4 + msg.len());
    frame.extend_from_slice(&(msg.len() as u32).to_be_bytes());
    frame.extend_from_slice(&msg);
    frame
}

fn proto_varint(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let mut b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn proto_varint_field(field: u32, v: u64, out: &mut Vec<u8>) {
    proto_varint(((field as u64) << 3) | 0, out);
    proto_varint(v, out);
}

fn proto_string_field(field: u32, s: &str, out: &mut Vec<u8>) {
    proto_varint(((field as u64) << 3) | 2, out);
    proto_varint(s.len() as u64, out);
    out.extend_from_slice(s.as_bytes());
}

pub fn decode_cast_payload(frame: &[u8]) -> Option<(String, String)> {
    if frame.len() < 4 {
        return None;
    }
    let len = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
    if frame.len() < 4 + len {
        return None;
    }
    let mut off = 4usize;
    let end = 4 + len;
    let mut namespace = String::new();
    let mut payload = String::new();
    while off < end {
        let (key, next) = read_varint(&frame, off)?;
        off = next;
        let field = key >> 3;
        let wire = key & 7;
        if wire == 0 {
            let (_, next) = read_varint(frame, off)?;
            off = next;
        } else if wire == 2 {
            let (n, next) = read_varint(frame, off)?;
            off = next;
            let n = n as usize;
            if off + n > end {
                return None;
            }
            let text = std::str::from_utf8(&frame[off..off + n]).unwrap_or("").to_string();
            off += n;
            if field == 4 {
                namespace = text;
            } else if field == 6 {
                payload = text;
            }
        } else {
            return None;
        }
    }
    Some((namespace, payload))
}

fn read_varint(buf: &[u8], mut off: usize) -> Option<(u64, usize)> {
    let mut v = 0u64;
    let mut shift = 0;
    for _ in 0..10 {
        if off >= buf.len() {
            return None;
        }
        let b = buf[off];
        off += 1;
        v |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Some((v, off));
        }
        shift += 7;
    }
    None
}

fn chromecast_load(host: &str, port: u16, url: &str, mime: &str) -> Result<()> {
    let mut io = cast_connect(host, port)?;
    cast_write(&mut io, "sender-0", "receiver-0", NS_CONN, r#"{"type":"CONNECT","origin":{}}"#)?;
    let first = cast_read(&mut io, Duration::from_secs(3))?;
    if first.0.contains("deviceauth") || first.0 == NS_AUTH {
        bail!("Chromecast 要求设备认证，这一版改在本机播放");
    }
    cast_write(
        &mut io,
        "sender-0",
        "receiver-0",
        NS_RECV,
        r#"{"type":"LAUNCH","requestId":1,"appId":"CC1AD845"}"#,
    )?;
    let mut transport = String::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < deadline && transport.is_empty() {
        let (_ns, payload) = cast_read(&mut io, Duration::from_secs(2))?;
        if let Some(id) = json_string(&payload, "transportId") {
            transport = id;
        }
    }
    if transport.is_empty() {
        bail!("Chromecast 没有返回媒体通道");
    }
    cast_write(
        &mut io,
        "sender-0",
        &transport,
        NS_CONN,
        r#"{"type":"CONNECT","origin":{}}"#,
    )?;
    let load = format!(
        "{{\"type\":\"LOAD\",\"requestId\":2,\"autoplay\":true,\"media\":{{\"contentId\":\"{}\",\"streamType\":\"BUFFERED\",\"contentType\":\"{mime}\"}}}}",
        json_escape(url)
    );
    cast_write(&mut io, "sender-0", &transport, NS_MEDIA, &load)?;
    Ok(())
}

fn chromecast_stop(host: &str, port: u16) -> Result<()> {
    let mut io = cast_connect(host, port)?;
    cast_write(&mut io, "sender-0", "receiver-0", NS_CONN, r#"{"type":"CONNECT","origin":{}}"#)?;
    let _ = cast_read(&mut io, Duration::from_secs(2));
    cast_write(
        &mut io,
        "sender-0",
        "receiver-0",
        NS_RECV,
        r#"{"type":"STOP","requestId":1}"#,
    )?;
    Ok(())
}

fn json_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn json_string(payload: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let idx = payload.find(&needle)?;
    let after = &payload[idx + needle.len()..];
    let colon = after.find(':')?;
    let rest = after[colon + 1..].trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

struct CastIo {
    stream: rustls::StreamOwned<rustls::ClientConnection, TcpStream>,
}

fn cast_connect(host: &str, port: u16) -> Result<CastIo> {
    let addr = (host, port)
        .to_socket_addrs()
        .with_context(|| format!("地址 {host}:{port}"))?
        .next()
        .ok_or_else(|| anyhow!("地址 {host}:{port} 无法解析"))?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(4))
        .with_context(|| format!("连接 Chromecast {host}:{port}"))?;
    tcp.set_read_timeout(Some(Duration::from_secs(4)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(4)))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| anyhow!("TLS 版本：{e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptCastCert))
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| anyhow!("Chromecast 主机名无效"))?;
    let conn = rustls::ClientConnection::new(Arc::new(config), name)
        .map_err(|e| anyhow!("TLS：{e}"))?;
    Ok(CastIo {
        stream: rustls::StreamOwned::new(conn, tcp),
    })
}

fn cast_write(io: &mut CastIo, source: &str, dest: &str, ns: &str, payload: &str) -> Result<()> {
    let frame = encode_cast_message(source, dest, ns, payload);
    io.stream.write_all(&frame).context("cast write")?;
    io.stream.flush().ok();
    Ok(())
}

fn cast_read(io: &mut CastIo, timeout: Duration) -> Result<(String, String)> {
    io.stream.get_mut().set_read_timeout(Some(timeout))?;
    let mut len_buf = [0u8; 4];
    io.stream.read_exact(&mut len_buf).context("cast header")?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > 1024 * 1024 {
        bail!("cast 消息过长");
    }
    let mut body = vec![0u8; len];
    io.stream.read_exact(&mut body).context("cast body")?;
    let mut frame = len_buf.to_vec();
    frame.extend_from_slice(&body);
    decode_cast_payload(&frame).ok_or_else(|| anyhow!("无法解析 Chromecast 消息"))
}

#[derive(Debug)]
struct AcceptCastCert;

impl rustls::client::danger::ServerCertVerifier for AcceptCastCert {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cast_target_roundtrip() {
        let t = CastTarget::Upnp {
            name: "客厅".into(),
            location: "http://192.168.1.20:1400/xml".into(),
        };
        let back = parse_cast_target(&format_cast_target(&t)).unwrap();
        assert_eq!(back, t);
        let c = CastTarget::Chromecast {
            name: "Nest".into(),
            host: "192.168.1.30".into(),
            port: 8009,
        };
        assert_eq!(parse_cast_target(&format_cast_target(&c)).unwrap(), c);
        assert!(parse_cast_target("").is_none());
    }

    #[test]
    fn sacd_and_dsf_stay_local() {
        assert!(local_only_reason(Path::new(r"Z:\a.iso|SACD|0|1")).is_some());
        assert!(local_only_reason(Path::new(r"Z:\a.dsf")).is_some());
        assert!(local_only_reason(Path::new(r"Z:\a.dff")).is_some());
    }

    #[test]
    fn av_transport_url_from_description() {
        let xml = r#"<root><device><serviceList>
          <service>
            <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
            <controlURL>/AVTransport/ctrl</controlURL>
          </service>
        </serviceList></device></root>"#;
        let url = av_transport_from_xml(xml, "http://192.168.1.9:1400/desc.xml").unwrap();
        assert_eq!(url, "http://192.168.1.9:1400/AVTransport/ctrl");
    }

    #[test]
    fn set_uri_escapes_and_marks_mime() {
        let inner = set_uri_inner("http://10.0.0.2:9/a&b.flac", "A&B", "audio/flac");
        assert!(inner.contains("http://10.0.0.2:9/a&amp;b.flac"));
        assert!(inner.contains("audio/flac"));
        // Title is escaped in DIDL, then the DIDL is escaped into the SOAP field.
        assert!(inner.contains("A&amp;amp;B"));
    }

    #[test]
    fn rel_time_parses() {
        assert_eq!(parse_rel_time("0:01:30"), Some(90.0));
        assert_eq!(parse_rel_time("01:02"), Some(62.0));
        assert_eq!(format_rel_time(90.0), "0:01:30");
        assert!(parse_rel_time("NOT_IMPLEMENTED").is_none());
    }

    #[test]
    fn byte_range_and_tail() {
        assert_eq!(parse_byte_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_byte_range("bytes=100-", 1000), Some((100, 999)));
        assert_eq!(parse_byte_range("bytes=-50", 1000), Some((950, 999)));
    }

    #[test]
    fn cast_message_roundtrip() {
        let frame = encode_cast_message("sender-0", "receiver-0", NS_CONN, r#"{"type":"CONNECT"}"#);
        let (ns, payload) = decode_cast_payload(&frame).unwrap();
        assert_eq!(ns, NS_CONN);
        assert!(payload.contains("CONNECT"));
    }

    #[test]
    fn mdns_fixture_finds_cast() {
        let mut pkt = mdns_query("_googlecast._tcp.local");
        pkt[6] = 0;
        pkt[7] = 1;
        write_dns_name(&mut pkt, "HiFi._googlecast._tcp.local");
        pkt.extend_from_slice(&1u16.to_be_bytes());
        pkt.extend_from_slice(&1u16.to_be_bytes());
        pkt.extend_from_slice(&0u32.to_be_bytes());
        pkt.extend_from_slice(&4u16.to_be_bytes());
        pkt.extend_from_slice(&[192, 168, 1, 40]);
        let devs = parse_mdns_cast(&pkt);
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].host, "192.168.1.40");
        assert_eq!(devs[0].port, 8009);
    }

    #[test]
    fn file_host_serves_bytes_and_range() {
        let dir = std::env::temp_dir().join("hifi-cast-test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tone.txt");
        std::fs::write(&path, b"0123456789").unwrap();
        let host = serve_file(&path, "127.0.0.1").unwrap();
        thread::sleep(Duration::from_millis(80));
        let resp = ureq::get(&host.url)
            .timeout(Duration::from_secs(3))
            .call()
            .unwrap();
        let text = resp.into_string().unwrap();
        assert_eq!(text, "0123456789");
        let resp = ureq::get(&host.url)
            .set("Range", "bytes=2-5")
            .timeout(Duration::from_secs(3))
            .call()
            .unwrap();
        assert_eq!(resp.status(), 206);
        assert_eq!(resp.into_string().unwrap(), "2345");
        let _ = host;
        let _ = std::fs::remove_file(&path);
    }
}
