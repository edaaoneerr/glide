//! Accepts the Mac agent.  One peer at a time; a new authenticated connection
//! replaces the old one (fast reconnect after sleep / Wi-Fi drop).

use crate::shared::*;
use monkvm_core::net;
use monkvm_core::proto::{self, AgentMsg, HostMsg};
use monkvm_core::{info, warn};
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
    let listener = loop {
        match TcpListener::bind(&addr) {
            Ok(l) => break l,
            Err(e) => {
                warn!("listen {addr}: {e}; retrying");
                shared.set_error(Some(format!("{addr} dinlenemiyor: {e}")));
                std::thread::sleep(Duration::from_secs(3));
            }
        }
    };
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
        Some(AgentMsg::Hello { version, name }) if version == monkvm_core::PROTOCOL_VERSION => name,
        Some(AgentMsg::Hello { version, .. }) => {
            warn!("{peer}: protocol {version} != {}", monkvm_core::PROTOCOL_VERSION);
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
    let _ = writer.send_msg(&HostMsg::Welcome { version: monkvm_core::PROTOCOL_VERSION });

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
