//! Accepts the Mac agent.  One peer at a time; a new authenticated connection
//! replaces the old one (fast reconnect after sleep / Wi-Fi drop).

use crate::shared::*;
use glide_core::net;
use glide_core::proto::{self, AgentMsg, HostMsg};
use glide_core::{info, warn};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

static GEN: AtomicU64 = AtomicU64::new(0);
static STREAM: Mutex<Option<TcpStream>> = Mutex::new(None);

pub fn drop_connection(shared: &Arc<Shared>, why: &str) {
    if let Some(s) = STREAM.lock().unwrap().take() {
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
    if shared.out.lock().unwrap().take().is_some() {
        shared.event(Event::Disconnected { reason: why.into() });
    }
}

pub fn run(shared: Arc<Shared>) {
    let (addr, key) = {
        let c = shared.cfg.read().unwrap();
        (c.network.listen.clone(), c.network.key.clone())
    };
    let key = match net::parse_key(&key) {
        Ok(k) => k,
        Err(e) => {
            shared.set_error(Some(format!("Anahtar hatalı: {e}")));
            return;
        }
    };
    let mut tries = 0;
    let listener = loop {
        match TcpListener::bind(&addr) {
            Ok(l) => break l,
            Err(e) => {
                // Right after signing in the lock-screen helper may still
                // hold the port for a moment: that is not an error.
                tries += 1;
                if tries == 10 {
                    warn!("listen {addr}: {e}; retrying");
                    shared.set_error(Some(format!("{addr} dinlenemiyor: {e}")));
                }
                std::thread::sleep(Duration::from_millis(if tries < 20 { 300 } else { 3000 }));
            }
        }
    };
    if tries >= 10 {
        shared.set_error(None);
    }
    info!("listening on {addr}");
    for s in listener.incoming() {
        if shared.quitting.load(Ordering::Relaxed) {
            return;
        }
        let Ok(s) = s else { continue };
        let peer = s.peer_addr().map(|a| a.to_string()).unwrap_or_default();
        let sh = shared.clone();
        std::thread::spawn(move || handle(sh, s, key, peer));
    }
}

fn handle(shared: Arc<Shared>, s: TcpStream, key: [u8; 32], peer: String) {
    let (mut reader, mut writer) = match net::accept(s, &key) {
        Ok(x) => x,
        Err(e) => {
            warn!("rejected {peer}: {e}");
            return;
        }
    };
    let hb = shared.cfg.read().unwrap().network.heartbeat_ms.clamp(100, 5000);
    // First message must be Hello.
    let hello = reader.recv(Some(Duration::from_secs(5))).ok().and_then(|b| proto::decode::<AgentMsg>(&b).ok());
    let name = match hello {
        Some(AgentMsg::Hello { version, name }) if version == glide_core::PROTOCOL_VERSION => name,
        Some(AgentMsg::Hello { version, .. }) => {
            warn!("{peer}: protocol {version} != {}", glide_core::PROTOCOL_VERSION);
            return;
        }
        _ => {
            warn!("{peer}: no hello");
            return;
        }
    };
    // Replace any previous connection.
    drop_connection(&shared, "replaced by new connection");
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    *STREAM.lock().unwrap() = writer.try_clone_stream().ok();
    let _ = writer.send_msg(&HostMsg::Welcome { version: glide_core::PROTOCOL_VERSION });

    let (tx, rx) = mpsc::channel::<HostMsg>();
    *shared.out.lock().unwrap() = Some(tx);
    shared.event(Event::Connected { name, peer: peer.clone() });

    // Writer thread: drains the queue; never blocks the input thread.
    let sh = shared.clone();
    std::thread::Builder::new()
        .name("net-writer".into())
        .spawn(move || {
            while let Ok(m) = rx.recv() {
                if let Err(e) = writer.send_msg(&m) {
                    warn!("send failed: {e}");
                    if GEN.load(Ordering::SeqCst) == gen {
                        drop_connection(&sh, "send failed");
                    }
                    return;
                }
            }
            writer.shutdown();
        })
        .ok();

    // Reader loop (this thread).
    loop {
        match reader.recv(Some(Duration::from_millis(hb * 6))) {
            Ok(b) => match proto::decode::<AgentMsg>(&b) {
                // The Mac's own mouse/keyboard driving Windows: straight to
                // the input thread, no hop through the hub (latency).
                Ok(m @ (AgentMsg::RMove { .. }
                | AgentMsg::RButton { .. }
                | AgentMsg::RWheel { .. }
                | AgentMsg::RKey { .. }
                | AgentMsg::LocalEdge { .. })) => shared.input(InputCmd::FromMac(m)),
                Ok(m) => shared.event(Event::Agent(m)),
                Err(e) => warn!("bad message: {e}"),
            },
            Err(e) => {
                if GEN.load(Ordering::SeqCst) == gen {
                    drop_connection(&shared, &format!("read: {e}"));
                }
                return;
            }
        }
    }
}

// ------------------------------------------------------------- pairing --

struct Pending {
    code: String,
    name: String,
    answer: mpsc::Sender<bool>,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

/// For the panel: the request waiting for confirmation, if any.
pub fn pairing_state() -> serde_json::Value {
    match PENDING.lock().unwrap().as_ref() {
        Some(p) => serde_json::json!({
            "code": p.code,
            "title": format!("“{}” eşleşmek istiyor", p.name),
            "hint": "Mac'te görünen kod bununla aynıysa onayla.",
            "can_accept": true,
        }),
        None => serde_json::Value::Null,
    }
}

pub fn pairing_answer(shared: &Arc<Shared>, accept: bool) {
    if let Some(p) = PENDING.lock().unwrap().take() {
        let _ = p.answer.send(accept);
    }
    shared.tray_refresh();
}

/// Discovery responder (UDP) and pairing listener (TCP).  Both block in the
/// kernel until a Mac asks: no CPU use while idle.
pub fn run_pairing(shared: Arc<Shared>) {
    let sh = shared.clone();
    std::thread::Builder::new()
        .name("discovery".into())
        .spawn(move || {
            let Ok(sock) = std::net::UdpSocket::bind(("0.0.0.0", net::DISCOVERY_PORT)) else {
                warn!("discovery port {} busy", net::DISCOVERY_PORT);
                return;
            };
            let mut buf = [0u8; 64];
            loop {
                let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
                if sh.quitting.load(Ordering::Relaxed) {
                    return;
                }
                if &buf[..n] != net::DISCOVER_ASK {
                    continue;
                }
                let port = sh
                    .cfg
                    .read()
                    .unwrap()
                    .network
                    .listen
                    .rsplit(':')
                    .next()
                    .and_then(|p| p.parse::<u16>().ok())
                    .unwrap_or(glide_core::DEFAULT_PORT);
                let name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into());
                let mut reply = net::DISCOVER_REPLY.to_vec();
                reply.extend_from_slice(format!(" {port} {name}").as_bytes());
                let _ = sock.send_to(&reply, from);
            }
        })
        .ok();

    let Ok(l) = TcpListener::bind(("0.0.0.0", net::PAIR_PORT)) else {
        warn!("pairing port {} busy", net::PAIR_PORT);
        return;
    };
    for s in l.incoming() {
        if shared.quitting.load(Ordering::Relaxed) {
            return;
        }
        let Ok(s) = s else { continue };
        let sh = shared.clone();
        std::thread::spawn(move || {
            if let Err(e) = pair_one(&sh, s) {
                warn!("pairing: {e}");
            }
            PENDING.lock().unwrap().take();
            sh.tray_refresh();
        });
    }
}

fn pair_one(shared: &Arc<Shared>, s: TcpStream) -> Result<(), String> {
    use glide_core::proto::PairMsg;
    let peer = s.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    let (mut r, mut w, code) = net::pair_accept(s).map_err(|e| e.to_string())?;
    let b = r.recv(Some(Duration::from_secs(10))).map_err(|e| e.to_string())?;
    let PairMsg::Request { name } = proto::decode::<PairMsg>(&b)? else { return Err("unexpected".into()) };
    let (tx, rx) = mpsc::channel();
    {
        let mut p = PENDING.lock().unwrap();
        if p.is_some() {
            let _ = w.send_msg(&PairMsg::Rejected);
            return Err("another pairing is in progress".into());
        }
        *p = Some(Pending { code: code.clone(), name: name.clone(), answer: tx });
    }
    info!("pairing request from {name} ({peer}), code {code}");
    crate::panel::show(shared);
    let ok = rx.recv_timeout(Duration::from_secs(120)).unwrap_or(false);
    if !ok {
        let _ = w.send_msg(&PairMsg::Rejected);
        info!("pairing with {name} rejected");
        return Ok(());
    }
    let (key, port) = {
        let c = shared.cfg.read().unwrap();
        let port = c.network.listen.rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(glide_core::DEFAULT_PORT);
        (c.network.key.clone(), port)
    };
    let host_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into());
    w.send_msg(&PairMsg::Accepted { key, port, host_name }).map_err(|e| e.to_string())?;
    info!("paired with {name}");
    Ok(())
}
