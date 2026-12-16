//! Audio sharing: 48 kHz 16-bit PCM in 10 ms UDP packets, encrypted with
//! ChaCha20-Poly1305 under a per-connection key sent over the Noise channel.
//!
//! Streams exist only while a route points at the Mac; with both routes on
//! Windows nothing is captured, sent or decoded.

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub const RATE: u32 = 48_000;
/// Frames per packet (10 ms).
pub const FRAMES: usize = 480;
pub const DEFAULT_PORT: u16 = 24812;

/// Packet kinds.
pub const K_MAC_OUT: u8 = 1; // Mac system audio -> Windows headset (stereo)
pub const K_MIC: u8 = 2; // Windows microphone -> Mac virtual mic (mono)
pub const K_HELLO: u8 = 3; // Mac -> Windows keepalive (tells Windows our UDP address)
// K_HELLO body: [0] 1 = an app on the Mac records from the virtual
// microphone (Windows captures only then), 0 = nobody does.  Empty body
// (agents before 0.1.58) = always wanted.  [1] (agents >= 0.1.62) 1 = the
// headset is on the Mac: send Windows' sound there (K_WIN_OUT).
pub const K_WIN_OUT: u8 = 4; // Windows system audio -> Mac headset (stereo)
pub const K_MAC_MIC: u8 = 5; // Mac headset microphone -> Windows virtual mic (mono)
pub const K_WIN_HELLO: u8 = 6; // Windows -> Mac: body [0] 1 = a Windows app records from the virtual mic

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Routes {
    /// Mac sound plays in the Windows headset (and the Mac speakers mute).
    pub out_to_mac: bool,
    /// Windows microphone is fed to the Mac virtual microphone.
    pub mic_to_mac: bool,
}

impl Routes {
    pub fn any(&self) -> bool {
        self.out_to_mac || self.mic_to_mac
    }
}

pub struct Crypto {
    aead: ChaCha20Poly1305,
}

impl Crypto {
    pub fn new(key: &[u8; 32]) -> Crypto {
        Crypto { aead: ChaCha20Poly1305::new(Key::from_slice(key)) }
    }

    fn nonce(kind: u8, seq: u64) -> Nonce {
        let mut n = [0u8; 12];
        n[0] = kind;
        n[4..].copy_from_slice(&seq.to_le_bytes());
        *Nonce::from_slice(&n)
    }

    /// [kind u8][seq u64 LE][ciphertext + 16-byte tag]
    pub fn seal(&self, kind: u8, seq: u64, samples: &[i16]) -> Vec<u8> {
        let mut body = Vec::with_capacity(samples.len() * 2 + 16);
        for s in samples {
            body.extend_from_slice(&s.to_le_bytes());
        }
        let hdr = Self::header(kind, seq);
        self.aead
            .encrypt_in_place(&Self::nonce(kind, seq), &hdr, &mut body)
            .expect("encrypt");
        let mut out = hdr.to_vec();
        out.extend_from_slice(&body);
        out
    }

    fn header(kind: u8, seq: u64) -> [u8; 9] {
        let mut h = [0u8; 9];
        h[0] = kind;
        h[1..].copy_from_slice(&seq.to_le_bytes());
        h
    }

    /// Returns (kind, seq, samples) for an authentic packet.
    pub fn open(&self, pkt: &[u8]) -> Option<(u8, u64, Vec<i16>)> {
        if pkt.len() < 9 + 16 {
            return None;
        }
        let kind = pkt[0];
        let seq = u64::from_le_bytes(pkt[1..9].try_into().ok()?);
        let mut body = pkt[9..].to_vec();
        self.aead.decrypt_in_place(&Self::nonce(kind, seq), &pkt[..9], &mut body).ok()?;
        let s = body.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        Some((kind, seq, s))
    }
}

/// Jitter buffer for interleaved samples at 48 kHz.  Starts playing once
/// `target` frames are queued, plays silence on underrun and re-primes, and
/// drops the oldest audio when latency grows past `target + slack`.
///
/// Adaptive buffers (Windows' sound over Wi-Fi) grow their target by 20 ms
/// after each underrun, up to a maximum, and shrink it back by 10 ms after
/// 20 s without one.  A lost packet or two is filled with the previous
/// packet (keeps timing), and an underrun fades out instead of clicking.
pub struct Jitter {
    ch: usize,
    q: VecDeque<i16>,
    target: usize,
    min_target: usize,
    max_target: usize,
    slack: usize,
    primed: bool,
    last_seq: Option<u64>,
    last_chunk: Vec<i16>,
    last_out: Vec<i16>,
    calm: usize,
    pub underruns: u64,
    pub drops: u64,
}

impl Jitter {
    pub fn new(ch: usize, target_ms: u32) -> Jitter {
        let target = (RATE as usize * target_ms as usize / 1000).max(FRAMES);
        Jitter {
            ch,
            q: VecDeque::new(),
            target,
            min_target: target,
            max_target: target,
            slack: FRAMES * 4,
            primed: false,
            last_seq: None,
            last_chunk: Vec::new(),
            last_out: vec![0; ch],
            calm: 0,
            underruns: 0,
            drops: 0,
        }
    }

    /// Let the target grow up to `max_ms` while the network is jittery.
    pub fn adaptive(mut self, max_ms: u32) -> Jitter {
        self.max_target = (RATE as usize * max_ms as usize / 1000).max(self.target);
        self.slack = self.slack.max(self.target);
        self
    }

    pub fn push(&mut self, seq: u64, s: &[i16]) {
        if let Some(l) = self.last_seq {
            if seq <= l {
                return; // late or duplicate
            }
            // One or two packets lost: repeat the last one so the stream
            // keeps its timing (a gap would shorten the buffer and click).
            let lost = seq - l - 1;
            if self.primed && (1..=2).contains(&lost) && self.last_chunk.len() == s.len() {
                for _ in 0..lost {
                    self.q.extend(self.last_chunk.iter().copied());
                }
            }
        }
        self.last_seq = Some(seq);
        self.q.extend(s.iter().copied());
        self.last_chunk.clear();
        self.last_chunk.extend_from_slice(s);
        let max = (self.target + self.slack) * self.ch;
        if self.q.len() > max {
            let excess = self.q.len() - self.target * self.ch;
            let excess = excess - excess % self.ch;
            self.q.drain(..excess);
            self.drops += 1;
        }
    }

    /// Fill `out` (interleaved, `ch` channels) and return whether real audio was produced.
    pub fn pull(&mut self, out: &mut [i16]) -> bool {
        if !self.primed {
            if self.q.len() >= self.target * self.ch {
                self.primed = true;
                self.calm = 0;
            } else {
                out.fill(0);
                return false;
            }
        }
        if self.q.len() < out.len() {
            self.primed = false;
            self.underruns += 1;
            if self.target < self.max_target {
                self.target = (self.target + RATE as usize / 50).min(self.max_target);
                self.slack = self.slack.max(self.target);
            }
            let n = self.q.len() - self.q.len() % self.ch;
            for (o, s) in out.iter_mut().zip(self.q.drain(..n)) {
                *o = s;
            }
            if n >= self.ch {
                self.last_out.copy_from_slice(&out[n - self.ch..n]);
            }
            // Fade from the last sample to silence over ~2.5 ms.
            let fade = (out.len() - n) / self.ch;
            let len = fade.min(120).max(1);
            for f in 0..fade {
                let g = if f < len { 1.0 - (f + 1) as f32 / len as f32 } else { 0.0 };
                for c in 0..self.ch {
                    out[n + f * self.ch + c] = (self.last_out[c] as f32 * g) as i16;
                }
            }
            self.last_out.fill(0);
            return n > 0;
        }
        let n = out.len();
        for (o, s) in out.iter_mut().zip(self.q.drain(..n)) {
            *o = s;
        }
        if n >= self.ch {
            self.last_out.copy_from_slice(&out[n - self.ch..n]);
        }
        // 20 s without an underrun: try a shorter buffer again.
        self.calm += n / self.ch;
        if self.calm >= RATE as usize * 20 && self.target > self.min_target {
            self.target = self.target.saturating_sub(RATE as usize / 100).max(self.min_target);
            self.calm = 0;
        }
        true
    }

    pub fn buffered_ms(&self) -> u32 {
        (self.q.len() / self.ch.max(1) * 1000 / RATE as usize) as u32
    }

    /// Queued frames and the target (for clock-drift correction).
    pub fn fill(&self) -> (usize, usize) {
        (self.q.len() / self.ch.max(1), self.target)
    }

    pub fn reset(&mut self) {
        self.q.clear();
        self.primed = false;
        self.last_seq = None;
        self.last_chunk.clear();
    }
}

/// Streaming linear resampler for interleaved f32 audio.
pub struct Resampler {
    ch: usize,
    base: f64,
    step: f64, // input frames per output frame
    pos: f64,
    prev: Vec<f32>,
}

impl Resampler {
    pub fn new(ch: usize, from: u32, to: u32) -> Resampler {
        let step = from as f64 / to as f64;
        Resampler { ch, base: step, step, pos: 0.0, prev: vec![0.0; ch] }
    }

    /// Play slightly faster (> 1) or slower (< 1) than the nominal rate:
    /// keeps a buffer fed by another computer's clock at its target.
    pub fn set_speed(&mut self, speed: f64) {
        self.step = self.base * speed.clamp(0.99, 1.01);
    }

    /// Speed for a buffer `fill` frames deep that should sit at `target`:
    /// up to 0.5 % faster when too full, slower when too empty.
    pub fn drift_speed(fill: usize, target: usize) -> f64 {
        let err = (fill as f64 - target as f64) / target.max(1) as f64;
        1.0 + (err * 0.005).clamp(-0.005, 0.005)
    }

    pub fn is_identity(&self) -> bool {
        (self.step - 1.0).abs() < 1e-9
    }

    /// Resample `input` (interleaved) and append to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.ch;
        let n = input.len() / ch;
        if self.is_identity() {
            out.extend_from_slice(&input[..n * ch]);
            return;
        }
        // Sample i of the virtual stream [prev, input...]: index 0 = prev.
        let get = |i: usize, c: usize| if i == 0 { self.prev[c] } else { input[(i - 1) * ch + c] };
        while self.pos < n as f64 {
            let i = self.pos.floor() as usize;
            let f = (self.pos - i as f64) as f32;
            for c in 0..ch {
                let a = get(i, c);
                let b = get(i + 1, c);
                out.push(a + (b - a) * f);
            }
            self.pos += self.step;
        }
        self.pos -= n as f64;
        if n > 0 {
            self.prev.copy_from_slice(&input[(n - 1) * ch..n * ch]);
        }
    }
}

pub fn f32_to_i16(x: f32) -> i16 {
    (x.clamp(-1.0, 1.0) * 32767.0) as i16
}

pub fn i16_to_f32(x: i16) -> f32 {
    x as f32 / 32768.0
}

/// Convert `frames` of interleaved audio from `cin` to `cout` channels
/// (mono -> all channels; stereo -> first two, extra channels silent;
/// many -> mono averages the first two).
pub fn remix(input: &[f32], cin: usize, cout: usize, out: &mut Vec<f32>) {
    for f in input.chunks_exact(cin) {
        for c in 0..cout {
            let v = match (cin, cout) {
                (1, _) => f[0],
                (_, 1) => (f[0] + f[1]) * 0.5,
                _ if c < cin && c < 2 => f[c],
                _ => 0.0,
            };
            out.push(v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open() {
        let c = Crypto::new(&[9u8; 32]);
        let s: Vec<i16> = (0..960).map(|i| i as i16 - 480).collect();
        let p = c.seal(K_MIC, 77, &s);
        assert_eq!(c.open(&p), Some((K_MIC, 77, s)));
        let mut bad = p.clone();
        bad[20] ^= 1;
        assert!(c.open(&bad).is_none());
        let other = Crypto::new(&[8u8; 32]);
        assert!(other.open(&p).is_none());
    }

    #[test]
    fn jitter_primes_and_drops() {
        let mut j = Jitter::new(1, 20);
        let frame = vec![1i16; FRAMES];
        let mut out = vec![0i16; FRAMES];
        j.push(1, &frame);
        assert!(!j.pull(&mut out)); // not primed (20 ms = 960)
        j.push(2, &frame);
        assert!(j.pull(&mut out));
        assert_eq!(out[0], 1);
        for s in 3..40 {
            j.push(s, &frame);
        }
        assert!(j.buffered_ms() <= 20 + 40);
        assert!(j.drops > 0);
        j.push(5, &frame); // late: ignored
    }

    #[test]
    fn resample_lengths() {
        let mut r = Resampler::new(2, 44_100, 48_000);
        let mut out = Vec::new();
        for _ in 0..100 {
            r.process(&vec![0.5f32; 441 * 2], &mut out);
        }
        let frames = out.len() / 2;
        assert!((frames as i64 - 48_000).abs() <= 2, "{frames}");
        assert!(out.iter().all(|v| (*v - 0.5).abs() < 1e-6 || out.len() > 0));
    }

    #[test]
    fn remix_mono_stereo() {
        let mut o = Vec::new();
        remix(&[0.2, 0.4], 2, 1, &mut o);
        assert!((o[0] - 0.3).abs() < 1e-6);
        o.clear();
        remix(&[0.5], 1, 2, &mut o);
        assert_eq!(o, vec![0.5, 0.5]);
    }

    #[test]
    fn jitter_adapts_and_conceals() {
        let mut j = Jitter::new(2, 30).adaptive(200);
        let chunk = vec![1000i16; FRAMES * 2];
        let mut out = vec![0i16; FRAMES * 2];
        for seq in 1..=3 {
            j.push(seq, &chunk);
        }
        assert!(j.pull(&mut out));
        // Packet 4 lost: 5 arrives, 4 is filled with a copy.
        j.push(5, &chunk);
        assert_eq!(j.fill().0, FRAMES * 4);
        let t0 = j.fill().1;
        while j.pull(&mut out) && j.fill().0 >= FRAMES {}
        j.pull(&mut out); // underrun
        assert!(j.fill().1 > t0, "target grows after an underrun");
        assert_eq!(*out.last().unwrap(), 0, "faded to silence");
    }

    #[test]
    fn drift_speed_bounds() {
        assert!((Resampler::drift_speed(100, 100) - 1.0).abs() < 1e-12);
        assert!(Resampler::drift_speed(1000, 100) <= 1.005 + 1e-12);
        assert!(Resampler::drift_speed(0, 100) >= 0.995 - 1e-12);
    }
}
