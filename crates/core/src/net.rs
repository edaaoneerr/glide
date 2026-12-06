//! Transport: TCP (Nagle off) + Noise NNpsk0 (X25519, ChaCha20-Poly1305,
//! BLAKE2s).  Both sides must know the 32 byte pre-shared key, otherwise the
//! handshake fails: only paired devices can connect.  Every frame is
//! authenticated and encrypted; nonces are per direction so reading and
//! writing run on different threads without locking each other.
//!
//! Frame: [flags u8][len u16 BE][ciphertext].  flags bit0 = more fragments
//! follow (large clipboard contents).

use base64::Engine;
use snow::{Builder, StatelessTransportState};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

const PATTERN: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
const MAX_FRAG: usize = 65535 - 16 - 3;
const MAX_MSG: usize = 16 * 1024 * 1024;

pub fn generate_key() -> String {
    let mut k = [0u8; 32];
    getrandom::getrandom(&mut k).expect("random");
    base64::engine::general_purpose::STANDARD.encode(k)
}

/// Accept keys pasted with quotes (incl. macOS "smart" quotes) or spaces.
pub fn clean_key(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')).collect()
}

pub fn parse_key(s: &str) -> Result<[u8; 32], String> {
    let v = base64::engine::general_purpose::STANDARD
        .decode(clean_key(s))
        .map_err(|e| format!("bad key: {e}"))?;
    v.try_into().map_err(|_| "key must be 32 bytes".to_string())
}

pub struct Writer {
    stream: TcpStream,
    ts: Arc<StatelessTransportState>,
    nonce: u64,
    buf: Vec<u8>,
}

pub struct Reader {
    stream: TcpStream,
    ts: Arc<StatelessTransportState>,
    nonce: u64,
    buf: Vec<u8>,
}

fn err<E: std::fmt::Display>(e: E) -> io::Error {
    io::Error::other(e.to_string())
}

fn send_raw(s: &mut TcpStream, flags: u8, data: &[u8]) -> io::Result<()> {
    let mut f = Vec::with_capacity(data.len() + 3);
    f.push(flags);
    f.extend_from_slice(&(data.len() as u16).to_be_bytes());
    f.extend_from_slice(data);
    s.write_all(&f)
}

fn recv_raw(s: &mut TcpStream, out: &mut Vec<u8>) -> io::Result<u8> {
    let mut h = [0u8; 3];
    s.read_exact(&mut h)?;
    let len = u16::from_be_bytes([h[1], h[2]]) as usize;
    out.resize(len, 0);
    s.read_exact(out)?;
    Ok(h[0])
}

fn tune(s: &TcpStream) -> io::Result<()> {
    s.set_nodelay(true)?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    Ok(())
}

/// Client side (Mac agent).
pub fn connect(stream: TcpStream, key: &[u8; 32]) -> io::Result<(Reader, Writer)> {
    tune(&stream)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut hs = Builder::new(PATTERN.parse().unwrap()).psk(0, key).build_initiator().map_err(err)?;
    let mut s = stream;
    let mut buf = vec![0u8; 1024];
    let n = hs.write_message(&[], &mut buf).map_err(err)?;
    send_raw(&mut s, 0, &buf[..n])?;
    let mut msg = Vec::new();
    recv_raw(&mut s, &mut msg)?;
    hs.read_message(&msg, &mut buf).map_err(|_| err("handshake failed (wrong key?)"))?;
    let ts = Arc::new(hs.into_stateless_transport_mode().map_err(err)?);
    s.set_read_timeout(None)?;
    finish(s, ts)
}

/// Server side (Windows host).
pub fn accept(stream: TcpStream, key: &[u8; 32]) -> io::Result<(Reader, Writer)> {
    tune(&stream)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut hs = Builder::new(PATTERN.parse().unwrap()).psk(0, key).build_responder().map_err(err)?;
    let mut s = stream;
    let mut buf = vec![0u8; 1024];
    let mut msg = Vec::new();
    recv_raw(&mut s, &mut msg)?;
    hs.read_message(&msg, &mut buf).map_err(|_| err("handshake failed (wrong key?)"))?;
    let n = hs.write_message(&[], &mut buf).map_err(err)?;
    send_raw(&mut s, 0, &buf[..n])?;
    let ts = Arc::new(hs.into_stateless_transport_mode().map_err(err)?);
    s.set_read_timeout(None)?;
    finish(s, ts)
}

// ------------------------------------------------------------- pairing --
//
// Pairing runs an unauthenticated Noise NN handshake on its own port.  Both
// sides derive a 6-digit code from the handshake hash; the person compares
// the codes on the two screens and confirms on Windows, which then sends the
// long-term key over the encrypted channel.  A man in the middle would end up
// with different handshake hashes, so the codes would not match.

const PAIR_PATTERN: &str = "Noise_NN_25519_ChaChaPoly_BLAKE2s";
pub const PAIR_PORT: u16 = 24814;
pub const DISCOVERY_PORT: u16 = 24813;
pub const DISCOVER_ASK: &[u8] = b"MONKVM?1";
pub const DISCOVER_REPLY: &[u8] = b"MONKVM!1";

fn code_from_hash(h: &[u8]) -> String {
    let v = u32::from_le_bytes([h[0], h[1], h[2], h[3]]) % 1_000_000;
    format!("{v:06}")
}

/// Mac side: returns the channel and the code to show.
pub fn pair_connect(stream: TcpStream) -> io::Result<(Reader, Writer, String)> {
    tune(&stream)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut hs = Builder::new(PAIR_PATTERN.parse().unwrap()).build_initiator().map_err(err)?;
    let mut s = stream;
    let mut buf = vec![0u8; 1024];
    let n = hs.write_message(&[], &mut buf).map_err(err)?;
    send_raw(&mut s, 0, &buf[..n])?;
    let mut msg = Vec::new();
    recv_raw(&mut s, &mut msg)?;
    hs.read_message(&msg, &mut buf).map_err(|_| err("pairing handshake failed"))?;
    let code = code_from_hash(hs.get_handshake_hash());
    let ts = Arc::new(hs.into_stateless_transport_mode().map_err(err)?);
    s.set_read_timeout(None)?;
    let (r, w) = finish(s, ts)?;
    Ok((r, w, code))
}

/// Windows side.
pub fn pair_accept(stream: TcpStream) -> io::Result<(Reader, Writer, String)> {
    tune(&stream)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut hs = Builder::new(PAIR_PATTERN.parse().unwrap()).build_responder().map_err(err)?;
    let mut s = stream;
    let mut buf = vec![0u8; 1024];
    let mut msg = Vec::new();
    recv_raw(&mut s, &mut msg)?;
    hs.read_message(&msg, &mut buf).map_err(|_| err("pairing handshake failed"))?;
    let n = hs.write_message(&[], &mut buf).map_err(err)?;
    send_raw(&mut s, 0, &buf[..n])?;
    let code = code_from_hash(hs.get_handshake_hash());
    let ts = Arc::new(hs.into_stateless_transport_mode().map_err(err)?);
    s.set_read_timeout(None)?;
    let (r, w) = finish(s, ts)?;
    Ok((r, w, code))
}

fn finish(s: TcpStream, ts: Arc<StatelessTransportState>) -> io::Result<(Reader, Writer)> {
    let r = Reader { stream: s.try_clone()?, ts: ts.clone(), nonce: 0, buf: Vec::new() };
    let w = Writer { stream: s, ts, nonce: 0, buf: vec![0u8; 65535] };
    Ok((r, w))
}

impl Writer {
    pub fn send(&mut self, payload: &[u8]) -> io::Result<()> {
        if payload.len() > MAX_MSG {
            return Err(err("message too large"));
        }
        let mut chunks = payload.chunks(MAX_FRAG).peekable();
        if payload.is_empty() {
            return self.frag(0, &[]);
        }
        while let Some(c) = chunks.next() {
            let more = chunks.peek().is_some() as u8;
            self.frag(more, c)?;
        }
        Ok(())
    }

    fn frag(&mut self, flags: u8, c: &[u8]) -> io::Result<()> {
        let n = self.ts.write_message(self.nonce, c, &mut self.buf).map_err(err)?;
        self.nonce += 1;
        let mut f = Vec::with_capacity(n + 3);
        f.push(flags);
        f.extend_from_slice(&(n as u16).to_be_bytes());
        f.extend_from_slice(&self.buf[..n]);
        self.stream.write_all(&f)
    }

    pub fn send_msg<T: serde::Serialize>(&mut self, m: &T) -> io::Result<()> {
        self.send(&crate::proto::encode(m))
    }

    pub fn shutdown(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    pub fn try_clone_stream(&self) -> io::Result<TcpStream> {
        self.stream.try_clone()
    }
}

impl Reader {
    /// Blocking read of one message.  `timeout` = max silence before error.
    pub fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Vec<u8>> {
        self.stream.set_read_timeout(timeout)?;
        let mut out = Vec::new();
        let mut plain = vec![0u8; 65535];
        loop {
            let flags = recv_raw(&mut self.stream, &mut self.buf)?;
            let n = self
                .ts
                .read_message(self.nonce, &self.buf, &mut plain)
                .map_err(|_| err("decrypt failed"))?;
            self.nonce += 1;
            out.extend_from_slice(&plain[..n]);
            if out.len() > MAX_MSG {
                return Err(err("message too large"));
            }
            if flags & 1 == 0 {
                return Ok(out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{decode, HostMsg};
    use std::net::TcpListener;

    #[test]
    fn handshake_and_roundtrip() {
        let key = parse_key(&generate_key()).unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let (mut r, mut w) = accept(s, &key).unwrap();
            let m = r.recv(Some(Duration::from_secs(2))).unwrap();
            let big = r.recv(Some(Duration::from_secs(2))).unwrap();
            w.send(&m).unwrap();
            big.len()
        });
        let (mut r, mut w) = connect(TcpStream::connect(addr).unwrap(), &key).unwrap();
        w.send_msg(&HostMsg::Key { hid: 4, down: true, repeat: false }).unwrap();
        w.send(&vec![7u8; 200_000]).unwrap();
        let echo = r.recv(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(decode::<HostMsg>(&echo).unwrap(), HostMsg::Key { hid: 4, down: true, repeat: false });
        assert_eq!(t.join().unwrap(), 200_000);
    }

    #[test]
    fn pasted_key_with_smart_quotes() {
        let k = generate_key();
        assert_eq!(parse_key(&format!("\u{2018}{k}\u{2018} ")).unwrap(), parse_key(&k).unwrap());
    }

    #[test]
    fn wrong_key_rejected() {
        let k1 = parse_key(&generate_key()).unwrap();
        let k2 = parse_key(&generate_key()).unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            accept(s, &k1).is_err()
        });
        let c = connect(TcpStream::connect(addr).unwrap(), &k2);
        assert!(t.join().unwrap());
        assert!(c.is_err());
    }

    #[test]
    fn pairing_codes_match() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let (mut r, _w, code) = pair_accept(s).unwrap();
            let m = r.recv(Some(Duration::from_secs(2))).unwrap();
            (code, m)
        });
        let (_r, mut w, code) = pair_connect(TcpStream::connect(addr).unwrap()).unwrap();
        w.send(b"hi").unwrap();
        let (code2, m) = t.join().unwrap();
        assert_eq!(code, code2);
        assert_eq!(code.len(), 6);
        assert_eq!(m, b"hi");
    }
}
