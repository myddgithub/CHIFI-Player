//! Local network media discovery (UPnP / DLNA scaffolding).
//!
//! Current scope:
//! - SSDP `M-SEARCH` for MediaServer / MediaRenderer / root devices
//! - Parse `LOCATION` / `SERVER` / `USN` from replies
//! - No content browsing / streaming yet (next step: HTTP GET device
//!   description → ContentDirectory Browse)
//!
//! Chromecast / SMB remain out of scope for this stub.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default)]
pub struct UpnpDevice {
    pub name: String,
    pub location: String,
    pub usn: String,
    pub server: String,
    pub kind: String,
}

/// Run a short SSDP multicast search. Safe to call from a worker thread.
pub fn discover_upnp(timeout: Duration) -> Result<Vec<UpnpDevice>> {
    let sock = UdpSocket::bind("0.0.0.0:0").context("bind SSDP socket")?;
    sock.set_read_timeout(Some(Duration::from_millis(200)))
        .context("set read timeout")?;
    // Best-effort: join multicast group so replies addressed to 239.255.255.250 work.
    let _ = sock.join_multicast_v4(&Ipv4Addr::new(239, 255, 255, 250), &Ipv4Addr::UNSPECIFIED);
    let _ = sock.set_broadcast(true);

    let targets = [
        "urn:schemas-upnp-org:device:MediaServer:1",
        "urn:schemas-upnp-org:device:MediaRenderer:1",
        "upnp:rootdevice",
        "ssdp:all",
    ];
    let dest: SocketAddr = "239.255.255.250:1900".parse().unwrap();
    for st in targets {
        let msg = format!(
            "M-SEARCH * HTTP/1.1\r\n\
             HOST: 239.255.255.250:1900\r\n\
             MAN: \"ssdp:discover\"\r\n\
             MX: 2\r\n\
             ST: {st}\r\n\
             USER-AGENT: HiFiPlayer/0.1 UPnP/1.1\r\n\r\n"
        );
        let _ = sock.send_to(msg.as_bytes(), dest);
    }

    let deadline = Instant::now() + timeout;
    let mut by_usn: BTreeMap<String, UpnpDevice> = BTreeMap::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        match sock.recv_from(&mut buf) {
            Ok((n, _from)) => {
                if let Some(dev) = parse_ssdp_reply(&buf[..n]) {
                    let key = if !dev.usn.is_empty() {
                        dev.usn.clone()
                    } else {
                        dev.location.clone()
                    };
                    if key.is_empty() {
                        continue;
                    }
                    by_usn.entry(key).or_insert(dev);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    let mut out: Vec<_> = by_usn.into_values().collect();
    out.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    Ok(out)
}

fn parse_ssdp_reply(bytes: &[u8]) -> Option<UpnpDevice> {
    let text = std::str::from_utf8(bytes).ok()?;
    let first = text.lines().next()?.to_ascii_uppercase();
    if !(first.contains("HTTP/1.") && (first.contains("200") || first.contains("NOTIFY"))) {
        // Some stacks reply without a clean status line — still try headers.
        if !text.to_ascii_lowercase().contains("location:") {
            return None;
        }
    }
    let mut location = String::new();
    let mut usn = String::new();
    let mut server = String::new();
    let mut st = String::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            match key.as_str() {
                "location" => location = val,
                "usn" => usn = val,
                "server" => server = val,
                "st" | "nt" => st = val,
                _ => {}
            }
        }
    }
    if location.is_empty() {
        return None;
    }
    let kind = classify(&st, &usn, &server);
    let name = friendly_name(&server, &usn, &location);
    Some(UpnpDevice {
        name,
        location,
        usn,
        server,
        kind,
    })
}

fn classify(st: &str, usn: &str, server: &str) -> String {
    let blob = format!("{st} {usn} {server}").to_ascii_lowercase();
    if blob.contains("mediaserver") {
        "MediaServer".into()
    } else if blob.contains("mediarenderer") {
        "MediaRenderer".into()
    } else if blob.contains("rootdevice") {
        "RootDevice".into()
    } else {
        "UPnP".into()
    }
}

fn friendly_name(server: &str, usn: &str, location: &str) -> String {
    if !server.is_empty() {
        // "Linux/5.x UPnP/1.0 MiniDLNA/1.3" → take last product-ish token
        if let Some(last) = server.split_whitespace().last() {
            return last.to_string();
        }
        return server.to_string();
    }
    if let Some(uuid) = usn.split("::").next() {
        if !uuid.is_empty() {
            return uuid.to_string();
        }
    }
    location.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reply_smoke() {
        let raw = b"HTTP/1.1 200 OK\r\n\
LOCATION: http://192.168.1.10:8200/rootDesc.xml\r\n\
SERVER: Linux/5.15 UPnP/1.0 MiniDLNA/1.3.0\r\n\
ST: urn:schemas-upnp-org:device:MediaServer:1\r\n\
USN: uuid:abc-123::urn:schemas-upnp-org:device:MediaServer:1\r\n\r\n";
        let d = parse_ssdp_reply(raw).unwrap();
        assert!(d.location.contains("192.168.1.10"));
        assert_eq!(d.kind, "MediaServer");
        assert!(d.name.contains("MiniDLNA") || d.name.contains("uuid"));
    }
}
