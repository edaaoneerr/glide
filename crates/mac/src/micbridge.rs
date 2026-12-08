//! Link to our virtual microphone driver (packaging/macos/mic-driver).
//!
//! The driver lives in coreaudiod's sandbox and can only make outgoing
//! connections, so the agent listens on 127.0.0.1:24815 and the driver
//! says hello twice a second (with its stats).  The agent sends the PCM it
//! receives from Windows, and the Windows microphone's name, back to the
//! address the hello came from.  Off the input path: audio only.

use monkvm_core::{info, warn};
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const PORT: u16 = 24815;

#[derive(Clone, Copy, Default, Debug)]
pub struct DriverStats {
    pub version: u32,
    pub running: bool,
    pub packets: u32,
    pub reads: u32,
    pub peak: u32,
    pub underruns: u32,
    pub queued: u32,
}

struct Link {
    sock: UdpSocket,
    peer: Mutex<Option<(SocketAddr, Instant, DriverStats)>>,
    sent: std::sync::atomic::AtomicU32,
}

static LINK: OnceLock<Link> = OnceLock::new();
static BIND_ERR: Mutex<Option<String>> = Mutex::new(None);
/// Never wait on LINK from the agent's message thread (input path).
static NAME: Mutex<String> = Mutex::new(String::new());

fn link() -> Option<&'static Link> {
    LINK.get()
}

/// Bind the port, retrying for as long as it takes: the previous driver
/// (which listened there itself) holds it until coreaudiod restarts,
/// e.g. right after the driver update.
fn bind_forever() -> &'static Link {
    let mut warned = false;
    loop {
        match UdpSocket::bind(("127.0.0.1", PORT)) {
            Ok(sock) => {
                sock.set_read_timeout(Some(Duration::from_millis(500))).ok();
                *BIND_ERR.lock().unwrap() = None;
                info!("mic bridge: listening on 127.0.0.1:{PORT}");
                let _ = LINK.set(Link { sock, peer: Mutex::new(None), sent: Default::default() });
                return LINK.get().unwrap();
            }
            Err(e) => {
                if !warned {
                    warn!("mic bridge: cannot listen on {PORT} yet ({e}); retrying");
                    warned = true;
                }
                *BIND_ERR.lock().unwrap() = Some(format!("port {PORT}: {e}"));
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Start the listener (once, at agent start).
pub fn start() {
    std::thread::spawn(|| {
        let l = bind_forever();
        let mut buf = [0u8; 64];
        let mut logged = false;
        loop {
            let Ok((n, from)) = l.sock.recv_from(&mut buf) else { continue };
            if n < 4 + 28 || &buf[..4] != b"MKVH" {
                continue;
            }
            let u = |i: usize| u32::from_le_bytes(buf[4 + i * 4..8 + i * 4].try_into().unwrap());
            let st = DriverStats {
                version: u(0),
                running: u(1) != 0,
                packets: u(2),
                reads: u(3),
                peak: u(4),
                underruns: u(5),
                queued: u(6),
            };
            if !logged {
                info!("mic bridge: driver v{} says hello from {from}", st.version);
                logged = true;
            }
            *l.peer.lock().unwrap() = Some((from, Instant::now(), st));
            let name = NAME.lock().unwrap().clone();
            if !name.is_empty() {
                let mut b = b"MKVN".to_vec();
                b.extend_from_slice(name.as_bytes());
                let _ = l.sock.send_to(&b, from);
            }
        }
    });
}

fn peer() -> Option<(SocketAddr, DriverStats)> {
    let l = link()?;
    let g = l.peer.lock().unwrap();
    g.filter(|(_, t, _)| t.elapsed() < Duration::from_secs(3)).map(|(a, _, s)| (a, s))
}

/// The driver is installed, loaded and talking to us.
pub fn bind_error() -> Option<String> {
    BIND_ERR.lock().unwrap().clone()
}

pub fn connected() -> bool {
    peer().is_some()
}

/// Hand one frame of the Windows microphone to the driver.
pub fn send_pcm(pcm_le: &[u8], scratch: &mut Vec<u8>) {
    let Some(l) = link() else { return };
    let to = l.peer.lock().unwrap().map(|(a, _, _)| a);
    let Some(to) = to else { return };
    scratch.clear();
    scratch.extend_from_slice(b"MKVP");
    scratch.extend_from_slice(pcm_le);
    if l.sock.send_to(scratch, to).is_ok() {
        l.sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Name for the virtual microphone (the Windows microphone's name).
pub fn set_name(name: &str) {
    *NAME.lock().unwrap() = name.chars().take(80).collect();
}

pub fn name() -> String {
    NAME.lock().unwrap().clone()
}

/// For the panel and diagnostics.
pub fn state_json() -> serde_json::Value {
    let sent = link().map(|l| l.sent.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(0);
    match peer() {
        Some((_, s)) => serde_json::json!({
            "connected": true, "version": s.version, "running": s.running, "driver_packets": s.packets,
            "reads": s.reads, "peak": s.peak, "underruns": s.underruns, "queued": s.queued, "sent": sent,
        }),
        None => serde_json::json!({ "connected": false, "sent": sent, "error": BIND_ERR.lock().unwrap().clone() }),
    }
}

/// An app (or the sound test) records from the virtual microphone now.
pub fn app_recording() -> bool {
    peer().map_or(false, |(_, s)| s.running)
}

/// Peak of what the driver handed to apps in the last half second (0..100),
/// None when no app records from it.
pub fn delivered_peak() -> Option<u32> {
    peer().filter(|(_, s)| s.running).map(|(_, s)| s.peak)
}
