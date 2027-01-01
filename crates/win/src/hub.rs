//! The hub: executes hotkey actions, routes Mac edge events, keeps the
//! connection healthy and the monitor model current.

use crate::ddc;
use crate::displays;
use crate::shared::*;
use glide_core::config::Action;
use glide_core::layout::{Computer, Route, World};
use glide_core::proto::{AgentMsg, HostMsg};
use glide_core::{error, info, warn};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static OWN_SWITCH_AT: Mutex<Option<Instant>> = Mutex::new(None);
static WAKE_AT: Mutex<Option<Instant>> = Mutex::new(None);
static DETECTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Monitor indices currently being switched back to the Mac after wake.
static SWITCHING_BACK: Mutex<Vec<usize>> = Mutex::new(Vec::new());

pub fn note_own_switch() {
    *OWN_SWITCH_AT.lock().unwrap() = Some(Instant::now());
}

fn own_switch_elapsed() -> Duration {
    OWN_SWITCH_AT
        .lock()
        .unwrap()
        .map(|t| t.elapsed())
        .unwrap_or_else(|| Duration::from_secs(60))
}

fn note_wake() {
    *WAKE_AT.lock().unwrap() = Some(Instant::now());
    note_own_switch();
}

fn wake_elapsed() -> Duration {
    WAKE_AT
        .lock()
        .unwrap()
        .map(|t| t.elapsed())
        .unwrap_or_else(|| Duration::from_secs(60))
}

pub fn run(shared: Arc<Shared>, rx: Receiver<Event>) {
    let hb = Duration::from_millis(shared.cfg.read().unwrap().network.heartbeat_ms.clamp(100, 5000));
    let mut ping_seq = 0u32;
    let mut ping_sent: Option<(u32, Instant)> = None;
    let mut last_seen = Instant::now();
    let mut display_change_at: Option<(Instant, bool)> = None;
    let poll = shared.cfg.read().unwrap().detect.poll_secs;
    let mut last_poll = Instant::now();
    // After the Mac leaves (sleep, shutdown), monitors that showed it often
    // switch to Windows by themselves without any display event here: re-read
    // their inputs for a while so the cursor can enter them.
    let mut mac_gone_at: Option<Instant> = None;
    let mut gone_poll = Instant::now();
    // Displays turned back on by [power]: the computer whose picture comes
    // first (usually Windows, whose mouse woke everything) makes monitors
    // with automatic input selection switch to it.  Put every monitor back
    // on the input it showed before (stage 1), then re-read (stage 2).
    let mut woke_at: Option<(Instant, u8, Computer)> = None;
    // Windows' displays went dark by themselves (checked after a moment).
    let mut win_dark_at: Option<Instant> = None;
    // ... and came back by hand: their monitors return to Windows.
    let mut win_back_at: Option<(Instant, Vec<String>)> = None;
    // The Mac just connected: see `only_mac_visible`.
    let mut met_mac: Option<Instant> = None;

    refresh_win_displays(&shared);
    crate::reach::start(&shared);
    // The main display may still be the one the last session (or a Mac that
    // left meanwhile) made it: put it on a monitor Windows can use.
    crate::arrange::after_start(&shared, Duration::from_secs(3));
    // No startup DDC read-back: state.toml holds what Glide last did.
    // Manual OSD input changes are detected event-driven via display/device
    // notifications and Mac display reconfiguration callbacks.
    loop {
        let ev = match rx.recv_timeout(hb) {
            Ok(e) => Some(e),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        match ev {
            None => {}
            Some(Event::Quit) => return,
            Some(Event::Hotkey(i)) => {
                let a = shared.bindings.read().unwrap().get(i).map(|b| b.action.clone());
                if let Some(a) = a {
                    execute(&shared, &a);
                    note_own_switch();
                    woke_at = None; // the person chose: don't undo it
                    met_mac = None;
                }
            }
            Some(Event::Action(a)) => {
                execute(&shared, &a);
                note_own_switch();
                woke_at = None;
                met_mac = None;
            }
            Some(Event::ControlChanged(_)) => shared.tray_refresh(),
            Some(Event::Connected { name, peer }) => {
                info!("Mac '{name}' connected from {peer}");
                *shared.peer.lock().unwrap() = Some(format!("{name} ({peer})"));
                last_seen = Instant::now();
                shared.world.lock().unwrap().mac_connected = true;
                send_primary(&shared);
                send_visible(&shared);
                send_hotkeys(&shared);
                shared.input(InputCmd::Refresh);
                shared.set_error(None);
                crate::reach::connected(&shared);
                crate::audio::new_session();
                crate::audio::apply(&shared);
                // Inputs may have changed while the Mac was away.
                mac_gone_at = None;
                met_mac = Some(Instant::now());
                MAC_DARK.store(false, Ordering::Relaxed);
                MAC_LOCKED.store(false, Ordering::Relaxed);
                crate::power::send_keep_awake(&shared);
                crate::power::learn_mac_hw(&shared, &peer);
            }
            Some(Event::Disconnected { reason }) => {
                warn!("Mac disconnected: {reason}");
                *shared.peer.lock().unwrap() = None;
                shared.world.lock().unwrap().mac_connected = false;
                crate::audio::stop();
                MAC_PANEL.store(false, Ordering::Relaxed);
                // Safety: keyboard and mouse always come back to Windows.
                if shared.control() == Computer::Mac {
                    shared.input(InputCmd::GoLocal { point: None });
                }
                shared.input(InputCmd::Refresh);
                shared.tray_refresh();
                mac_gone_at = Some(Instant::now());
                let back = crate::reach::disconnected(&shared);
                if !back.is_empty() {
                    info!("the Mac vanished right after a switch: monitors {back:?} back to Windows");
                    use glide_core::layout::{ControlSpec, SourceOp};
                    execute(&shared, &Action {
                        label: "mac vanished".into(),
                        sources: back.into_iter().map(|i| (i, SourceOp::Set(Computer::Win))).collect(),
                        control: ControlSpec::Win,
                        audio_output: SourceOp::Keep,
                        audio_mic: SourceOp::Keep,
                    });
                    note_own_switch();
                } else if matches!(crate::reach::why(), "sleep" | "off") {
                    // It said so: its monitors show Windows now, no need to
                    // wait for a reconnection.
                    mac_gone_at = Instant::now().checked_sub(Duration::from_secs(8)).or(mac_gone_at);
                }
                gone_poll = Instant::now();
                *PENDING_SINCE.lock().unwrap() = None;
            }
            Some(Event::Agent(m)) => {
                last_seen = Instant::now();
                on_agent(&shared, m, &mut ping_sent);
            }
            Some(Event::DisplaysChanged { explicit }) => {
                let prev_exp = display_change_at.map(|(_, e)| e).unwrap_or(false);
                display_change_at = Some((Instant::now(), prev_exp || explicit));
            }
            Some(Event::DetectSources) => detect_sources(&shared, true),
            Some(Event::DisplaysWoke { by }) => {
                note_wake();
                woke_at = Some((Instant::now(), 0, by));
            }
            Some(Event::Suspending) => {
                info!("system suspending: control -> Windows");
                crate::reach::windows_slept();
                if shared.control() == Computer::Mac {
                    shared.input(InputCmd::GoLocal { point: None });
                }
            }
            Some(Event::Resumed) => {
                info!("system resumed");
                crate::reach::windows_slept();
                note_wake();
                display_change_at = Some((Instant::now(), true));
                woke_at = Some((Instant::now(), 0, Computer::Win));
                crate::arrange::after_start(&shared, Duration::from_secs(10));
            }
            Some(Event::WinDisplays { on }) => {
                if on {
                    let parked = std::mem::take(&mut *WIN_PARKED.lock().unwrap());
                    if win_dark_at.take().is_none() && !parked.is_empty() {
                        if shared.control() == Computer::Win && crate::power::windows_idle_ms() < 5_000 {
                            // Somebody woke Windows with its own mouse or
                            // keyboard: it needs its monitors to be usable.
                            info!("Windows displays on again by hand: {parked:?} back to Windows");
                            win_back_at = Some((Instant::now(), parked));
                        } else {
                            info!("Windows displays on again: {parked:?} stay on the Mac (switch them with the hotkey/panel)");
                        }
                    }
                } else {
                    info!("Windows displays off");
                    win_dark_at = Some(Instant::now());
                }
            }
            Some(Event::ReloadConfig) => crate::reload_config(&shared),
            Some(Event::LocalClipboardRich(d)) => send_clip_rich(&shared, d),
            Some(Event::LocalClipboard(text)) => {
                if shared.clipboard_echo.lock().unwrap().as_deref() != Some(text.as_str()) {
                    shared.send(HostMsg::Clipboard { text });
                }
            }
        }

        // Debounced display re-enumeration (monitor input switch = hotplug).
        if let Some((t, explicit)) = display_change_at {
            if t.elapsed() > Duration::from_millis(400) {
                display_change_at = None;
                let (added, removed) = refresh_win_displays_diff(&shared);
                let topo_changed = !added.is_empty() || !removed.is_empty();
                // Event-driven manual input change detection:
                // 1) Instant topology inference when a monitor hot-(un)plugs.
                // 2) Async DDC/CI read-back on explicit monitor/display events
                //    (WM_DISPLAYCHANGE or GUID_DEVINTERFACE_MONITOR), never on
                //    unrelated USB/Bluetooth device changes, and only while the
                //    Mac is awake and connected (so auto-switching monitors with
                //    a dark Mac cannot misreport).
                if own_switch_elapsed() > Duration::from_secs(4)
                    && wake_elapsed() > Duration::from_secs(12)
                    && shared.connected()
                    && !MAC_DARK.load(Ordering::Relaxed)
                {
                    let inferred = infer_win_display_changes(&shared, &added, &removed);
                    if !inferred
                        && (explicit || topo_changed)
                        && shared.cfg.read().unwrap().detect.on_display_change
                    {
                        detect_sources_async(&shared);
                    }
                }
                if topo_changed {
                    // A monitor came or went: Windows picked a main display
                    // by itself, put it where it belongs.
                    crate::arrange::after_switch(&shared);
                }
            }
        }
        pending_timeout(&shared);
        if let Some(t) = met_mac {
            // After a moment for the Mac's displays and whether they are lit.
            if t.elapsed() >= Duration::from_secs(20) || !shared.connected() {
                met_mac = None;
            } else if t.elapsed() >= Duration::from_millis(1500) && only_mac_visible(&shared) {
                met_mac = None;
                use glide_core::layout::SourceOp;
                execute(&shared, &Action {
                    label: "every monitor shows the Mac".into(),
                    sources: Vec::new(),
                    control: glide_core::layout::ControlSpec::Mac,
                    audio_output: SourceOp::Keep,
                    audio_mic: SourceOp::Keep,
                });
            }
        }
        if let Some(a) = crate::reach::tick(&shared) {
            execute(&shared, &a);
            note_own_switch();
            woke_at = None;
        }
        if let Some((t, stage, by)) = woke_at {
            // Monitors with automatic input selection can jump to either
            // computer as displays wake from standby (at different speeds).
            // Once wake-up settles, verify real inputs via safe standard DDC
            // VCP 0x60, re-assert any monitor that jumped to the wrong input,
            // and sync the model to hardware reality if a switch did not take.
            let _ = stage;
            if t.elapsed() >= Duration::from_secs(7) {
                woke_at = None;
                let sh = shared.clone();
                let gen = SWITCH_GEN.load(Ordering::Relaxed);
                std::thread::spawn(move || reconcile_after_wake(&sh, by, gen));
            }
        }
        if win_back_at.as_ref().is_some_and(|(t, _)| t.elapsed() >= Duration::from_secs(2)) {
            let (_, names) = win_back_at.take().unwrap();
            use glide_core::layout::{ControlSpec, SourceOp};
            let sources: Vec<_> = {
                let w = shared.world.lock().unwrap();
                names
                    .iter()
                    .filter_map(|n| w.monitor_index(n))
                    .filter(|&i| w.sources[i] == Some(Computer::Mac))
                    .map(|i| (i, SourceOp::Set(Computer::Win)))
                    .collect()
            };
            if !sources.is_empty() {
                execute(&shared, &Action {
                    label: "Windows woke".into(),
                    sources,
                    control: ControlSpec::Win,
                    audio_output: SourceOp::Keep,
                    audio_mic: SourceOp::Keep,
                });
                note_own_switch();
            }
        }
        if let Some(t) = win_dark_at {
            // Give the Mac a moment to report its own displays: when both
            // went dark together ([power]), nothing switched.
            if t.elapsed() >= Duration::from_secs(4) {
                win_dark_at = None;
                if shared.connected() && !MAC_DARK.load(Ordering::Relaxed) && !crate::power::asleep() {
                    park_win_monitors(&shared);
                }
            }
        }
        if let Some(t) = mac_gone_at {
            let on_mac = shared.world.lock().unwrap().sources.iter().any(|s| *s == Some(Computer::Mac));
            if shared.connected() || !on_mac {
                mac_gone_at = None;
            } else if t.elapsed() >= Duration::from_secs(10) && gone_poll.elapsed() >= Duration::from_secs(5) {
                // Short network hiccups reconnect within ~4 s.  Gone longer:
                // is the Mac itself gone, or only Glide on it (quit, update,
                // restart of the app)?  A Mac that is on keeps its picture
                // and its monitors stay on it: nothing moves.  Only a Mac
                // that is really away loses them to Windows; they go back
                // once it reports its displays lit again.
                gone_poll = Instant::now();
                if matches!(crate::reach::why(), "sleep" | "off") || crate::reach::silent(&shared) {
                    mac_gone_at = None;
                    park_mac_monitors(&shared, true);
                }
            }
        }
        if poll > 0 && last_poll.elapsed() >= Duration::from_secs(poll) && own_switch_elapsed() > Duration::from_secs(4) {
            last_poll = Instant::now();
            detect_sources_async(&shared);
        }

        // Diagnostics on request (support/testing): creating diag.request in
        // the config folder writes diag.txt here and diag-mac.txt from the Mac.
        let st = shared.dir.join("selftest.request");
        if st.exists() {
            let _ = std::fs::remove_file(&st);
            let sh = shared.clone();
            std::thread::spawn(move || selftest_cursor(&sh));
        }
        // Microphone self-test: Windows sends a 440 Hz tone as the microphone
        // for 4 s; the Mac reads its virtual microphone meanwhile (diag-mac.txt).
        let mt = shared.dir.join("mictest.request");
        if mt.exists() {
            let _ = std::fs::remove_file(&mt);
            crate::audio::MIC_TONE.store((4 * glide_core::audio::RATE / glide_core::audio::FRAMES as u32) as u32, Ordering::Relaxed);
            let sh = shared.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(1000));
                sh.send(HostMsg::DiagRequest);
            });
            info!("microphone self-test: tone for 4 s");
        }
        // Mac-sleep self-test (support/testing): "Sleep" -> monitors parked on
        // Windows -> switch the first monitor to the Mac -> it wakes and the
        // monitor goes back.  Result in powertest.txt.
        // Update the Mac to the version named in macupdate.request (or ours).
        let mu = shared.dir.join("macupdate.request");
        if mu.exists() {
            let v = std::fs::read_to_string(&mu).unwrap_or_default().trim().to_string();
            let _ = std::fs::remove_file(&mu);
            let v = if v.is_empty() { glide_core::VERSION.to_string() } else { v };
            info!("asking the Mac to install {v}");
            shared.send(HostMsg::UpdateTo { version: v });
        }
        let stp = shared.dir.join("soundtest.request");
        if stp.exists() {
            let _ = std::fs::remove_file(&stp);
            let sh = shared.clone();
            std::thread::spawn(move || crate::audio::sound_selftest(&sh));
        }
        let pt = shared.dir.join("powertest.request");
        if pt.exists() {
            let _ = std::fs::remove_file(&pt);
            let sh = shared.clone();
            std::thread::spawn(move || power_selftest(&sh));
        }
        let req = shared.dir.join("diag.request");
        if req.exists() {
            let _ = std::fs::remove_file(&req);
            crate::diag::write_report(&shared);
            shared.send(HostMsg::DiagRequest);
            info!("diagnostics requested");
        }

        // Heartbeat
        if shared.connected() {
            if ping_sent.map_or(true, |(_, t)| t.elapsed() >= hb) {
                push_mac_state(&shared); // only while the Mac panel is open
                ping_seq = ping_seq.wrapping_add(1);
                shared.send(HostMsg::Ping { seq: ping_seq });
                ping_sent = Some((ping_seq, Instant::now()));
            }
            if last_seen.elapsed() > hb * 4 {
                warn!("heartbeat lost ({} ms)", last_seen.elapsed().as_millis());
                crate::net_host::drop_connection(&shared, "heartbeat timeout");
                last_seen = Instant::now();
            }
        }
    }
}

fn on_agent(shared: &Arc<Shared>, m: AgentMsg, ping_sent: &mut Option<(u32, Instant)>) {
    match m {
        AgentMsg::Hello { .. } => {}
        AgentMsg::Cursor { display, x, y } => {
            *shared.mac_cursor.lock().unwrap() = Some((display, x, y));
        }
        AgentMsg::Displays { displays } => {
            info!("Mac displays: {}", displays.iter().map(|d| format!("{} {:?}", d.key, d.rect)).collect::<Vec<_>>().join(", "));
            let (prev_keys, new_keys, learned) = {
                let mut w = shared.world.lock().unwrap();
                let prev: Vec<String> = w.displays[Computer::Mac.idx()].iter().map(|d| d.key.clone()).collect();
                let next: Vec<String> = displays.iter().map(|d| d.key.clone()).collect();
                w.displays[Computer::Mac.idx()] = displays;
                let learned = w.learn_aliases(Computer::Mac);
                (prev, next, learned)
            };
            persist_aliases(shared, learned);
            let added: Vec<String> = new_keys.iter().filter(|k| !prev_keys.contains(k)).cloned().collect();
            let removed: Vec<String> = prev_keys.iter().filter(|k| !new_keys.contains(k)).cloned().collect();
            let topo_changed = !added.is_empty() || !removed.is_empty();
            let inferred = if !prev_keys.is_empty()
                && own_switch_elapsed() > Duration::from_secs(4)
                && wake_elapsed() > Duration::from_secs(12)
                && !MAC_DARK.load(Ordering::Relaxed)
            {
                infer_mac_display_changes(shared, &added, &removed)
            } else {
                false
            };
            if !inferred {
                if topo_changed
                    && !prev_keys.is_empty()
                    && own_switch_elapsed() > Duration::from_secs(4)
                    && wake_elapsed() > Duration::from_secs(12)
                    && !MAC_DARK.load(Ordering::Relaxed)
                    && shared.cfg.read().unwrap().detect.on_display_change
                {
                    detect_sources_async(shared);
                }
                send_visible(shared);
                shared.input(InputCmd::Refresh);
                shared.tray_refresh();
            }
        }
        AgentMsg::Edge { display, x, y, dir } => {
            if shared.control() != Computer::Mac {
                return;
            }
            *shared.mac_cursor.lock().unwrap() = Some((display.clone(), x, y));
            let r = shared.world.lock().unwrap().route(Computer::Mac, &display, x, y, dir);
            match r {
                Route::Switch { to: Computer::Win, x, y, .. } => {
                    shared.stats.edge_switches.fetch_add(1, Ordering::Relaxed);
                    shared.input(InputCmd::GoLocal { point: Some((x as i32, y as i32)) });
                }
                Route::Warp { x, y } => {
                    shared.send(HostMsg::Warp { x, y });
                }
                _ if MAC_LOCKED.load(Ordering::Relaxed) => info!("Mac edge {dir:?} at ({x},{y}) on {display} -> {r:?}"),
                _ => {}
            }
        }
        // Handled on the input thread (see net_host).
        AgentMsg::LocalEdge { .. } | AgentMsg::RMove { .. } | AgentMsg::RButton { .. } | AgentMsg::RWheel { .. } | AgentMsg::RKey { .. } => {}
        AgentMsg::AudioState { ok, text } => {
            if ok {
                info!("Mac audio: {text}");
                *shared.audio_note.lock().unwrap() = None;
            } else {
                warn!("Mac audio: {text}");
                *shared.audio_note.lock().unwrap() = Some(text);
            }
            shared.tray_refresh();
        }
        AgentMsg::UiCommand { json } => {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&json) else { return };
            match v["cmd"].as_str() {
                Some("ready") => {
                    MAC_PANEL.store(true, Ordering::Relaxed);
                    crate::audio::list_inputs_async(shared);
                }
                Some("closed") => {
                    MAC_PANEL.store(false, Ordering::Relaxed);
                    return;
                }
                _ => ui_command(shared, &v, true),
            }
            push_mac_state(shared);
        }
        AgentMsg::MacAudio { output, bluetooth } => crate::audio::mac_output(shared, output, bluetooth),
        AgentMsg::AudioToggle { output } => {
            use glide_core::layout::SourceOp;
            if output {
                crate::audio::set_route(shared, SourceOp::Toggle, SourceOp::Keep);
            } else {
                crate::audio::set_route(shared, SourceOp::Keep, SourceOp::Toggle);
            }
        }
        AgentMsg::ClipChunk { id, last, data } => {
            static ASM: Mutex<Option<glide_core::clip::Assembler>> = Mutex::new(None);
            let done = ASM.lock().unwrap().get_or_insert_with(Default::default).push(id, last, &data);
            if let Some(d) = done {
                if let Some(t) = &d.text {
                    *shared.clipboard_echo.lock().unwrap() = Some(t.clone());
                }
                crate::tray::set_clipboard_rich(&d);
            }
        }
        AgentMsg::Clipboard { text } => {
            *shared.clipboard_echo.lock().unwrap() = Some(text.clone());
            crate::tray::set_clipboard(&text);
        }
        AgentMsg::Hotkey { index } => {
            shared.event(Event::Hotkey(index as usize));
        }
        AgentMsg::Ping { seq } => {
            shared.send(HostMsg::Pong { seq });
        }
        AgentMsg::Pong { seq } => {
            if let Some((s, t)) = *ping_sent {
                if s == seq {
                    shared.stats.last_rtt_us.store(t.elapsed().as_micros() as u64, Ordering::Relaxed);
                }
            }
        }
        AgentMsg::Diag { text } => {
            let p = shared.dir.join("diag-mac.txt");
            let _ = std::fs::write(&p, text);
            info!("Mac diagnostics written to {}", p.display());
        }
        AgentMsg::PermissionMissing { what } => {
            error!("Mac: permission missing: {what}");
            shared.set_error(Some(format!("Mac izni eksik: {what}")));
        }
    }
}

/// Send an image clipboard to the Mac in paced chunks on a helper thread,
/// so mouse/keyboard messages are never queued behind a large picture.
fn send_clip_rich(shared: &Arc<Shared>, d: glide_core::clip::ClipData) {
    use std::sync::atomic::AtomicU32;
    static NEXT: AtomicU32 = AtomicU32::new(1);
    if !shared.connected() {
        return;
    }
    let size = d.size();
    let Some(parts) = glide_core::clip::split(&d) else {
        warn!("clipboard image too large ({size} bytes), not sent");
        return;
    };
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let sh = shared.clone();
    let _ = std::thread::Builder::new().name("clip-send".into()).spawn(move || {
        let t0 = Instant::now();
        let n = parts.len();
        for (last, data) in parts {
            if !sh.send(HostMsg::ClipChunk { id, last, data }) {
                return;
            }
            if !last {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        info!("clipboard image sent ({size} bytes, {n} chunks, {} ms)", t0.elapsed().as_millis());
    });
}

/// Store monitor ids learned from per-input EDID variants in config.toml.
fn persist_aliases(shared: &Arc<Shared>, learned: Vec<(usize, String)>) {
    if learned.is_empty() || crate::lockscreen::is_helper() {
        return;
    }
    let names: Vec<String> = {
        let w = shared.world.lock().unwrap();
        learned.iter().map(|(i, _)| w.monitors[*i].name.clone()).collect()
    };
    {
        let mut guard = shared.cfg.write().unwrap();
        let cfg = &mut *guard;
        for ((_, id), name) in learned.iter().zip(&names) {
            if let Some(m) = cfg.monitors.iter_mut().find(|m| &m.name == name) {
                let was_primary = !cfg.mac.primary.trim().is_empty()
                    && m.id
                        .split('|')
                        .any(|p| !p.trim().is_empty() && glide_core::edid::key_matches(&cfg.mac.primary, p.trim()));
                info!("monitor {name}: learned id alias -> {id}");
                m.id = id.clone();
                if was_primary {
                    cfg.mac.primary = id.clone();
                }
            }
        }
        if let Err(e) = cfg.save(&shared.cfg_path) {
            warn!("saving learned monitor ids failed: {e}");
        }
    }
    send_primary(shared);
}

/// Tell the Mac which display is the preferred primary (with full EDID aliases)
/// and the physical desk layout so macOS arranges dual monitors to match.
pub fn send_primary(shared: &Arc<Shared>) {
    let id = shared.cfg.read().unwrap().primary_id();
    let layout = {
        let w = shared.world.lock().unwrap();
        w.monitors
            .iter()
            .map(|m| (m.id.clone(), m.phys.x, m.phys.y, m.phys.w, m.phys.h))
            .collect()
    };
    shared.send(HostMsg::Primary { id, layout });
}

pub fn send_visible(shared: &Arc<Shared>) {
    let w = shared.world.lock().unwrap();
    // Only displays that belong to a configured monitor showing the Mac; an
    // empty list means "no restriction" on the Mac side.
    let keys = w.cursor_displays(Computer::Mac).iter().map(|d| d.key.clone()).collect();
    let park = w.park_point(Computer::Mac);
    drop(w);
    shared.send(HostMsg::Visible { keys, park });
}

pub fn send_hotkeys(shared: &Arc<Shared>) {
    use glide_core::hotkey::Trigger;
    let list = shared
        .bindings
        .read()
        .unwrap()
        .iter()
        .map(|b| match b.hotkey.trigger {
            Trigger::Key(h) => (b.action.label.clone(), b.hotkey.mods, h),
            Trigger::Mouse(_) => (b.action.label.clone(), b.hotkey.mods, 0),
        })
        .collect();
    shared.send(HostMsg::Hotkeys { list });
}

pub fn refresh_win_displays(shared: &Arc<Shared>) {
    let _ = refresh_win_displays_diff(shared);
}

fn refresh_win_displays_diff(shared: &Arc<Shared>) -> (Vec<String>, Vec<String>) {
    let ds = displays::enumerate();
    info!(
        "Windows displays: {}",
        ds.iter().map(|d| format!("{} {} {:?} winddc#{}", d.os.key, d.gdi_name, d.os.rect, d.winddc_index)).collect::<Vec<_>>().join(", ")
    );
    let (prev_keys, new_keys, learned) = {
        let mut w = shared.world.lock().unwrap();
        let prev: Vec<String> = w.displays[Computer::Win.idx()].iter().map(|d| d.key.clone()).collect();
        let next: Vec<String> = ds.iter().map(|d| d.os.key.clone()).collect();
        w.displays[Computer::Win.idx()] = ds.iter().map(|d| d.os.clone()).collect();
        let learned = w.learn_aliases(Computer::Win);
        (prev, next, learned)
    };
    persist_aliases(shared, learned);
    // Keep the last known handle of monitors Windows dropped (needed to switch
    // them back when the monitor hot-unplugs on input change).
    let mut cache = shared.win_displays.lock().unwrap();
    for d in ds {
        cache.retain(|c| c.os.key != d.os.key);
        cache.push(d);
    }
    drop(cache);
    shared.input(InputCmd::Refresh);
    shared.tray_refresh();
    let added = new_keys.iter().filter(|k| !prev_keys.contains(k)).cloned().collect();
    let removed = prev_keys.iter().filter(|k| !new_keys.contains(k)).cloned().collect();
    (added, removed)
}

/// Infer manual monitor input changes from Windows hotplug/unplug events.
/// Returns true if any monitor's source was updated.
fn infer_win_display_changes(shared: &Arc<Shared>, added: &[String], removed: &[String]) -> bool {
    if added.is_empty() && removed.is_empty() {
        return false;
    }
    let mut changed = false;
    {
        let mut w = shared.world.lock().unwrap();
        for i in 0..w.monitors.len() {
            if w.monitors[i].fixed.is_some() {
                continue;
            }
            let id = w.monitors[i].id.clone();
            let name = w.monitors[i].name.clone();
            if removed.iter().any(|k| glide_core::edid::key_matches(&id, k))
                && w.display_of(Computer::Win, i).is_none()
                && w.display_of(Computer::Mac, i).is_some()
                && w.sources[i] != Some(Computer::Mac)
            {
                info!("{name}: left Windows while present on Mac -> Mac (manual switch)");
                w.sources[i] = Some(Computer::Mac);
                changed = true;
            } else if added.iter().any(|k| glide_core::edid::key_matches(&id, k))
                && w.display_of(Computer::Mac, i).is_none()
                && w.sources[i] == Some(Computer::Mac)
            {
                info!("{name}: appeared on Windows while absent on Mac -> Windows (manual switch)");
                w.sources[i] = Some(Computer::Win);
                changed = true;
            }
        }
    }
    if changed {
        apply_external_source_changes(shared);
    }
    changed
}

/// Infer manual monitor input changes from Mac display hotplug/unplug events.
/// Returns true if any monitor's source was updated.
fn infer_mac_display_changes(shared: &Arc<Shared>, added: &[String], removed: &[String]) -> bool {
    if added.is_empty() && removed.is_empty() {
        return false;
    }
    let mut changed = false;
    {
        let mut w = shared.world.lock().unwrap();
        for i in 0..w.monitors.len() {
            if w.monitors[i].fixed.is_some() {
                continue;
            }
            let id = w.monitors[i].id.clone();
            let name = w.monitors[i].name.clone();
            if added.iter().any(|k| glide_core::edid::key_matches(&id, k))
                && w.display_of(Computer::Win, i).is_none()
                && w.sources[i] == Some(Computer::Win)
            {
                info!("{name}: appeared on Mac while absent on Windows -> Mac (manual switch)");
                w.sources[i] = Some(Computer::Mac);
                changed = true;
            } else if removed.iter().any(|k| glide_core::edid::key_matches(&id, k))
                && w.display_of(Computer::Mac, i).is_none()
                && w.display_of(Computer::Win, i).is_some()
                && w.sources[i] == Some(Computer::Mac)
            {
                info!("{name}: left Mac while present on Windows -> Windows (manual switch)");
                w.sources[i] = Some(Computer::Win);
                changed = true;
            }
        }
    }
    if changed {
        apply_external_source_changes(shared);
    }
    changed
}

/// Current cursor as (monitor, relative x, relative y).
fn cursor_monitor(shared: &Shared, w: &World) -> Option<(usize, f64, f64)> {
    let (c, x, y) = match shared.control() {
        Computer::Win => {
            let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) };
            (Computer::Win, p.x as f64, p.y as f64)
        }
        Computer::Mac => {
            let mc = shared.mac_cursor.lock().unwrap().clone()?;
            let d = w.displays[1].iter().find(|d| d.key == mc.0)?;
            let (x, y) = if d.rect.contains(mc.1, mc.2) { (mc.1, mc.2) } else { d.rect.center() };
            (Computer::Mac, x, y)
        }
    };
    let d = w.display_at(c, x, y)?;
    let m = w.monitor_of(c, &d.key)?;
    Some((m, (x - d.rect.x) / d.rect.w, (y - d.rect.y) / d.rect.h))
}

/// Is this a restart?  Windows does not say so in its message, but it notes
/// every shutdown in the System log when it is asked for (User32, event 1074;
/// its fifth value is "restart" or "power off" in Windows' language).
/// Anything unclear is taken for a shutdown.
fn restarting() -> bool {
    let t = Instant::now();
    // The note can come a moment after the message.
    let what = loop {
        let w = shutdown_note();
        if w.is_some() || t.elapsed() > Duration::from_millis(600) {
            break w;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    info!("session end: Windows notes {what:?} ({} ms)", t.elapsed().as_millis());
    what.is_some_and(|w| is_restart(&w))
}

fn is_restart(what: &str) -> bool {
    let w = what.to_lowercase();
    ["restart", "reboot", "yeniden"].iter().any(|k| w.contains(k))
}

/// Value five of the newest event 1074 of the last ten minutes.
fn shutdown_note() -> Option<String> {
    use std::ptr::null_mut;
    use windows_sys::Win32::System::EventLog::*;
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (log, q) = (wide("System"), wide("*[System[Provider[@Name='User32'] and EventID=1074 and TimeCreated[timediff(@SystemTime) <= 600000]]]"));
    unsafe {
        let r = EvtQuery(0, log.as_ptr(), q.as_ptr(), EvtQueryChannelPath | EvtQueryReverseDirection);
        if r == 0 {
            return None;
        }
        let (mut ev, mut n) = (0isize, 0u32);
        let got = EvtNext(r, 1, &mut ev, 200, 0, &mut n) != 0 && n == 1;
        let mut xml = None;
        if got {
            let (mut used, mut props) = (0u32, 0u32);
            EvtRender(0, ev, EvtRenderEventXml, 0, null_mut(), &mut used, &mut props);
            let mut b = vec![0u16; used as usize / 2 + 1];
            if EvtRender(0, ev, EvtRenderEventXml, (b.len() * 2) as u32, b.as_mut_ptr() as _, &mut used, &mut props) != 0 {
                xml = Some(String::from_utf16_lossy(&b));
            }
            EvtClose(ev);
        }
        EvtClose(r);
        note_value(&xml?)
    }
}

fn note_value(xml: &str) -> Option<String> {
    let at = xml.find("param5")?;
    let rest = &xml[at..];
    let (from, to) = (rest.find('>')? + 1, rest.find("</")?);
    (from <= to).then(|| rest[from..to].trim().to_string())
}

/// Windows shuts down while the Mac is lit: its monitors go to the Mac now,
/// and that is remembered, so the next start finds mouse and keyboard there.
/// After a restart the person usually goes on with Windows: nothing moves.
/// Runs on the window thread; Windows waits for it.
pub fn session_ending(shared: &Arc<Shared>, flags: u32) {
    const CLOSEAPP: u32 = 0x1;
    const LOGOFF: u32 = 0x8000_0000;
    info!("Windows ends the session (flags {flags:#x})");
    if flags & (CLOSEAPP | LOGOFF) != 0 || restarting() {
        return;
    }
    if !shared.connected() || MAC_DARK.load(Ordering::Relaxed) {
        info!("session end: no Mac picture, monitors stay");
        return;
    }
    let give: Vec<usize> = {
        let w = shared.world.lock().unwrap();
        (0..w.monitors.len())
            .filter(|&i| w.monitors[i].fixed.is_none() && w.sources[i] == Some(Computer::Win) && w.display_of(Computer::Mac, i).is_some())
            .collect()
    };
    if give.is_empty() {
        return;
    }
    SWITCH_GEN.fetch_add(1, Ordering::Relaxed);
    let t = Instant::now();
    let (tx, rx) = std::sync::mpsc::channel();
    for &i in &give {
        let (sh, tx) = (shared.clone(), tx.clone());
        std::thread::spawn(move || {
            let _ = tx.send((i, switch_one(&sh, i, Computer::Mac)));
        });
    }
    drop(tx);
    while let Ok((i, r)) = rx.recv_timeout(Duration::from_millis(3500).saturating_sub(t.elapsed())) {
        info!("session end: monitor {i} -> Mac {r:?} after {} ms", t.elapsed().as_millis());
        if r.is_ok() {
            // Saved one by one: Windows may not wait for the rest.
            shared.world.lock().unwrap().sources[i] = Some(Computer::Mac);
            crate::save_state(shared);
        }
    }
    // Nothing may move them any more.
    crate::quit(shared);
}

/// Windows has the mouse and keyboard, but every monitor shows the Mac.  So
/// it is after Windows started (or the Mac came back) with the Mac on all
/// monitors: no edge leads there, as the cursor is on no visible monitor.
fn only_mac_visible(shared: &Shared) -> bool {
    if shared.control() != Computer::Win || MAC_DARK.load(Ordering::Relaxed) {
        return false;
    }
    let w = shared.world.lock().unwrap();
    !w.displays[Computer::Win.idx()].is_empty()
        && w.visible_displays(Computer::Win).is_empty()
        && (0..w.monitors.len()).any(|i| w.mon_visible_on(Computer::Mac, i))
}

pub fn execute(shared: &Arc<Shared>, a: &Action) {
    let t0 = Instant::now();
    // Not without the Mac: a monitor switched to a computer that sends no
    // picture goes black and traps the cursor (see reach.rs).
    let Some(a) = &crate::reach::hold_back(shared, a) else {
        shared.input(InputCmd::Refresh);
        return;
    };
    let prev = shared.control();
    let (changed, placement) = {
        let mut w = shared.world.lock().unwrap();
        let cur = cursor_monitor(shared, &w);
        let changed = w.apply_sources(&a.sources);
        let p = w.place(prev, cur, a.control);
        (changed, p)
    };
    info!("action {}: sources {:?} -> control {:?} at {:?}", a.label, changed, placement.control, placement.point);

    // 1. Monitors (slow, parallel, off this thread).
    if !changed.is_empty() {
        crate::save_state(shared);
        let changed = defer_mac_switches(shared, changed);
        crate::reach::sent_to_mac(changed.iter().filter(|(_, c)| *c == Computer::Mac).map(|(i, _)| *i).collect());
        check_mac_sees(shared, changed.iter().filter(|(_, c)| *c == Computer::Mac).map(|(i, _)| *i).collect());
        switch_monitors(shared, changed);
        crate::arrange::after_switch(shared);
    }
    // 2. Tell the Mac which of its displays are visible now.
    send_visible(shared);
    // 3. Keyboard/mouse.
    match (prev, placement.control) {
        (_, Computer::Mac) if !shared.connected() => {
            shared.input(InputCmd::GoLocal { point: None });
        }
        (Computer::Win, Computer::Mac) => {
            let (x, y) = placement.point.as_ref().map(|p| (p.1, p.2)).unwrap_or((100.0, 100.0));
            *shared.mac_cursor.lock().unwrap() = placement.point.clone();
            shared.input(InputCmd::GoRemote { x, y });
        }
        (Computer::Mac, Computer::Mac) => {
            if let Some((k, x, y)) = placement.point {
                *shared.mac_cursor.lock().unwrap() = Some((k, x, y));
                shared.send(HostMsg::Warp { x, y });
            }
        }
        (_, Computer::Win) => {
            shared.input(InputCmd::GoLocal { point: placement.point.map(|p| (p.1 as i32, p.2 as i32)) });
        }
    }
    if a.audio_output != glide_core::layout::SourceOp::Keep || a.audio_mic != glide_core::layout::SourceOp::Keep {
        crate::audio::set_route(shared, a.audio_output, a.audio_mic);
    }
    info!("action {} dispatched in {} us", a.label, t0.elapsed().as_micros());
    shared.tray_refresh();
}

/// How long the Mac gets to light a monitor it was just given.
const MAC_SEES_WITHIN: Duration = Duration::from_secs(7);

/// A Mac can have a monitor plugged in and still not drive it (another
/// monitor holds both of its display engines): switched to the Mac it stays
/// black.  A few seconds after a switch, take such a monitor back.
fn check_mac_sees(shared: &Arc<Shared>, sent: Vec<usize>) {
    if sent.is_empty() {
        return;
    }
    let sh = shared.clone();
    let gen = SWITCH_GEN.load(Ordering::Relaxed);
    std::thread::spawn(move || {
        std::thread::sleep(MAC_SEES_WITHIN);
        if SWITCH_GEN.load(Ordering::Relaxed) != gen || !sh.connected() || MAC_DARK.load(Ordering::Relaxed) {
            return;
        }
        let missing: Vec<(usize, String)> = {
            let w = sh.world.lock().unwrap();
            // Counted, not only matched by id: the Mac may know a monitor
            // under an id Glide has not learned yet.
            let lit = w.displays[Computer::Mac.idx()].iter().filter(|d| !d.builtin).count();
            let given = (0..w.monitors.len()).filter(|&i| w.monitors[i].fixed.is_none() && w.sources[i] == Some(Computer::Mac)).count();
            if lit >= given {
                return;
            }
            sent.into_iter()
                .filter(|&i| i < w.monitors.len() && w.sources[i] == Some(Computer::Mac) && w.display_of(Computer::Mac, i).is_none())
                .map(|i| (i, w.monitors[i].name.clone()))
                .collect()
        };
        if missing.is_empty() {
            return;
        }
        use glide_core::layout::{ControlSpec, SourceOp};
        warn!("the Mac does not drive {missing:?}: back to Windows");
        let names = missing.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(", ");
        sh.event(Event::Action(Action {
            label: "not seen by the Mac".into(),
            sources: missing.iter().map(|(i, _)| (*i, SourceOp::Set(Computer::Win))).collect(),
            control: ControlSpec::Dynamic,
            audio_output: SourceOp::Keep,
            audio_mic: SourceOp::Keep,
        }));
        let text = if crate::tray::turkish(&sh) {
            format!("Mac {names} monitörünü görmüyor. Monitör Windows'a geri alındı.")
        } else {
            format!("The Mac does not see {names}. The monitor went back to Windows.")
        };
        sh.set_error(Some(text.clone()));
        crate::tray::notify(&sh, text);
    });
}

fn switch_monitors(shared: &Arc<Shared>, changed: Vec<(usize, Computer)>) {
    let cfg = shared.cfg.read().unwrap().clone();
    let world_mons = shared.world.lock().unwrap().monitors.clone();
    let mut handles = Vec::new();
    for (mi, to) in changed {
        let mon = world_mons[mi].clone();
        let Some(mc) = cfg.monitors.iter().find(|m| m.name == mon.name).cloned() else { continue };
        let disp = shared
            .win_displays
            .lock()
            .unwrap()
            .iter()
            .find(|d| glide_core::edid::key_matches(&mon.id, &d.os.key))
            .cloned();
        let sh = shared.clone();
        handles.push(std::thread::spawn(move || {
            let Some(d) = disp else {
                error!("{}: monitor {} not found on Windows, cannot switch", mon.name, mon.id);
                sh.set_error(Some(format!("{} Windows'ta bulunamadı", mon.name)));
                return;
            };
            let methods: Vec<_> = mc.switches.iter().filter(|s| Computer::parse(&s.to) == Some(to)).collect();
            let t = Instant::now();
            match ddc::switch(&d, &methods) {
                Ok(m) => info!("{} -> {} via {m} in {} ms", mon.name, to.name(), t.elapsed().as_millis()),
                Err(e) => {
                    error!("{} -> {} failed: {e}", mon.name, to.name());
                    sh.set_error(Some(format!("{} geçişi başarısız", mon.name)));
                    // The monitor did not switch: keep the model (and the saved
                    // state) on what it really shows, or Windows would lose it.
                    {
                        let mut w = sh.world.lock().unwrap();
                        if w.sources[mi] == Some(to) {
                            w.sources[mi] = Some(to.other());
                        }
                    }
                    crate::save_state(&sh);
                    send_visible(&sh);
                    sh.input(InputCmd::Refresh);
                    sh.tray_refresh();
                }
            }
        }));
    }
    // Do not block the hub: a detached joiner just logs.
    std::thread::spawn(move || {
        for h in handles {
            let _ = h.join();
        }
    });
}

// ------------------------------------------- Mac displays dark / light --
//
// A monitor with automatic input selection leaves the Mac's input as soon as
// the Mac's picture goes away (display sleep, system sleep) and shows
// Windows; its DDC input value keeps saying "Mac" (ASUS) or nothing (LG), so
// it cannot be read back.  The Mac reports its displays going dark/light
// (`mac_displays`): dark -> its monitors count as Windows ("parked", so the
// cursor can enter them); light again -> parked monitors go back to the Mac.

/// The Mac is on its lock screen.
pub static MAC_LOCKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MAC_DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Monitors (by name) to give back to the Mac when its displays light up.
static PARKED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Switches to the Mac waiting for its displays to wake (asked at).
static PENDING_SINCE: Mutex<Option<Instant>> = Mutex::new(None);
/// Bumped whenever the person moves monitors or the Mac goes dark: a
/// switch-back still retrying (switch_back_to_mac) then gives up.
static SWITCH_GEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Does anything wait for the Mac's picture (wake it with Windows)?
pub fn mac_needed(shared: &Arc<Shared>) -> bool {
    if !PARKED.lock().unwrap().is_empty() || shared.control() == Computer::Mac {
        return true;
    }
    let w = shared.world.lock().unwrap();
    w.sources.iter().any(|s| *s == Some(Computer::Mac))
}

/// Mac monitors -> Windows in the model (they show Windows now by
/// themselves).  `remember`: give them back when the Mac lights up again.
pub fn park_mac_monitors(shared: &Arc<Shared>, remember: bool) {
    SWITCH_GEN.fetch_add(1, Ordering::Relaxed);
    let names: Vec<String> = {
        let mut w = shared.world.lock().unwrap();
        let mut v = Vec::new();
        for i in 0..w.monitors.len() {
            if w.monitors[i].fixed.is_none() && w.sources[i] == Some(Computer::Mac) {
                w.sources[i] = Some(Computer::Win);
                v.push(w.monitors[i].name.clone());
            }
        }
        v
    };
    {
        let mut p = PARKED.lock().unwrap();
        if remember {
            for n in &names {
                if !p.contains(n) {
                    p.push(n.clone());
                }
            }
        } else {
            p.clear();
        }
    }
    if names.is_empty() {
        return;
    }
    info!("Mac dark: {:?} now count as Windows{}", names, if remember { " (back to the Mac when it wakes)" } else { "" });
    crate::save_state(shared);
    // Windows sees them again: the main display goes back too.
    crate::arrange::after_switch(shared);
    send_visible(shared);
    if shared.control() == Computer::Mac {
        shared.input(InputCmd::GoLocal { point: None });
    }
    shared.input(InputCmd::Refresh);
    shared.tray_refresh();
}

/// Monitors that went over to the Mac because Windows' displays turned off.
static WIN_PARKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Windows' displays turned off by themselves while the Mac is awake:
/// monitors with automatic input selection now show the Mac.  Their input
/// cannot be read back (LG answers nothing, ASUS keeps its old value), so
/// the model follows what they do: Windows monitors -> Mac.
fn park_win_monitors(shared: &Arc<Shared>) {
    SWITCH_GEN.fetch_add(1, Ordering::Relaxed);
    let names: Vec<String> = {
        let mut w = shared.world.lock().unwrap();
        let mut v = Vec::new();
        for i in 0..w.monitors.len() {
            if w.monitors[i].fixed.is_none() && w.sources[i] == Some(Computer::Win) {
                w.sources[i] = Some(Computer::Mac);
                v.push(w.monitors[i].name.clone());
            }
        }
        v
    };
    if names.is_empty() {
        return;
    }
    info!("Windows dark: {:?} now show the Mac (automatic input)", names);
    *WIN_PARKED.lock().unwrap() = names;
    crate::save_state(shared);
    send_visible(shared);
    shared.input(InputCmd::Refresh);
    shared.tray_refresh();
}

/// The Mac's displays are lit: switch parked / waiting monitors to it.
fn unpark_mac_monitors(shared: &Arc<Shared>) {
    note_wake();
    // They stay in PARKED until they are really back: a connection that
    // drops again meanwhile must not make Glide forget them.
    let names: Vec<String> = PARKED.lock().unwrap().clone();
    *PENDING_SINCE.lock().unwrap() = None;
    if names.is_empty() {
        return;
    }
    let (list, names): (Vec<usize>, Vec<String>) = {
        let w = shared.world.lock().unwrap();
        names.into_iter().filter_map(|n| w.monitor_index(&n).map(|i| (i, n))).unzip()
    };
    info!("Mac awake: {:?} back to the Mac (switching, model follows once it took)", names);
    for (mi, name) in list.into_iter().zip(names) {
        if SWITCHING_BACK.lock().unwrap().contains(&mi) {
            continue; // on its way (it looks again before it gives up)
        }
        SWITCHING_BACK.lock().unwrap().push(mi);
        let sh = shared.clone();
        std::thread::spawn(move || {
            let _guard = SwitchBackGuard(mi);
            let waits = || PARKED.lock().unwrap().contains(&name);
            while waits() && sh.connected() && !MAC_DARK.load(Ordering::Relaxed) {
                let gen = SWITCH_GEN.load(Ordering::Relaxed);
                if switch_back_to_mac(&sh, mi, gen, &name) {
                    break;
                }
            }
        });
    }
}

struct SwitchBackGuard(usize);
impl Drop for SwitchBackGuard {
    fn drop(&mut self) {
        SWITCHING_BACK.lock().unwrap().retain(|&x| x != self.0);
    }
}

/// One monitor goes back to the Mac after its displays lit up.  The monitor
/// may itself be just waking from standby ([power] turned everything off):
///
/// 1. Early DDC writes fail while the panel is initializing, and the `winddc`
///    command fallback exits 0 even when it did nothing — so prefer native
///    `ddc`/`nvapi` during wake retries instead of treating `command` exit 0
///    as success.
/// 2. Monitors like ASUS VG27A auto-switch to Windows HDMI on wake while
///    leaving their internal VCP 0x60 register at the old Mac code (15); a
///    plain `VCP 0x60 = 15` write is then ignored as a no-op!  Bouncing
///    `Win -> 600 ms -> Mac` forces the monitor firmware to re-select Mac.
///
/// Returns false if it was interrupted before the monitor switched.
fn switch_back_to_mac(shared: &Arc<Shared>, mi: usize, gen: u32, name: &str) -> bool {
    let done = || PARKED.lock().unwrap().retain(|n| n != name);
    let still_wanted = |sh: &Arc<Shared>| {
        // The person moved monitors meanwhile, or the Mac left / went dark.
        SWITCH_GEN.load(Ordering::Relaxed) == gen && sh.connected() && !MAC_DARK.load(Ordering::Relaxed)
    };
    // Give monitors waking from DPMS standby and Windows' HDMI handshake time
    // to finish before sending DDC commands.
    let min_wait = Duration::from_millis(2500);
    if let Some(rem) = min_wait.checked_sub(wake_elapsed()) {
        std::thread::sleep(rem);
    }
    let need_bounce = uses_standard_ddc(shared, mi, Computer::Mac) && uses_standard_ddc(shared, mi, Computer::Win);
    let t = Instant::now();
    let mut took = false;
    for attempt in 0..10 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(1200));
        }
        if !still_wanted(shared) {
            return false;
        }
        note_own_switch();
        if need_bounce {
            match switch_one_native(shared, mi, Computer::Win) {
                Ok(_) => {
                    std::thread::sleep(Duration::from_millis(600));
                    if !still_wanted(shared) {
                        return false;
                    }
                    note_own_switch();
                    match switch_one_native(shared, mi, Computer::Mac) {
                        Ok(m) => {
                            info!(
                                "monitor {mi} -> Mac via {m} (wake bounce, attempt {}, {} ms)",
                                attempt + 1,
                                t.elapsed().as_millis()
                            );
                            took = true;
                            break;
                        }
                        Err(e) => warn!("monitor {mi} -> Mac (after bounce) attempt {} failed: {e}", attempt + 1),
                    }
                }
                Err(e) => warn!("monitor {mi} wake bounce (Win) attempt {} failed: {e}", attempt + 1),
            }
        } else {
            match switch_one_native(shared, mi, Computer::Mac) {
                Ok(m) => {
                    info!("monitor {mi} -> Mac via {m} (attempt {}, {} ms)", attempt + 1, t.elapsed().as_millis());
                    took = true;
                    break;
                }
                Err(e) => warn!("monitor {mi} -> Mac attempt {} failed: {e}", attempt + 1),
            }
        }
    }
    if !took {
        if !still_wanted(shared) {
            return false;
        }
        done();
        error!("monitor {mi}: could not switch back to the Mac; it stays on Windows");
        shared.set_error(Some("Monitör Mac'e geri alınamadı".into()));
        return true;
    }
    if !still_wanted(shared) {
        return false;
    }
    done();
    {
        let mut w = shared.world.lock().unwrap();
        if let Some(s) = w.sources.get_mut(mi) {
            *s = Some(Computer::Mac);
        }
    }
    crate::save_state(shared);
    send_visible(shared);
    shared.input(InputCmd::Refresh);
    shared.tray_refresh();
    // Settled: verify with standard read-only DDC VCP 0x60 if supported.
    std::thread::sleep(Duration::from_millis(2500));
    if !still_wanted(shared) {
        return true;
    }
    match read_actual_source(shared, mi) {
        Some(Computer::Mac) => {
            info!("monitor {mi} -> Mac verified via DDC");
        }
        Some(Computer::Win) => {
            warn!("monitor {mi} still reports Windows after wake switch; retrying -> Mac");
            let mut confirmed = false;
            for retry in 1..=2 {
                if !still_wanted(shared) {
                    return true;
                }
                note_own_switch();
                if need_bounce {
                    let _ = switch_one_native(shared, mi, Computer::Win);
                    std::thread::sleep(Duration::from_millis(600));
                }
                let _ = switch_one_native(shared, mi, Computer::Mac);
                std::thread::sleep(Duration::from_millis(2000));
                if read_actual_source(shared, mi) == Some(Computer::Mac) {
                    info!("monitor {mi} -> Mac verified on retry {retry}");
                    confirmed = true;
                    break;
                }
            }
            if !confirmed && still_wanted(shared) {
                warn!("monitor {mi} stayed on Windows after retries; syncing model to Windows");
                {
                    let mut w = shared.world.lock().unwrap();
                    if let Some(s) = w.sources.get_mut(mi) {
                        *s = Some(Computer::Win);
                    }
                }
                apply_external_source_changes(shared);
            }
        }
        None => {
            if !need_bounce {
                note_own_switch();
                match switch_one_native(shared, mi, Computer::Mac) {
                    Ok(_) => info!("monitor {mi} -> Mac confirmed"),
                    Err(e) => warn!("monitor {mi} -> Mac confirm failed: {e}"),
                }
            }
        }
    }
    true
}

/// True if this monitor's switch to `to` uses standard DDC/CI (`VCP 0x60`).
fn uses_standard_ddc(shared: &Arc<Shared>, mi: usize, to: Computer) -> bool {
    let Some(mon) = shared.world.lock().unwrap().monitors.get(mi).cloned() else { return false };
    let cfg = shared.cfg.read().unwrap();
    let Some(mc) = cfg.monitors.iter().find(|m| m.name == mon.name) else { return false };
    first_is_ddc(mc, to)
}

/// Is standard DDC the way this monitor is switched (and not a fallback)?
/// One that needs the maker's own command (LG) does not tell its input: read
/// over standard DDC it says "Windows" whatever it shows, and believing that
/// put the wrong computer in the panel.
fn first_is_ddc(mc: &glide_core::config::MonitorCfg, to: Computer) -> bool {
    mc.switches
        .iter()
        .find(|s| Computer::parse(&s.to) == Some(to) && s.method != "command")
        .is_some_and(|s| s.method == "ddc")
}

fn tells_its_input(mc: &glide_core::config::MonitorCfg) -> bool {
    first_is_ddc(mc, Computer::Win) && first_is_ddc(mc, Computer::Mac)
}

/// Switch one monitor using only native DDC/NVAPI methods when configured
/// (avoiding external `command` fallbacks like `winddc.exe` that exit 0 even
/// when a waking monitor ignored the DDC write).
fn switch_one_native(shared: &Arc<Shared>, mi: usize, to: Computer) -> Result<String, String> {
    let mon = shared.world.lock().unwrap().monitors.get(mi).cloned().ok_or("no such monitor")?;
    let mc = shared.cfg.read().unwrap().monitors.iter().find(|m| m.name == mon.name).cloned().ok_or("not configured")?;
    let d = shared
        .win_displays
        .lock()
        .unwrap()
        .iter()
        .find(|d| glide_core::edid::key_matches(&mon.id, &d.os.key))
        .cloned()
        .ok_or_else(|| format!("{} not found on Windows", mon.name))?;
    let native: Vec<_> = mc
        .switches
        .iter()
        .filter(|s| Computer::parse(&s.to) == Some(to) && s.method != "command")
        .collect();
    if !native.is_empty() {
        ddc::switch(&d, &native)
    } else {
        let methods: Vec<_> = mc.switches.iter().filter(|s| Computer::parse(&s.to) == Some(to)).collect();
        ddc::switch(&d, &methods)
    }
}

/// Switch one monitor now, on this thread (DDC first, then the fallbacks).
fn switch_one(shared: &Arc<Shared>, mi: usize, to: Computer) -> Result<String, String> {
    let mon = shared.world.lock().unwrap().monitors.get(mi).cloned().ok_or("no such monitor")?;
    let mc = shared.cfg.read().unwrap().monitors.iter().find(|m| m.name == mon.name).cloned().ok_or("not configured")?;
    let d = shared
        .win_displays
        .lock()
        .unwrap()
        .iter()
        .find(|d| glide_core::edid::key_matches(&mon.id, &d.os.key))
        .cloned()
        .ok_or_else(|| format!("{} not found on Windows", mon.name))?;
    let methods: Vec<_> = mc.switches.iter().filter(|s| Computer::parse(&s.to) == Some(to)).collect();
    ddc::switch(&d, &methods)
}

/// Called by `execute` for monitors the person sends to the Mac: if the
/// Mac's displays are dark, wake them first and switch once they are lit
/// (a monitor switched to a dark input jumps straight back).  Returns the
/// monitors to switch now.
fn defer_mac_switches(shared: &Arc<Shared>, changed: Vec<(usize, Computer)>) -> Vec<(usize, Computer)> {
    let names: Vec<String> = {
        let w = shared.world.lock().unwrap();
        changed.iter().map(|(i, _)| w.monitors[*i].name.clone()).collect()
    };
    SWITCH_GEN.fetch_add(1, Ordering::Relaxed);
    let mut p = PARKED.lock().unwrap();
    // A monitor the person moved is no longer waiting for anything...
    p.retain(|n| !names.contains(n));
    if !MAC_DARK.load(Ordering::Relaxed) || !shared.connected() {
        return changed;
    }
    // ...unless it goes to the dark Mac: wait for the Mac to light up.
    let mut now = Vec::new();
    let mut waiting = false;
    for (k, (i, to)) in changed.into_iter().enumerate() {
        if to == Computer::Mac {
            p.push(names[k].clone());
            waiting = true;
        } else {
            now.push((i, to));
        }
    }
    if waiting {
        info!("Mac displays dark: waking them, switching {:?} when lit", p);
        shared.send(HostMsg::Power { on: true, idle_secs: 0 });
        *PENDING_SINCE.lock().unwrap() = Some(Instant::now());
    }
    now
}

fn power_selftest(shared: &Arc<Shared>) {
    use std::fmt::Write as _;
    let mut out = String::new();
    let snap = |sh: &Arc<Shared>| {
        let w = sh.world.lock().unwrap();
        format!(
            "sources {:?} dark {} parked {:?} pending {} connected {}",
            w.monitors.iter().map(|m| m.name.clone()).zip(w.sources.iter().map(|s| s.map(|c| c.name()))).collect::<Vec<_>>(),
            MAC_DARK.load(Ordering::Relaxed),
            PARKED.lock().unwrap().clone(),
            PENDING_SINCE.lock().unwrap().is_some(),
            sh.connected()
        )
    };
    let wait = |what: &str, secs: u64, f: &dyn Fn() -> bool| -> String {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(secs) {
            if f() {
                return format!("{what}: yes after {} ms", t.elapsed().as_millis());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        format!("{what}: NO within {secs} s")
    };
    let _ = writeln!(out, "start: {}", snap(shared));
    let target = {
        let w = shared.world.lock().unwrap();
        (0..w.monitors.len()).find(|&i| w.monitors[i].fixed.is_none() && w.sources[i] == Some(Computer::Mac)).or((0..w.monitors.len()).find(|&i| w.monitors[i].fixed.is_none()))
    };
    let Some(mi) = target else {
        let _ = std::fs::write(shared.dir.join("powertest.txt"), "no switchable monitor\n");
        return;
    };
    ui_command(shared, &serde_json::json!({"cmd": "mac_sleep"}), false);
    let _ = writeln!(out, "sleep sent: {}", snap(shared));
    let _ = writeln!(out, "{}", wait("Mac reported dark", 15, &|| MAC_DARK.load(Ordering::Relaxed)));
    let _ = writeln!(out, "after dark: {}", snap(shared));
    std::thread::sleep(Duration::from_secs(3));
    ui_command(shared, &serde_json::json!({"cmd": "source", "mon": mi, "to": "mac"}), false);
    std::thread::sleep(Duration::from_millis(300));
    let _ = writeln!(out, "switch monitor {mi} to Mac asked: {}", snap(shared));
    let _ = writeln!(out, "{}", wait("Mac reported awake", 15, &|| !MAC_DARK.load(Ordering::Relaxed)));
    std::thread::sleep(Duration::from_millis(1500));
    let _ = writeln!(out, "end: {}", snap(shared));
    info!("power self-test done");
    let _ = std::fs::write(shared.dir.join("powertest.txt"), out);
}

/// Hub tick: a wake that never got reported (older Mac build): switch anyway.
fn pending_timeout(shared: &Arc<Shared>) {
    let late = PENDING_SINCE.lock().unwrap().map_or(false, |t| t.elapsed() > Duration::from_secs(6));
    if late {
        info!("Mac displays did not report waking: switching anyway");
        MAC_DARK.store(false, Ordering::Relaxed);
        unpark_mac_monitors(shared);
    }
}

/// After displays wake from standby, verify every monitor's actual hardware
/// input using safe standard DDC VCP 0x60: re-assert any monitor that jumped
/// to the wrong computer during wake, and if a monitor refuses to switch, sync
/// the model to hardware reality so Glide never desyncs or traps the cursor.
fn reconcile_after_wake(shared: &Arc<Shared>, woke_by: Computer, gen: u32) {
    let still_ok = |_sh: &Arc<Shared>| {
        SWITCH_GEN.load(Ordering::Relaxed) == gen && !MAC_DARK.load(Ordering::Relaxed)
    };
    if !still_ok(shared) {
        return;
    }
    let connected = shared.connected();
    let mut disconnected_changed = false;
    let targets: Vec<(usize, String, Computer)> = {
        let mut w = shared.world.lock().unwrap();
        let mut v = Vec::new();
        for i in 0..w.monitors.len() {
            if w.monitors[i].fixed.is_some() {
                continue;
            }
            match w.sources[i] {
                Some(Computer::Mac) if !connected => {
                    w.sources[i] = Some(Computer::Win);
                    disconnected_changed = true;
                    v.push((i, w.monitors[i].name.clone(), Computer::Win));
                }
                Some(want) => v.push((i, w.monitors[i].name.clone(), want)),
                None => {}
            }
        }
        v
    };
    if disconnected_changed {
        crate::save_state(shared);
        crate::arrange::after_switch(shared);
    }
    let mut switched: Vec<(usize, String, Computer)> = Vec::new();
    for (mi, name, want) in targets {
        if !still_ok(shared) {
            return;
        }
        if SWITCHING_BACK.lock().unwrap().contains(&mi) {
            continue;
        }
        match read_actual_source(shared, mi) {
            Some(actual) if actual == want => {
                // Already physically on the expected input: avoid unnecessary flicker.
            }
            Some(actual) => {
                info!("wake reconcile: {name} is on {} (expected {}) -> re-asserting", actual.name(), want.name());
                note_own_switch();
                match switch_one(shared, mi, want) {
                    Ok(m) => {
                        info!("wake reconcile: {name} -> {} via {m}", want.name());
                        switched.push((mi, name, want));
                    }
                    Err(e) => {
                        warn!("wake reconcile: {name} -> {} failed ({e}); syncing model to {}", want.name(), actual.name());
                        let mut w = shared.world.lock().unwrap();
                        if let Some(s) = w.sources.get_mut(mi) {
                            *s = Some(actual);
                        }
                        drop(w);
                        apply_external_source_changes(shared);
                    }
                }
            }
            None => {
                // Monitor does not answer standard VCP 0x60 read-back: preserve
                // legacy wake re-assertion when the opposite computer woke first.
                if want != woke_by {
                    note_own_switch();
                    let _ = switch_one(shared, mi, want);
                }
            }
        }
    }
    if switched.is_empty() {
        return;
    }
    std::thread::sleep(Duration::from_millis(2500));
    if !still_ok(shared) {
        return;
    }
    let mut model_changed = false;
    for (mi, name, want) in switched {
        if let Some(actual) = read_actual_source(shared, mi) {
            if actual != want {
                warn!("wake reconcile: {name} still on {} after re-assert; syncing model", actual.name());
                let mut w = shared.world.lock().unwrap();
                if let Some(s) = w.sources.get_mut(mi) {
                    *s = Some(actual);
                    model_changed = true;
                }
            }
        }
    }
    if model_changed {
        apply_external_source_changes(shared);
    } else {
        send_visible(shared);
        shared.input(InputCmd::Refresh);
        shared.tray_refresh();
    }
}

/// Read a monitor's actual physical input via safe, read-only standard DDC/CI
/// VCP 0x60 (dxva2).  Never touches raw NVAPI I2C on 0x50/0xF4.
fn read_actual_source(shared: &Arc<Shared>, mi: usize) -> Option<Computer> {
    let cfg = shared.cfg.read().unwrap().clone();
    let mc = cfg.monitors.get(mi)?;
    if mc.fixed.is_some() || !tells_its_input(mc) {
        return None;
    }
    let active_on_win = shared
        .world
        .lock()
        .unwrap()
        .displays[Computer::Win.idx()]
        .iter()
        .any(|d| glide_core::edid::key_matches(&mc.id, &d.key));
    if !active_on_win {
        return None;
    }
    let d = shared
        .win_displays
        .lock()
        .unwrap()
        .iter()
        .find(|d| glide_core::edid::key_matches(&mc.id, &d.os.key))
        .cloned()?;
    let explicit_read = mc.read.as_ref().filter(|r| r.method == "ddc");
    let derived = explicit_read.is_none().then(|| read_from_switches(mc)).flatten();
    let std_fb = standard_read_from_cfg(&cfg, mi);
    explicit_read
        .or(derived.as_ref())
        .or(std_fb.as_ref())
        .and_then(|r| ddc::read_source(&d, r))
}

/// Standard DDC/CI read path from the switch codes when none is configured.
/// Never derives `nvapi` reads: writing raw I2C to LG's proprietary 0x50/0xF4
/// command address blanks/glitches LG OLED panels.
fn read_from_switches(mc: &glide_core::config::MonitorCfg) -> Option<glide_core::config::ReadCfg> {
    let pick = |to: &str| mc.switches.iter().find(|s| s.to == to && s.method == "ddc" && s.vcp == 0x60);
    let (w, m) = (pick("win")?, pick("mac")?);
    if w.value == m.value {
        return None;
    }
    Some(glide_core::config::ReadCfg { method: "ddc".into(), vcp: 0x60, source_addr: 0x51, win: vec![w.value], mac: vec![m.value] })
}

/// Standard MCCS VCP 0x60 read-back derived from configured inputs (including
/// LG alternate codes mapped back via `lg_std_from_alt`).  Uses read-only
/// standard dxva2 VCP 0x60, never raw NVAPI I2C on 0x50/0xF4.
fn standard_read_from_cfg(cfg: &glide_core::config::Config, mi: usize) -> Option<glide_core::config::ReadCfg> {
    let w = cfg.monitor_input(mi, "win")?;
    let m = cfg.monitor_input(mi, "mac")?;
    if (w & 0xFF) == (m & 0xFF) {
        return None;
    }
    Some(glide_core::config::ReadCfg { method: "ddc".into(), vcp: 0x60, source_addr: 0x51, win: vec![w], mac: vec![m] })
}

/// Non-blocking event-driven DDC/CI input check (spawned off the hub thread).
pub fn detect_sources_async(shared: &Arc<Shared>) {
    if DETECTING.swap(true, Ordering::AcqRel) {
        return;
    }
    let sh = shared.clone();
    std::thread::spawn(move || {
        detect_sources_ext(&sh, false, false);
        DETECTING.store(false, Ordering::Release);
    });
}

/// Read monitor inputs over DDC (where configured) and update the model.
pub fn detect_sources(shared: &Arc<Shared>, verbose: bool) {
    detect_sources_ext(shared, verbose, false);
}

/// `mac_long_gone`: the Mac has been away for a while.  A monitor still
/// believed to show it is then taken to have switched to Windows by itself
/// (it has no Mac picture to show): otherwise the cursor could never enter it.
pub fn detect_sources_ext(shared: &Arc<Shared>, verbose: bool, mac_long_gone: bool) {
    let cfg = shared.cfg.read().unwrap().clone();
    let active_win_keys: Vec<String> = {
        let w = shared.world.lock().unwrap();
        w.displays[Computer::Win.idx()].iter().map(|d| d.key.clone()).collect()
    };
    let mut updates: Vec<(String, Computer)> = Vec::new();
    for (mi, mc) in cfg.monitors.iter().enumerate() {
        if mc.fixed.is_some() || (!tells_its_input(mc) && !mac_long_gone) {
            continue;
        }
        // Only query monitors that are currently active on Windows (not cached
        // disconnected handles).
        if !active_win_keys.iter().any(|k| glide_core::edid::key_matches(&mc.id, k)) {
            continue;
        }
        let disp = shared.win_displays.lock().unwrap().iter().find(|d| glide_core::edid::key_matches(&mc.id, &d.os.key)).cloned();
        let Some(d) = disp else { continue };
        // Never use raw NVAPI I2C reads automatically (can blank LG OLED panels).
        let explicit_read = mc.read.as_ref().filter(|r| verbose || r.method == "ddc");
        let derived = explicit_read.is_none().then(|| read_from_switches(mc)).flatten();
        let std_fb = standard_read_from_cfg(&cfg, mi);
        let mut got = explicit_read
            .or(derived.as_ref())
            .or(std_fb.as_ref())
            .and_then(|r| ddc::read_source(&d, r));
        if verbose {
            info!("detect {}: {:?}", mc.name, got);
        }
        if got != Some(Computer::Win) && mac_long_gone {
            let w = shared.world.lock().unwrap();
            if w.monitor_index(&mc.name).map_or(false, |i| w.sources[i] == Some(Computer::Mac)) {
                info!("{}: the Mac is gone (input read {:?}) -> Windows", mc.name, got);
                got = Some(Computer::Win);
                let mut p = PARKED.lock().unwrap();
                if !p.contains(&mc.name) {
                    p.push(mc.name.clone());
                }
            }
        }
        if let Some(c) = got {
            updates.push((mc.name.clone(), c));
        }
    }
    // Never overwrite a switch Glide itself just performed (or wake settle) while DDC was in flight.
    if !verbose
        && !mac_long_gone
        && (own_switch_elapsed() <= Duration::from_secs(4) || wake_elapsed() <= Duration::from_secs(12))
    {
        return;
    }
    let mut changed = false;
    {
        let mut w = shared.world.lock().unwrap();
        for (name, c) in updates {
            if let Some(i) = w.monitor_index(&name) {
                if w.sources[i] != Some(c) {
                    info!("{name} input changed externally -> {}", c.name());
                    w.sources[i] = Some(c);
                    changed = true;
                }
            }
        }
    }
    if changed {
        apply_external_source_changes(shared);
    }
}

fn apply_external_source_changes(shared: &Arc<Shared>) {
    // Mark as our own switch window before calling arrange/send_visible so
    // any display reconfiguration events we trigger never loop back.
    note_own_switch();
    crate::save_state(shared);
    crate::arrange::after_switch(shared);
    send_visible(shared);
    // If the computer in control lost every visible monitor (or its cursor
    // monitor switched away), update control / cursor cleanly.
    let p = {
        let w = shared.world.lock().unwrap();
        let cur = cursor_monitor(shared, &w);
        w.place(shared.control(), cur, glide_core::layout::ControlSpec::Keep)
    };
    let still = {
        let w = shared.world.lock().unwrap();
        (0..w.monitors.len()).any(|i| w.mon_visible_on(shared.control(), i))
    };
    if !still {
        execute(shared, &Action { label: "auto".into(), sources: vec![], control: glide_core::layout::ControlSpec::Dynamic, audio_output: glide_core::layout::SourceOp::Keep, audio_mic: glide_core::layout::SourceOp::Keep });
    } else if p.point.is_some() && shared.control() == Computer::Win {
        shared.input(InputCmd::GoLocal { point: p.point.map(|p| (p.1 as i32, p.2 as i32)) });
    }
    shared.input(InputCmd::Refresh);
    shared.tray_refresh();
}

// ------------------------------------------------------------- panel UI --

fn cname(c: Computer) -> &'static str {
    if c == Computer::Mac {
        "mac"
    } else {
        "win"
    }
}

/// Everything the panel shows (Windows tray panel and, relayed, the Mac
/// menu-bar panel).  Built on demand only while a panel is open.
pub fn ui_state(shared: &Arc<Shared>) -> serde_json::Value {
    use serde_json::json;
    let cfg = shared.cfg.read().unwrap().clone();
    let primary_id = cfg.primary_id();
    let w = shared.world.lock().unwrap();
    let cur = cursor_monitor(shared, &w).map(|c| c.0);
    let mons: Vec<_> = w
        .monitors
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let ids: Vec<&str> = m.id.split('|').collect();
            let win = w.display_of(Computer::Win, i).map(|d| d.key.clone());
            let mac = w.display_of(Computer::Mac, i).map(|d| d.key.clone());
            let is_main = !primary_id.is_empty()
                && m.id
                    .split('|')
                    .any(|p| !p.trim().is_empty() && glide_core::edid::key_matches(&primary_id, p.trim()));
            json!({
                "index": i, "name": m.name, "source": w.sources[i].map(cname),
                "x": m.phys.x, "y": m.phys.y, "w": m.phys.w, "h": m.phys.h,
                "cursor": cur == Some(i),
                "primary": is_main && w.sources[i] == Some(Computer::Mac),
                "is_main": is_main,
                "win_id": win.clone().unwrap_or_else(|| ids.first().unwrap_or(&"").to_string()),
                "mac_id": mac.clone().unwrap_or_else(|| ids.get(1).unwrap_or(&"").to_string()),
                "win_seen": win.is_some(), "mac_seen": mac.is_some(),
                "fixed": cfg.monitors.get(i).and_then(|c| c.fixed.clone()),
                "win_input": cfg.monitor_input(i, "win"),
                "mac_input": cfg.monitor_input(i, "mac"),
                "special": cfg.monitors.get(i).map(|c| c.switches.iter().any(|s| s.method != "ddc" || s.vcp != 0x60)).unwrap_or(false),
                "inputs": win.as_deref().and_then(crate::ddc::probed).map(|p| {
                    let mut v = p.inputs.clone();
                    if let Some(c) = p.current { if !v.iter().any(|&x| x & 0xFF == c & 0xFF) { v.push(c); } }
                    v
                }).unwrap_or_default(),
                "probing": PROBING.load(Ordering::Relaxed),
            })
        })
        .collect();
    drop(w);
    let binds = shared.bindings.read().unwrap();
    let hotkeys: Vec<_> = cfg
        .hotkeys
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let b = binds.iter().position(|b| b.action.label == h.keys);
            // Canonicalize source keys to each monitor's current configured name
            // so the Hotkeys tab always displays the user's own monitor names.
            let mut sources = std::collections::BTreeMap::new();
            for (k, v) in &h.sources {
                let canon = cfg
                    .monitors
                    .iter()
                    .find(|m| m.name.eq_ignore_ascii_case(k))
                    .map(|m| m.name.clone())
                    .unwrap_or_else(|| k.clone());
                sources.insert(canon, v.clone());
            }
            json!({
                "index": i, "keys": h.keys, "sources": sources, "control": h.control,
                "audio_output": h.audio_output, "audio_mic": h.audio_mic,
                "bind": b, "local": false,
                "desc": b.map(|b| crate::tray::describe(shared, &binds[b].action)).unwrap_or_default(),
            })
        })
        .collect();
    drop(binds);
    let peer = shared.peer.lock().unwrap().clone();
    let rtt = shared.stats.last_rtt_us.load(Ordering::Relaxed) as f64 / 1000.0;
    let pairing = crate::net_host::pairing_state();
    json!({
        "connected": shared.connected(),
        "peer": peer.map(|p| p.split(" (").next().unwrap_or("").to_string()),
        "rtt_ms": if rtt > 0.0 { Some(rtt) } else { None },
        "here": "win",
        "control": cname(shared.control()),
        "monitors": mons,
        "audio": {
            "output": cfg.audio.output, "mic": cfg.audio.mic, "note": shared.audio_note.lock().unwrap().clone(),
            "win_input": cfg.audio.win_input_device, "win_inputs": crate::audio::inputs_json(),
            "win_output": cfg.audio.win_output_device, "win_outputs": crate::audio::outputs_json(),
            "mic_blocked": crate::autostart::mic_blocked(),
            "headset": if cfg.audio.headset.is_empty() { "auto".to_string() } else { cfg.audio.headset.clone() },
            "win_to_mac": crate::audio::WIN_OUT_RUNNING.load(Ordering::Relaxed),
            "headset_on_mac": crate::audio::WIN_OUT_WANTED.load(Ordering::Relaxed),
            "vcable": crate::audio::VCABLE_PRESENT.load(Ordering::Relaxed),
            "mac_output": crate::audio::MAC_OUTPUT.lock().unwrap().clone(),
            "mac_mic_live": crate::audio::MAC_MIC_LIVE.load(Ordering::Relaxed),
        },
        "hotkeys": hotkeys,
        "autostart": crate::autostart::enabled(),
        "version": glide_core::VERSION,
        "update": crate::update::state_json(shared),
        "win_name": std::env::var("COMPUTERNAME").unwrap_or_default(),
        "pairing": pairing,
        "error": shared.last_error.lock().unwrap().clone(),
        "prefs": glide_core::prefs::load(&shared.dir),
        "power": { "mode": cfg.power.mode, "minutes": cfg.power.minutes },
        "mac_input": cfg.input.mac_input_to_windows,
        "tray_pinned": crate::autostart::tray_pinned(),
        "mac_gone": crate::reach::why(),
        "lockscreen": crate::lockscreen::state(),
    })
}

/// A DDC probe from the panel is running.
static PROBING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Change config.toml from the panel and apply it.
fn edit_cfg(shared: &Arc<Shared>, f: impl FnOnce(&mut glide_core::config::Config) -> Result<(), String>) {
    {
        let mut cfg = shared.cfg.write().unwrap();
        let mut c = cfg.clone();
        if let Err(e) = f(&mut c) {
            shared.set_error(Some(e));
            return;
        }
        if let Err(e) = c.save(&shared.cfg_path) {
            warn!("save: {e}");
            shared.set_error(Some(e));
            return;
        }
        *cfg = c;
    }
    crate::reload_config(shared);
}

static MAC_PANEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Send the panel state to the Mac while its panel is open.
pub fn push_mac_state(shared: &Arc<Shared>) {
    if MAC_PANEL.load(Ordering::Relaxed) && shared.connected() {
        let mut v = ui_state(shared);
        v["pairing"] = serde_json::Value::Null;
        shared.send(HostMsg::UiState { json: v.to_string() });
    }
}

/// A command from a panel.  `from_mac` = the Mac's panel (local actions such
/// as quit/open files are handled on the Mac itself).
pub fn ui_command(shared: &Arc<Shared>, v: &serde_json::Value, from_mac: bool) {
    use glide_core::layout::{ControlSpec, SourceOp};
    let cmd = v["cmd"].as_str().unwrap_or("");
    if crate::lockscreen::is_helper() && !matches!(cmd, "source" | "control" | "run" | "mac_active" | "mac_busy" | "mac_displays" | "mac_locked" | "mac_bye") {
        return; // settings are changed only in the signed-in session
    }
    let to_op = |s: &str| match s {
        "toggle" => SourceOp::Toggle,
        "mac" => SourceOp::Set(Computer::Mac),
        "win" => SourceOp::Set(Computer::Win),
        _ => SourceOp::Keep,
    };
    let action = |sources, control| Action {
        label: "panel".into(),
        sources,
        control,
        audio_output: SourceOp::Keep,
        audio_mic: SourceOp::Keep,
    };
    match cmd {
        "source" => {
            let Some(i) = v["mon"].as_u64() else { return };
            // Dynamic control: when the monitor under the cursor or the last
            // remaining monitor of the active OS switches, control follows it
            // automatically so the cursor never disappears onto a hidden screen.
            let a = action(vec![(i as usize, to_op(v["to"].as_str().unwrap_or("toggle")))], ControlSpec::Dynamic);
            shared.event(Event::Action(a));
        }
        "control" => {
            let c = if v["to"] == "mac" { ControlSpec::Mac } else { ControlSpec::Win };
            shared.event(Event::Action(action(vec![], c)));
        }
        "install_vbcable" => {
            *shared.audio_note.lock().unwrap() = Some("Sanal kablo (VB-CABLE) indiriliyor…".into());
            let sh = shared.clone();
            crate::vcable::install(move |err| {
                *sh.audio_note.lock().unwrap() = Some(match err {
                    None => "VB-CABLE kurulumu açıldı: \"Install Driver\"a bas, bitince Glide'ı yeniden başlat".into(),
                    Some(e) => format!("VB-CABLE: {e}"),
                });
                sh.tray_refresh();
            });
        }
        "headset" => {
            let Some(m @ ("auto" | "win" | "mac")) = v["mode"].as_str() else { return };
            {
                let mut cfg = shared.cfg.write().unwrap();
                cfg.audio.headset = m.to_string();
                if let Err(e) = cfg.save(&shared.cfg_path) {
                    warn!("saving headset: {e}");
                }
            }
            crate::audio::apply(shared);
        }
        "audio" => {
            let o = v["output"].as_str().map(to_op).unwrap_or(SourceOp::Keep);
            let m = v["mic"].as_str().map(to_op).unwrap_or(SourceOp::Keep);
            crate::audio::set_route_mode(shared, o, m, v["output"].as_str());
        }
        "run" => {
            let Some(i) = v["index"].as_u64() else { return };
            let keys = shared.cfg.read().unwrap().hotkeys.get(i as usize).map(|h| h.keys.clone());
            let b = keys.and_then(|k| shared.bindings.read().unwrap().iter().position(|b| b.action.label == k));
            if let Some(b) = b {
                shared.event(Event::Hotkey(b));
            }
        }
        "hotkey_set" => {
            let (Some(i), Some(keys)) = (v["index"].as_u64(), v["keys"].as_str()) else { return };
            if let Err(e) = glide_core::hotkey::Hotkey::parse(keys) {
                shared.set_error(Some(format!("Hotkey: {e}")));
                return;
            }
            edit_cfg(shared, |c| {
                let h = c.hotkeys.get_mut(i as usize).ok_or("no such hotkey")?;
                info!("hotkey {} -> {keys}", h.keys);
                h.keys = keys.to_string();
                Ok(())
            });
        }
        "hotkey_edit" => {
            let Some(i) = v["index"].as_u64() else { return };
            edit_cfg(shared, |c| {
                let names: Vec<String> = c.monitors.iter().map(|m| m.name.clone()).collect();
                let h = c.hotkeys.get_mut(i as usize).ok_or("no such hotkey")?;
                if let Some(src) = v["sources"].as_object() {
                    h.sources.clear();
                    for (k, op) in src {
                        let op = op.as_str().unwrap_or("keep");
                        if op != "keep" && names.iter().any(|n| n == k) {
                            h.sources.insert(k.clone(), op.to_string());
                        }
                    }
                }
                if let Some(ctl) = v["control"].as_str() {
                    h.control = ctl.to_string();
                }
                if let Some(a) = v["audio_output"].as_str() {
                    h.audio_output = if a == "keep" { String::new() } else { a.to_string() };
                }
                if let Some(a) = v["audio_mic"].as_str() {
                    h.audio_mic = if a == "keep" { String::new() } else { a.to_string() };
                }
                Ok(())
            });
        }
        "hotkey_add" => edit_cfg(shared, |c| {
            let used: Vec<String> = c.hotkeys.iter().map(|h| h.keys.to_ascii_lowercase()).collect();
            let keys = (1..=24)
                .map(|n| format!("Ctrl+Alt+F{n}"))
                .chain((1..=9).map(|n| format!("Ctrl+Alt+{n}")))
                .find(|k| !used.contains(&k.to_ascii_lowercase()))
                .ok_or("no free hotkey")?;
            c.hotkeys.push(glide_core::config::HotkeyCfg {
                keys,
                sources: Default::default(),
                control: "dynamic".into(),
                audio_output: String::new(),
                audio_mic: String::new(),
            });
            Ok(())
        }),
        "hotkey_del" => {
            let Some(i) = v["index"].as_u64() else { return };
            edit_cfg(shared, |c| {
                if (i as usize) < c.hotkeys.len() {
                    c.hotkeys.remove(i as usize);
                }
                Ok(())
            });
        }
        "mon_move" => {
            let (Some(i), Some(x), Some(y)) = (v["mon"].as_u64(), v["x"].as_f64(), v["y"].as_f64()) else { return };
            edit_cfg(shared, |c| {
                let m = c.monitors.get_mut(i as usize).ok_or("no such monitor")?;
                m.x = x.round();
                m.y = y.round();
                // keep the layout anchored at 0,0
                let minx = c.monitors.iter().map(|m| m.x).fold(f64::INFINITY, f64::min);
                let miny = c.monitors.iter().map(|m| m.y).fold(f64::INFINITY, f64::min);
                for m in &mut c.monitors {
                    m.x -= minx;
                    m.y -= miny;
                }
                Ok(())
            });
        }
        "mon_input" => {
            let (Some(i), Some(to), Some(val)) = (v["mon"].as_u64(), v["to"].as_str(), v["value"].as_u64()) else { return };
            if to != "win" && to != "mac" {
                return;
            }
            edit_cfg(shared, |c| {
                c.set_monitor_input(i as usize, to, val as u16);
                Ok(())
            });
        }
        "mon_rename" => {
            let (Some(i), Some(name)) = (v["mon"].as_u64(), v["name"].as_str()) else { return };
            edit_cfg(shared, |c| c.rename_monitor(i as usize, name));
            crate::save_state(shared);
        }
        "mon_primary" => {
            let Some(i) = v["mon"].as_u64() else { return };
            edit_cfg(shared, |c| {
                let id = c.monitors.get(i as usize).ok_or("no such monitor")?.id.clone();
                c.mac.primary = id;
                Ok(())
            });
            crate::arrange::after_switch(shared);
        }
        "probe_inputs" => {
            if PROBING.swap(true, Ordering::Relaxed) {
                return;
            }
            let sh = shared.clone();
            std::thread::spawn(move || {
                let ds = crate::displays::enumerate();
                for d in ds.iter().filter(|d| !d.os.builtin && !d.os.key.starts_with("GDI:")) {
                    crate::ddc::probe(d);
                }
                PROBING.store(false, Ordering::Relaxed);
                sh.tray_refresh();
            });
        }
        "mac_active" => crate::power::mac_active(shared),
        "audio_input" => {
            let name = v["name"].as_str().unwrap_or("").to_string();
            // Chosen in Glide = chosen for all of Windows (apps, calls,
            // dictation), as on the Mac: before, apps kept another device.
            if !name.is_empty() {
                let n = name.clone();
                std::thread::spawn(move || match crate::vcable::set_default_device(&n, true) {
                    Ok(()) => info!("audio: Windows default input -> {n}"),
                    Err(e) => warn!("audio: Windows default input -> {n} failed: {e}"),
                });
            }
            edit_cfg(shared, |c| {
                c.audio.win_input_device = name;
                Ok(())
            });
            crate::audio::apply(shared);
        }
        "mac_busy" => crate::power::mac_busy(),
        "audio_output" => {
            let name = v["name"].as_str().unwrap_or("").to_string();
            // Chosen in Glide = chosen for all of Windows (apps, calls,
            // dictation), as on the Mac: before, apps kept another device.
            if !name.is_empty() {
                let n = name.clone();
                std::thread::spawn(move || match crate::vcable::set_default_device(&n, false) {
                    Ok(()) => info!("audio: Windows default output -> {n}"),
                    Err(e) => warn!("audio: Windows default output -> {n} failed: {e}"),
                });
            }
            edit_cfg(shared, |c| {
                c.audio.win_output_device = name;
                Ok(())
            });
            crate::audio::apply(shared);
        }
        "mac_input" => {
            let on = v["on"].as_bool().unwrap_or(true);
            edit_cfg(shared, |c| {
                c.input.mac_input_to_windows = on;
                Ok(())
            });
        }
        "power" => {
            let mode = v["mode"].as_str().unwrap_or("off").to_string();
            let minutes = v["minutes"].as_u64().map(|m| m.clamp(1, 240) as u32);
            edit_cfg(shared, |c| {
                if matches!(mode.as_str(), "off" | "windows" | "custom") {
                    c.power.mode = mode;
                }
                if let Some(m) = minutes {
                    c.power.minutes = m;
                }
                Ok(())
            });
            crate::power::send_keep_awake(shared);
        }
        "mac_sleep" => {
            if shared.connected() {
                // Displays off, the Mac itself stays awake (connected), so a
                // hotkey/panel switch to the Mac can light it up again.  Its
                // monitors fall back to Windows; nothing waits for the Mac.
                info!("power: Mac displays off (panel)");
                park_mac_monitors(shared, false);
                shared.send(HostMsg::Power { on: false, idle_secs: 0 });
            }
        }
        "mac_displays" => {
            let asleep = v["asleep"].as_bool().unwrap_or(false);
            MAC_DARK.store(asleep, Ordering::Relaxed);
            info!("Mac displays {}", if asleep { "asleep" } else { "awake" });
            if asleep {
                park_mac_monitors(shared, true);
            } else {
                note_wake();
                // Monitors somebody just asked for go through that wish.
                let asked = crate::reach::lit(shared);
                PARKED.lock().unwrap().retain(|n| !asked.contains(n));
                unpark_mac_monitors(shared);
            }
        }
        "mac_locked" => {
            let on = v["on"].as_bool().unwrap_or(false);
            MAC_LOCKED.store(on, Ordering::Relaxed);
            info!("Mac screen {}", if on { "locked" } else { "unlocked" });
            // Locked by itself while Windows' mouse and keyboard were left
            // there: bring them home if a monitor shows Windows.  (Whoever
            // locked it from here just now is still using it.)
            let idle = crate::power::forwarded_idle_ms();
            let win_shown = {
                let w = shared.world.lock().unwrap();
                (0..w.monitors.len()).any(|i| w.mon_visible_on(Computer::Win, i))
            };
            if on && shared.control() == Computer::Mac && win_shown && idle > 10_000 {
                info!("Mac locked, unused for {} s: control -> Windows", idle / 1000);
                shared.input(InputCmd::GoLocal { point: None });
            }
        }
        "mac_bye" => crate::reach::bye(shared, v["why"].as_str().unwrap_or("")),
        "lockscreen" if !from_mac => crate::lockscreen::request(shared, v["on"].as_bool().unwrap_or(true)),
        "mac_wake" => {
            // Long enough to pair the Mac with this PC the first time.
            crate::blewake::ask(shared, 120);
            crate::power::wake_mac(shared);
        }
        "pair" => crate::net_host::pairing_answer(shared, v["accept"].as_bool().unwrap_or(false)),
        "detect" => shared.event(Event::DetectSources),
        _ if from_mac => {}
        "ui_pref" => {
            glide_core::prefs::update(&shared.dir, v["lang"].as_str(), v["theme"].as_str());
        }
        // Sound test: only from the Windows panel (local devices).
        "audio_test" => {
            if v["on"].as_bool().unwrap_or(true) && crate::panel::is_open() {
                crate::audiotest::renew(shared, v["monitor"].as_bool().unwrap_or(false));
            } else {
                crate::audiotest::stop();
            }
        }
        "audio_tone" => crate::audiotest::tone(shared),
        "tray_pin" => {
            if let Err(e) = crate::autostart::set_tray_pinned(v["on"].as_bool().unwrap_or(true)) {
                warn!("tray pin: {e}");
            }
            shared.tray_refresh();
        }
        "copy_key" => {
            let k = shared.cfg.read().unwrap().network.key.clone();
            crate::tray::set_clipboard(&k);
        }
        "redetect" => {
            let _ = std::fs::copy(&shared.cfg_path, shared.cfg_path.with_extension("toml.bak"));
            let old = shared.cfg.read().unwrap().clone();
            let sh = shared.clone();
            std::thread::spawn(move || {
                let c = crate::detected_config(Some(&old));
                info!("re-detected {} monitor(s); previous config saved as config.toml.bak", c.monitors.len());
                edit_cfg(&sh, |cfg| {
                    *cfg = c;
                    Ok(())
                });
                sh.tray_refresh();
            });
        }
        "autostart" => {
            let on = !crate::autostart::enabled();
            if let Err(e) = crate::autostart::set(on) {
                warn!("autostart: {e}");
            }
        }
        "open_config" => crate::tray::open_path(&shared.cfg_path.to_string_lossy()),
        "mic_privacy" => crate::tray::open_path("ms-settings:privacy-microphone"),
        "open_logs" => {
            if let Some(p) = glide_core::logger::path() {
                crate::tray::open_path(&p.to_string_lossy());
            }
        }
        "diag" => {
            shared.send(HostMsg::DiagRequest);
            let p = crate::diag::write_report(shared);
            crate::tray::open_path(&p.to_string_lossy());
        }
        "quit" => crate::quit(shared),
        "update" => crate::update::install(shared.clone(), v["version"].as_str().map(String::from)),
        "update_check" => {
            let sh = shared.clone();
            std::thread::spawn(move || crate::update::check(&sh));
        }
        "update_beta" => crate::update::set_beta(shared, v["beta"].as_bool().unwrap_or(false)),
        _ => {}
    }
    shared.tray_refresh();
}


/// Hardware self-test of the Mac half cursor (selftest.request in the config
/// folder): 10 real round trips Windows -> Mac -> Windows through the normal
/// code paths (Enter, forwarded moves, the Mac's own edge report, Leave), then
/// the Mac's cursor state after each.  Results in selftest.txt.
fn selftest_cursor(shared: &Arc<Shared>) {
    use std::fmt::Write;
    let mut out = String::new();
    let diag = shared.dir.join("diag-mac.txt");
    let mut ok = 0;
    for round in 1..=10 {
        if !shared.connected() {
            let _ = writeln!(out, "round {round}: Mac not connected");
            break;
        }
        if shared.control() != Computer::Win {
            shared.input(InputCmd::GoLocal { point: None });
            std::thread::sleep(Duration::from_millis(300));
        }
        // Into the Mac, at the middle of a display it can use.
        let entry = {
            let w = shared.world.lock().unwrap();
            w.visible_displays(Computer::Mac).first().map(|d| d.rect.center())
        };
        let Some((x, y)) = entry else {
            let _ = writeln!(out, "round {round}: no monitor shows the Mac");
            break;
        };
        shared.input(InputCmd::GoRemote { x, y: y - 100.0 + round as f64 * 20.0 });
        std::thread::sleep(Duration::from_millis(250));
        // Move right (round odd) or left until the Mac reports an edge that
        // leads back to Windows, like a real mouse would.
        let dx = if round % 2 == 1 { 45.0 } else { -45.0 };
        let t0 = Instant::now();
        let mut back = false;
        while t0.elapsed() < Duration::from_secs(3) {
            if shared.control() == Computer::Win {
                back = true;
                break;
            }
            shared.send(HostMsg::Move { dx, dy: 0.0 });
            std::thread::sleep(Duration::from_millis(1));
        }
        if !back {
            // That direction is a wall: try the other one.
            let t1 = Instant::now();
            while t1.elapsed() < Duration::from_secs(3) {
                if shared.control() == Computer::Win {
                    back = true;
                    break;
                }
                shared.send(HostMsg::Move { dx: -dx, dy: 0.0 });
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        std::thread::sleep(Duration::from_millis(1500));
        let before = std::fs::metadata(&diag).and_then(|m| m.modified()).ok();
        shared.send(HostMsg::DiagRequest);
        let t2 = Instant::now();
        while t2.elapsed() < Duration::from_secs(3) && std::fs::metadata(&diag).and_then(|m| m.modified()).ok() == before {
            std::thread::sleep(Duration::from_millis(50));
        }
        let text = std::fs::read_to_string(&diag).unwrap_or_default();
        let pick = |k: &str| text.lines().find(|l| l.starts_with(k)).unwrap_or("?").to_string();
        let cursor = pick("cursor at");
        let state = pick("cursor hidden");
        let inj = pick("injector:");
        // Good: at the park point (hidden on a monitor showing Windows) or hidden.
        let park = inj.split("park Some((").nth(1).and_then(|r| r.split("))").next()).map(|p| p.replace(' ', ""));
        let at = cursor.split('(').nth(1).and_then(|r| r.split(')').next()).map(|p| p.replace(' ', ""));
        let good = back
            && (state.contains("hidden by Glide true")
                || matches!((&park, &at), (Some(p), Some(a)) if {
                    let pv: Vec<f64> = p.split(',').filter_map(|v| v.parse().ok()).collect();
                    let av: Vec<f64> = a.split(',').filter_map(|v| v.parse().ok()).collect();
                    pv.len() == 2 && av.len() == 2 && (pv[0] - av[0]).abs() < 2.0 && (pv[1] - av[1]).abs() < 2.0
                }));
        if good {
            ok += 1;
        }
        let _ = writeln!(out, "round {round}: back_to_windows={back} {} | {cursor} | {state} | {inj}", if good { "OK" } else { "HALF CURSOR" });
    }
    let _ = writeln!(out, "result: {ok}/10 OK");
    info!("cursor self-test: {ok}/10 OK");
    let _ = std::fs::write(shared.dir.join("selftest.txt"), out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_is_told_from_shutdown() {
        let xml = |v: &str| format!("<Event><EventData><Data Name='param4'>0x0</Data><Data Name='param5'>{v}</Data><Data Name='param6'></Data></EventData></Event>");
        assert!(is_restart(&note_value(&xml("restart")).unwrap()));
        assert!(is_restart(&note_value(&xml("Yeniden başlat")).unwrap()));
        assert!(!is_restart(&note_value(&xml("power off")).unwrap()));
        assert!(!is_restart(&note_value(&xml("gücü kapat")).unwrap()));
        assert!(note_value("<Event/>").is_none());
    }
}
