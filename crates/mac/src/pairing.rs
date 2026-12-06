//! Pairing from the Mac panel: find Windows PCs on the network (UDP
//! broadcast), connect to the chosen one, show the 6-digit code and wait
//! for the person to confirm it on Windows.  The key then arrives over the
//! encrypted channel and is saved; no copying keys by hand.

use crate::agent;
use monkvm_core::net;
use monkvm_core::proto::{self, PairMsg};
use monkvm_core::{info, warn};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone)]
struct Found {
    name: String,
    ip: String,
    port: u16,
}

static FOUND: Mutex<Vec<Found>> = Mutex::new(Vec::new());
static STATE: Mutex<Option<serde_json::Value>> = Mutex::new(None);
static STREAM: Mutex<Option<TcpStream>> = Mutex::new(None);
static SEARCHING: Mutex<bool> = Mutex::new(false);

fn render() {
    crate::ffi::on_main(Box::new(|| unsafe { crate::panel::render() }));
}

pub fn found() -> serde_json::Value {
    let searching = *SEARCHING.lock().unwrap();
    let list: Vec<_> = FOUND
        .lock()
        .unwrap()
        .iter()
        .map(|f| serde_json::json!({ "name": f.name, "ip": f.ip, "port": f.port }))
        .collect();
    serde_json::json!({ "searching": searching, "list": list })
}

pub fn state() -> serde_json::Value {
    STATE.lock().unwrap().clone().unwrap_or(serde_json::Value::Null)
}

fn set_state(v: Option<serde_json::Value>) {
    *STATE.lock().unwrap() = v;
    render();
}

/// Broadcast a discovery request and collect answers for ~1.5 s.
pub fn discover() {
    {
        let mut s = SEARCHING.lock().unwrap();
        if *s {
            return;
        }
        *s = true;
    }
    render();
    std::thread::spawn(|| {
        let r = (|| -> std::io::Result<Vec<Found>> {
            let sock = UdpSocket::bind(("0.0.0.0", 0))?;
            sock.set_broadcast(true)?;
            sock.set_read_timeout(Some(Duration::from_millis(250)))?;
            let mut out: Vec<Found> = Vec::new();
            let t0 = Instant::now();
            let mut buf = [0u8; 256];
            let mut sent = 0;
            while t0.elapsed() < Duration::from_millis(1500) {
                if sent < 3 {
                    let _ = sock.send_to(net::DISCOVER_ASK, ("255.255.255.255", net::DISCOVERY_PORT));
                    sent += 1;
                }
                let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
                let m = &buf[..n];
                if !m.starts_with(net::DISCOVER_REPLY) {
                    continue;
                }
                let rest = String::from_utf8_lossy(&m[net::DISCOVER_REPLY.len()..]).trim().to_string();
                let mut it = rest.splitn(2, ' ');
                let port = it.next().and_then(|p| p.parse().ok()).unwrap_or(monkvm_core::DEFAULT_PORT);
                let name = it.next().unwrap_or("Windows").to_string();
                let ip = from.ip().to_string();
                if !out.iter().any(|f| f.ip == ip) {
                    out.push(Found { name, ip, port });
                }
            }
            Ok(out)
        })();
        match r {
            Ok(v) => {
                info!("discovery: {} PC(s)", v.len());
                *FOUND.lock().unwrap() = v;
            }
            Err(e) => warn!("discovery: {e}"),
        }
        *SEARCHING.lock().unwrap() = false;
        render();
    });
}

pub fn cancel() {
    if let Some(s) = STREAM.lock().unwrap().take() {
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
    set_state(None);
}

pub fn start(ip: String, port: u16) {
    if STATE.lock().unwrap().is_some() {
        return;
    }
    set_state(Some(serde_json::json!({ "code": "", "title": "Bağlanılıyor…", "hint": "", "can_accept": false })));
    std::thread::spawn(move || {
        let r = pair(&ip, port);
        *STREAM.lock().unwrap() = None;
        match r {
            Ok(true) => set_state(None),
            Ok(false) => set_state(Some(serde_json::json!({ "code": "", "title": "Windows'ta reddedildi", "hint": "Tekrar denemek için kapat.", "can_accept": false }))),
            Err(e) => {
                warn!("pairing: {e}");
                set_state(Some(serde_json::json!({ "code": "", "title": "Eşleşme olmadı", "hint": e, "can_accept": false })));
            }
        }
    });
}

fn pair(ip: &str, port: u16) -> Result<bool, String> {
    let addr: SocketAddr = format!("{ip}:{}", net::PAIR_PORT).parse().map_err(|e| format!("{e}"))?;
    let s = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(|e| format!("{ip}: {e}"))?;
    *STREAM.lock().unwrap() = s.try_clone().ok();
    let (mut r, mut w, code) = net::pair_connect(s).map_err(|e| e.to_string())?;
    set_state(Some(serde_json::json!({
        "code": code,
        "title": "Windows'ta onayla",
        "hint": "Windows'ta açılan paneldeki kod bununla aynı olmalı.",
        "can_accept": false,
    })));
    let name = std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "Mac".into());
    w.send_msg(&PairMsg::Request { name }).map_err(|e| e.to_string())?;
    let b = r.recv(Some(Duration::from_secs(130))).map_err(|_| "Windows yanıt vermedi".to_string())?;
    match proto::decode::<PairMsg>(&b)? {
        PairMsg::Accepted { key, port: p, host_name } => {
            let host = format!("{ip}:{}", if p != 0 { p } else if port != 0 { port } else { monkvm_core::DEFAULT_PORT });
            info!("paired with {host_name} at {host}");
            agent::set_network(host, key);
            Ok(true)
        }
        _ => Ok(false),
    }
}
