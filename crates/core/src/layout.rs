//! Physical monitor model and cursor routing.
//!
//! The model is built around *physical monitors* (identified by EDID id), not
//! around computers.  Every monitor has a physical rectangle (user edited) and
//! a current *source* (which computer it shows).  Each computer reports the
//! displays its OS sees, in its own global coordinate space.  A display is
//! *visible* on a computer only if the monitor currently shows that computer.
//!
//! When the cursor hits the edge of the visible area of a computer, `route`
//! looks for the physical neighbour monitor in that direction and returns
//! where the cursor has to appear (same computer -> warp, other computer ->
//! switch).  Proportional entry is computed in physical space, so the cursor
//! enters at the same physical height it left.

use crate::edid::key_matches;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Computer {
    Win,
    Mac,
}

impl Computer {
    pub fn other(self) -> Computer {
        match self {
            Computer::Win => Computer::Mac,
            Computer::Mac => Computer::Win,
        }
    }
    pub fn idx(self) -> usize {
        self as usize
    }
    pub fn name(self) -> &'static str {
        match self {
            Computer::Win => "Windows",
            Computer::Mac => "Mac",
        }
    }
    pub fn parse(s: &str) -> Option<Computer> {
        match s.trim().to_ascii_lowercase().as_str() {
            "win" | "windows" | "pc" => Some(Computer::Win),
            "mac" | "macos" | "macbook" => Some(Computer::Mac),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
    /// Half open containment: [x, x+w) x [y, y+h)
    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    pub fn clamp(&self, px: f64, py: f64) -> (f64, f64) {
        (
            px.clamp(self.x, self.right() - 1.0),
            py.clamp(self.y, self.bottom() - 1.0),
        )
    }
    pub fn union(&self, o: &Rect) -> Rect {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect::new(x, y, self.right().max(o.right()) - x, self.bottom().max(o.bottom()) - y)
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    pub fn horizontal(self) -> bool {
        matches!(self, Dir::Left | Dir::Right)
    }
}

/// A display as seen by one operating system.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OsDisplay {
    /// EDID based key, e.g. "GSM5CEC" or "GSM5CEC#123".  Built-in panels use
    /// "BUILTIN" when the OS reports one.
    pub key: String,
    pub name: String,
    /// Global OS coordinates (Windows: physical pixels, macOS: points).
    pub rect: Rect,
    pub scale: f64,
    pub builtin: bool,
}

/// A configured physical monitor.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub name: String,
    /// EDID id to match ("GSM5CEC"), or "BUILTIN" for the MacBook panel.
    pub id: String,
    /// Physical placement (any unit, both monitors in the same unit).
    pub phys: Rect,
    /// A monitor that can only show one computer (MacBook built-in panel).
    pub fixed: Option<Computer>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum SourceOp {
    Keep,
    Set(Computer),
    Toggle,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ControlSpec {
    Win,
    Mac,
    Dynamic,
    Keep,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    /// Nothing there: cursor stays at the edge.
    Wall,
    /// Same computer, jump to another display (OS arrangement differs from the
    /// physical arrangement, or the in-between display is hidden).
    Warp { x: f64, y: f64 },
    /// Hand control to the other computer at this point (its OS coordinates).
    Switch { to: Computer, display: String, x: f64, y: f64 },
}

/// Where the cursor should be after a hotkey changed sources/control.
#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    pub control: Computer,
    /// None = leave the cursor where it is.
    pub point: Option<(String, f64, f64)>,
}

#[derive(Clone, Debug)]
pub struct World {
    pub monitors: Vec<Monitor>,
    /// Current source of each monitor (index aligned with `monitors`).
    pub sources: Vec<Option<Computer>>,
    /// Displays per computer, indexed by `Computer::idx()`.
    pub displays: [Vec<OsDisplay>; 2],
    /// Is the macOS agent connected?  Without it nothing on the Mac is reachable.
    pub mac_connected: bool,
    /// Treat OS displays that match no configured monitor as visible.
    pub unknown_visible: bool,
    /// Max physical gap (same unit as `phys`) still considered "adjacent".
    pub max_gap: f64,
}

impl World {
    pub fn new(monitors: Vec<Monitor>) -> World {
        let sources = monitors.iter().map(|m| m.fixed.or(Some(Computer::Win))).collect();
        World {
            monitors,
            sources,
            displays: [Vec::new(), Vec::new()],
            mac_connected: false,
            unknown_visible: true,
            max_gap: 400.0,
        }
    }

    pub fn monitor_index(&self, name: &str) -> Option<usize> {
        self.monitors.iter().position(|m| m.name.eq_ignore_ascii_case(name))
    }

    fn reachable(&self, c: Computer) -> bool {
        c == Computer::Win || self.mac_connected
    }

    fn mon_matches(m: &Monitor, d: &OsDisplay) -> bool {
        if m.id.eq_ignore_ascii_case("BUILTIN") {
            d.builtin
        } else {
            key_matches(&m.id, &d.key)
        }
    }

    /// The OS display of monitor `mon` on computer `c`, if that computer sees it.
    pub fn display_of(&self, c: Computer, mon: usize) -> Option<&OsDisplay> {
        let m = &self.monitors[mon];
        self.displays[c.idx()].iter().find(|d| Self::mon_matches(m, d))
    }

    /// Monitor index for an OS display key on computer `c`.
    pub fn monitor_of(&self, c: Computer, key: &str) -> Option<usize> {
        let d = self.displays[c.idx()].iter().find(|d| d.key == key)?;
        self.monitors.iter().position(|m| Self::mon_matches(m, d))
    }

    pub fn monitor_at(&self, c: Computer, x: f64, y: f64) -> Option<usize> {
        let d = self.displays[c.idx()].iter().find(|d| d.rect.contains(x, y))?;
        self.monitors.iter().position(|m| Self::mon_matches(m, d))
    }

    pub fn display_at(&self, c: Computer, x: f64, y: f64) -> Option<&OsDisplay> {
        self.displays[c.idx()].iter().find(|d| d.rect.contains(x, y))
    }

    /// Is monitor `mon` showing computer `c` right now, and does `c` have it attached?
    pub fn mon_visible_on(&self, c: Computer, mon: usize) -> bool {
        self.reachable(c) && self.sources[mon] == Some(c) && self.display_of(c, mon).is_some()
    }

    /// Is this OS display (on computer c) physically visible?
    pub fn display_visible(&self, c: Computer, d: &OsDisplay) -> bool {
        match self.monitors.iter().position(|m| Self::mon_matches(m, d)) {
            Some(mon) => self.sources[mon] == Some(c),
            None => self.unknown_visible,
        }
    }

    pub fn visible_displays(&self, c: Computer) -> Vec<&OsDisplay> {
        self.displays[c.idx()].iter().filter(|d| self.display_visible(c, d)).collect()
    }

    /// Displays the Mac cursor may use: configured monitors that show the
    /// Mac.  Displays that are not in the physical layout (e.g. the MacBook
    /// panel before it is placed) are excluded so the cursor cannot wander
    /// onto a screen the layout knows nothing about; if nothing configured is
    /// visible, all displays are allowed (control via F12 with no Mac monitor).
    pub fn cursor_displays(&self, c: Computer) -> Vec<&OsDisplay> {
        let v: Vec<&OsDisplay> = self.displays[c.idx()]
            .iter()
            .filter(|d| self.monitors.iter().position(|m| Self::mon_matches(m, d)).map_or(false, |i| self.sources[i] == Some(c)))
            .collect();
        v
    }

    /// Learn per-input EDID variants: a display on computer `c` that matches
    /// no monitor but is a near match (same maker, product ±3) of exactly one
    /// monitor becomes an alias of it.  Returns (monitor index, new id string).
    pub fn learn_aliases(&mut self, c: Computer) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        let keys: Vec<String> = self.displays[c.idx()].iter().map(|d| d.key.clone()).collect();
        for key in keys {
            if self.monitors.iter().any(|m| key_matches(&m.id, &key)) {
                continue;
            }
            let cands: Vec<usize> =
                (0..self.monitors.len()).filter(|&i| crate::edid::near_match(&self.monitors[i].id, &key)).collect();
            if let [i] = cands[..] {
                let base = key.split('#').next().unwrap_or(&key).to_string();
                let id = format!("{}|{}", self.monitors[i].id, base);
                self.monitors[i].id = id.clone();
                out.push((i, id));
            }
        }
        out
    }

    pub fn hidden_displays(&self, c: Computer) -> Vec<&OsDisplay> {
        self.displays[c.idx()].iter().filter(|d| !self.display_visible(c, d)).collect()
    }

    /// Rectangle the OS cursor should be confined to on computer `c`.
    /// `None` = no confinement needed (everything visible, or nothing visible).
    /// `Some(Err(()))` = visible region is not a rectangle that excludes all
    /// hidden displays; the caller must enforce per display.
    pub fn clip_rect(&self, c: Computer) -> Option<Result<Rect, ()>> {
        let vis = self.visible_displays(c);
        let hid = self.hidden_displays(c);
        if hid.is_empty() || vis.is_empty() {
            return None;
        }
        let mut u = vis[0].rect;
        for d in &vis[1..] {
            u = u.union(&d.rect);
        }
        if hid.iter().any(|h| h.rect.intersects(&u)) {
            Some(Err(()))
        } else {
            Some(Ok(u))
        }
    }

    /// Could the cursor on computer `c` ever leave through an edge?  Used to
    /// decide whether edge watching (raw input) is needed at all.
    pub fn has_exits(&self, c: Computer) -> bool {
        let other = c.other();
        if !self.reachable(other) {
            // Same computer warps are still possible when OS layout differs,
            // but only if some monitor is hidden.
            return false;
        }
        (0..self.monitors.len()).any(|i| self.mon_visible_on(other, i))
    }

    /// Physical neighbour of monitor `from` in direction `dir`, at physical
    /// coordinate `along` (y for horizontal moves, x for vertical moves).
    fn neighbour(&self, from: usize, dir: Dir, along: f64) -> Option<usize> {
        let a = self.monitors[from].phys;
        let mut best: Option<(f64, f64, usize)> = None; // (gap, perpendicular miss, idx)
        for (i, m) in self.monitors.iter().enumerate() {
            if i == from {
                continue;
            }
            let b = m.phys;
            let gap = match dir {
                Dir::Right => b.x - a.right(),
                Dir::Left => a.x - b.right(),
                Dir::Down => b.y - a.bottom(),
                Dir::Up => a.y - b.bottom(),
            };
            // Allow small overlaps from sloppy layout editing.
            if gap < -(a.w.min(a.h) * 0.1) || gap > self.max_gap {
                continue;
            }
            let (lo, hi, alo, ahi) = if dir.horizontal() {
                (b.y, b.bottom(), a.y, a.bottom())
            } else {
                (b.x, b.right(), a.x, a.right())
            };
            if hi <= alo || lo >= ahi {
                continue; // no overlap along the edge at all
            }
            let miss = if along < lo {
                lo - along
            } else if along >= hi {
                along - hi
            } else {
                0.0
            };
            let gap = gap.max(0.0);
            let better = match best {
                None => true,
                Some((bg, bm, _)) => (miss, gap) < (bm, bg),
            };
            if better {
                best = Some((gap, miss, i));
            }
        }
        best.map(|b| b.2)
    }

    /// Cursor on computer `c`, at OS point (x, y) on display `key`, tried to
    /// move further in direction `dir`.
    pub fn route(&self, c: Computer, key: &str, x: f64, y: f64, dir: Dir) -> Route {
        let Some(src_disp) = self.displays[c.idx()].iter().find(|d| d.key == key) else {
            return Route::Wall;
        };
        let Some(from) = self.monitors.iter().position(|m| Self::mon_matches(m, src_disp)) else {
            return Route::Wall;
        };
        let r = src_disp.rect;
        let t = if dir.horizontal() {
            ((y - r.y) / r.h).clamp(0.0, 0.999_999)
        } else {
            ((x - r.x) / r.w).clamp(0.0, 0.999_999)
        };
        let p = self.monitors[from].phys;
        let along = if dir.horizontal() { p.y + t * p.h } else { p.x + t * p.w };

        let mut cur = from;
        let mut along = along;
        // Walk past monitors that show nothing reachable (e.g. Mac disconnected)?
        // No: a monitor that is dark for us is a wall.  Only one hop.
        let Some(n) = self.neighbour(cur, dir, along) else {
            return Route::Wall;
        };
        cur = n;
        let target = match self.sources[cur] {
            Some(t) if self.mon_visible_on(t, cur) => t,
            _ => return Route::Wall,
        };
        let np = self.monitors[cur].phys;
        let t2 = if dir.horizontal() {
            along = along.clamp(np.y, np.bottom());
            ((along - np.y) / np.h).clamp(0.0, 0.999_999)
        } else {
            along = along.clamp(np.x, np.right());
            ((along - np.x) / np.w).clamp(0.0, 0.999_999)
        };
        let d = self.display_of(target, cur).expect("visible implies attached");
        let dr = d.rect;
        let (ex, ey) = match dir {
            Dir::Right => (dr.x, dr.y + t2 * dr.h),
            Dir::Left => (dr.right() - 1.0, dr.y + t2 * dr.h),
            Dir::Down => (dr.x + t2 * dr.w, dr.y),
            Dir::Up => (dr.x + t2 * dr.w, dr.bottom() - 1.0),
        };
        let (ex, ey) = (ex.floor(), ey.floor());
        if target == c {
            Route::Warp { x: ex, y: ey }
        } else {
            Route::Switch { to: target, display: d.key.clone(), x: ex, y: ey }
        }
    }

    /// Apply source operations.  Returns the list of (monitor index, new
    /// source) that actually changed and must be sent to the hardware.
    pub fn apply_sources(&mut self, ops: &[(usize, SourceOp)]) -> Vec<(usize, Computer)> {
        let mut changed = Vec::new();
        for &(i, op) in ops {
            if self.monitors[i].fixed.is_some() {
                continue;
            }
            let cur = self.sources[i].unwrap_or(Computer::Win);
            let new = match op {
                SourceOp::Keep => continue,
                SourceOp::Set(c) => c,
                SourceOp::Toggle => cur.other(),
            };
            // Always (re)send Set even if we believe it is already there: the
            // user may have changed the input with the monitor's own buttons.
            self.sources[i] = Some(new);
            changed.push((i, new));
        }
        changed
    }

    /// Decide who gets keyboard/mouse after sources changed.
    ///
    /// * explicit Win/Mac: that computer.
    /// * Dynamic: if all switchable monitors show the same computer -> it.
    ///   Otherwise the cursor stays on its *physical* monitor and control
    ///   follows that monitor's source.  If that is not possible, control
    ///   stays where it is if it still has a visible monitor, else it moves.
    /// * Keep: control stays, cursor is moved only if its display got hidden.
    pub fn place(&self, prev: Computer, cursor: Option<(usize, f64, f64)>, spec: ControlSpec) -> Placement {
        let switchable: Vec<usize> =
            (0..self.monitors.len()).filter(|&i| self.monitors[i].fixed.is_none()).collect();
        let unanimous = {
            let mut it = switchable.iter().map(|&i| self.sources[i]);
            match it.next() {
                Some(first) if it.all(|s| s == first) => first,
                _ => None,
            }
        };
        let has_visible = |c: Computer| (0..self.monitors.len()).any(|i| self.mon_visible_on(c, i));
        let control = match spec {
            ControlSpec::Win => Computer::Win,
            ControlSpec::Mac => Computer::Mac,
            ControlSpec::Keep => prev,
            ControlSpec::Dynamic => {
                if let Some(u) = unanimous.filter(|&u| self.reachable(u)) {
                    u
                } else if let Some(t) = cursor
                    .and_then(|(m, _, _)| self.sources[m].map(|s| (m, s)))
                    .filter(|&(m, s)| self.mon_visible_on(s, m))
                    .map(|(_, s)| s)
                {
                    t
                } else if has_visible(prev) {
                    prev
                } else {
                    prev.other()
                }
            }
        };
        let control = if self.reachable(control) { control } else { Computer::Win };

        // Where to put the cursor on `control`.
        let centre_of = |mon: usize| -> Option<(String, f64, f64)> {
            let d = self.display_of(control, mon)?;
            let (x, y) = d.rect.center();
            Some((d.key.clone(), x.floor(), y.floor()))
        };
        // 1. same physical monitor, same relative position
        if let Some((m, rx, ry)) = cursor {
            if self.mon_visible_on(control, m) {
                if control == prev {
                    return Placement { control, point: None };
                }
                let d = self.display_of(control, m).unwrap();
                let x = (d.rect.x + rx * d.rect.w).floor();
                let y = (d.rect.y + ry * d.rect.h).floor();
                return Placement { control, point: Some((d.key.clone(), x, y)) };
            }
        }
        // 2. any visible monitor, preferring the physically nearest one
        let mut vis: Vec<usize> = (0..self.monitors.len()).filter(|&i| self.mon_visible_on(control, i)).collect();
        if let Some((m, _, _)) = cursor {
            let (cx, cy) = self.monitors[m].phys.center();
            vis.sort_by(|&a, &b| {
                let da = dist(self.monitors[a].phys.center(), (cx, cy));
                let db = dist(self.monitors[b].phys.center(), (cx, cy));
                da.partial_cmp(&db).unwrap()
            });
        }
        if let Some(&m) = vis.first() {
            return Placement { control, point: centre_of(m) };
        }
        // 3. nothing visible on that computer (e.g. F12 while both monitors show
        //    Windows): any visible unknown display, else the first display.
        let any = self
            .visible_displays(control)
            .into_iter()
            .next()
            .or_else(|| self.displays[control.idx()].first());
        Placement {
            control,
            point: any.map(|d| {
                let (x, y) = d.rect.center();
                (d.key.clone(), x.floor(), y.floor())
            }),
        }
    }

    /// Where to hide the cursor of computer `c` while it is not in control:
    /// a point on a display that is attached but shows the other computer.
    pub fn park_point(&self, c: Computer) -> Option<(f64, f64)> {
        self.hidden_displays(c).first().map(|d| {
            let (x, y) = d.rect.center();
            (x.floor(), y.floor())
        })
    }
}

fn dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LG: usize = 0;
    const ASUS: usize = 1;

    /// The user's setup: ASUS physically left, LG physically right, both
    /// 2560x1440.  Windows arranges ASUS at -2560 (LG primary at 0).  The Mac
    /// arranges LG at 0 and ASUS at 2560 (deliberately "wrong" to prove that
    /// routing uses the physical layout, not the OS layout).
    fn world() -> World {
        let mut w = World::new(vec![
            Monitor { name: "LG".into(), id: "GSM5CEC".into(), phys: Rect::new(2560.0, 0.0, 2560.0, 1440.0), fixed: None },
            Monitor { name: "ASUS".into(), id: "AUS2723".into(), phys: Rect::new(0.0, 0.0, 2560.0, 1440.0), fixed: None },
        ]);
        w.displays[0] = vec![
            OsDisplay { key: "GSM5CEC".into(), name: "LG".into(), rect: Rect::new(0.0, 0.0, 2560.0, 1440.0), scale: 1.0, builtin: false },
            OsDisplay { key: "AUS2723".into(), name: "ASUS".into(), rect: Rect::new(-2560.0, 0.0, 2560.0, 1440.0), scale: 1.0, builtin: false },
        ];
        w.displays[1] = vec![
            OsDisplay { key: "GSM5CEC#77".into(), name: "LG".into(), rect: Rect::new(0.0, 0.0, 2560.0, 1440.0), scale: 1.0, builtin: false },
            OsDisplay { key: "AUS2723".into(), name: "ASUS".into(), rect: Rect::new(2560.0, 0.0, 2560.0, 1440.0), scale: 1.0, builtin: false },
        ];
        w.mac_connected = true;
        w
    }

    fn set(w: &mut World, lg: Computer, asus: Computer) {
        w.sources[LG] = Some(lg);
        w.sources[ASUS] = Some(asus);
    }

    #[test]
    fn f3_lg_mac_asus_win_cross_right_to_mac() {
        let mut w = world();
        set(&mut w, Computer::Mac, Computer::Win);
        // Windows cursor on ASUS right edge at 25% height -> enters LG on Mac, left edge, 25%
        let r = w.route(Computer::Win, "AUS2723", -1.0, 360.0, Dir::Right);
        assert_eq!(r, Route::Switch { to: Computer::Mac, display: "GSM5CEC#77".into(), x: 0.0, y: 360.0 });
        // and back: Mac LG left edge -> Windows ASUS right edge
        let r = w.route(Computer::Mac, "GSM5CEC#77", 0.0, 1080.0, Dir::Left);
        assert_eq!(r, Route::Switch { to: Computer::Win, display: "AUS2723".into(), x: -1.0, y: 1080.0 });
        // Mac must not go right from LG (nothing physically there)
        assert_eq!(w.route(Computer::Mac, "GSM5CEC#77", 2559.0, 10.0, Dir::Right), Route::Wall);
        // Windows clip: only ASUS visible
        assert_eq!(w.clip_rect(Computer::Win), Some(Ok(Rect::new(-2560.0, 0.0, 2560.0, 1440.0))));
        // Mac hides its cursor on the ASUS (shows Windows)
        assert_eq!(w.park_point(Computer::Mac), Some((3840.0, 720.0)));
        assert_eq!(w.park_point(Computer::Win), Some((1280.0, 720.0)));
    }

    #[test]
    fn f4_lg_win_asus_mac_cross_left_to_mac() {
        let mut w = world();
        set(&mut w, Computer::Win, Computer::Mac);
        let r = w.route(Computer::Win, "GSM5CEC", 0.0, 720.0, Dir::Left);
        // Mac's ASUS sits at x=2560 in Mac coordinates; enter at its right edge
        assert_eq!(r, Route::Switch { to: Computer::Mac, display: "AUS2723".into(), x: 5119.0, y: 720.0 });
        let r = w.route(Computer::Mac, "AUS2723", 5119.0, 100.0, Dir::Right);
        assert_eq!(r, Route::Switch { to: Computer::Win, display: "GSM5CEC".into(), x: 0.0, y: 100.0 });
        // Mac: moving left from ASUS hits a wall (LG to its left in *Mac* coords is hidden)
        assert_eq!(w.route(Computer::Mac, "AUS2723", 2560.0, 100.0, Dir::Left), Route::Wall);
        assert_eq!(w.clip_rect(Computer::Win), Some(Ok(Rect::new(0.0, 0.0, 2560.0, 1440.0))));
    }

    #[test]
    fn both_same_computer_is_plain_extended_desktop() {
        let mut w = world();
        set(&mut w, Computer::Win, Computer::Win);
        assert_eq!(w.clip_rect(Computer::Win), None);
        assert!(!w.has_exits(Computer::Win));
        assert_eq!(w.route(Computer::Win, "GSM5CEC", 2559.0, 10.0, Dir::Right), Route::Wall);
        // Mac: both shown -> Mac arrangement is LG|ASUS but physical is ASUS|LG:
        set(&mut w, Computer::Mac, Computer::Mac);
        // Mac going left from its ASUS (x=2560) would land on LG per macOS; the
        // physical neighbour to the left of ASUS is nothing -> but macOS moves it
        // itself, we only get called at the outer edge.  Outer edge of LG (x=0)
        // going left: physical left of LG is ASUS -> warp to ASUS right edge.
        let r = w.route(Computer::Mac, "GSM5CEC#77", 0.0, 700.0, Dir::Left);
        assert_eq!(r, Route::Warp { x: 5119.0, y: 700.0 });
    }

    #[test]
    fn proportional_entry_with_different_sizes() {
        let mut w = world();
        // Make the Mac LG display a scaled 1920x1080 (points) mode
        w.displays[1][0].rect = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        set(&mut w, Computer::Mac, Computer::Win);
        let r = w.route(Computer::Win, "AUS2723", -1.0, 720.0, Dir::Right);
        assert_eq!(r, Route::Switch { to: Computer::Mac, display: "GSM5CEC#77".into(), x: 0.0, y: 540.0 });
    }

    #[test]
    fn disconnected_mac_is_a_wall() {
        let mut w = world();
        set(&mut w, Computer::Mac, Computer::Win);
        w.mac_connected = false;
        assert_eq!(w.route(Computer::Win, "AUS2723", -1.0, 360.0, Dir::Right), Route::Wall);
        assert!(!w.has_exits(Computer::Win));
        let p = w.place(Computer::Mac, Some((LG, 0.5, 0.5)), ControlSpec::Mac);
        assert_eq!(p.control, Computer::Win);
    }

    #[test]
    fn macbook_builtin_below() {
        let mut w = world();
        w.monitors.push(Monitor {
            name: "MacBook".into(),
            id: "BUILTIN".into(),
            phys: Rect::new(3000.0, 1500.0, 1512.0, 982.0),
            fixed: Some(Computer::Mac),
        });
        w.sources.push(Some(Computer::Mac));
        w.displays[1].push(OsDisplay { key: "APP1234".into(), name: "Built-in".into(), rect: Rect::new(0.0, 1440.0, 1512.0, 982.0), scale: 2.0, builtin: true });
        set(&mut w, Computer::Win, Computer::Win);
        assert!(w.has_exits(Computer::Win));
        // Windows LG bottom edge at x=1000 (phys 3560) -> MacBook top edge
        let r = w.route(Computer::Win, "GSM5CEC", 1000.0, 1439.0, Dir::Down);
        match r {
            Route::Switch { to: Computer::Mac, display, x, y } => {
                assert_eq!(display, "APP1234");
                assert_eq!(y, 1440.0);
                assert_eq!(x, ((3560.0 - 3000.0) / 1512.0 * 1512.0f64).floor());
            }
            other => panic!("{other:?}"),
        }
        // F1 (all switchable on Windows) dynamic -> Windows even though builtin shows Mac
        let p = w.place(Computer::Mac, Some((LG, 0.5, 0.5)), ControlSpec::Dynamic);
        assert_eq!(p.control, Computer::Win);
    }

    #[test]
    fn hotkey_semantics() {
        let mut w = world();
        // F2: both Mac -> control Mac, cursor stays on same physical monitor
        set(&mut w, Computer::Win, Computer::Win);
        let ch = w.apply_sources(&[(LG, SourceOp::Set(Computer::Mac)), (ASUS, SourceOp::Set(Computer::Mac))]);
        assert_eq!(ch.len(), 2);
        let p = w.place(Computer::Win, Some((LG, 0.25, 0.5)), ControlSpec::Mac);
        assert_eq!(p, Placement { control: Computer::Mac, point: Some(("GSM5CEC#77".into(), 640.0, 720.0)) });

        // F5 from F1 state with cursor on ASUS: LG toggles to Mac, cursor stays on Windows
        set(&mut w, Computer::Win, Computer::Win);
        w.apply_sources(&[(LG, SourceOp::Toggle), (ASUS, SourceOp::Keep)]);
        assert_eq!(w.sources[LG], Some(Computer::Mac));
        let p = w.place(Computer::Win, Some((ASUS, 0.5, 0.5)), ControlSpec::Dynamic);
        assert_eq!(p, Placement { control: Computer::Win, point: None });
        // ... with the cursor on LG: control follows the LG to the Mac
        let p = w.place(Computer::Win, Some((LG, 0.5, 0.5)), ControlSpec::Dynamic);
        assert_eq!(p.control, Computer::Mac);

        // F7 toggle both from (Mac, Win) -> (Win, Mac)
        set(&mut w, Computer::Mac, Computer::Win);
        w.apply_sources(&[(LG, SourceOp::Toggle), (ASUS, SourceOp::Toggle)]);
        assert_eq!((w.sources[LG], w.sources[ASUS]), (Some(Computer::Win), Some(Computer::Mac)));

        // F11 / F12: only control
        let p = w.place(Computer::Win, Some((LG, 0.5, 0.5)), ControlSpec::Mac);
        assert_eq!(p.control, Computer::Mac);
        assert_eq!(p.point.unwrap().0, "AUS2723");

        // Keep: cursor display got hidden -> moved to a visible one
        set(&mut w, Computer::Mac, Computer::Win);
        let p = w.place(Computer::Win, Some((LG, 0.5, 0.5)), ControlSpec::Keep);
        assert_eq!(p, Placement { control: Computer::Win, point: Some(("AUS2723".into(), -1280.0, 720.0)) });
    }

    #[test]
    fn mac_sees_other_product_codes() {
        // Real data from the user's Mac: LG = GSM5CEB, ASUS = AUS2722 on the Mac inputs.
        let mut w = world();
        w.displays[1] = vec![
            OsDisplay { key: "GSM5CEB#634208".into(), name: "LG".into(), rect: Rect::new(0.0, 0.0, 2560.0, 1440.0), scale: 1.0, builtin: false },
            OsDisplay { key: "APPA05C#4251086178".into(), name: "Built-in".into(), rect: Rect::new(-1512.0, 0.0, 1512.0, 982.0), scale: 2.0, builtin: true },
            OsDisplay { key: "AUS2722#16843009".into(), name: "ASUS".into(), rect: Rect::new(-4072.0, 123.0, 2560.0, 1440.0), scale: 1.0, builtin: false },
        ];
        set(&mut w, Computer::Mac, Computer::Win);
        // Before learning: the Mac LG is unknown -> wall (the reported bug)
        assert_eq!(w.route(Computer::Win, "AUS2723", -1.0, 360.0, Dir::Right), Route::Wall);
        let learned = w.learn_aliases(Computer::Mac);
        assert_eq!(learned.len(), 2);
        assert_eq!(w.monitors[LG].id, "GSM5CEC|GSM5CEB");
        assert_eq!(w.monitors[ASUS].id, "AUS2723|AUS2722");
        let r = w.route(Computer::Win, "AUS2723", -1.0, 360.0, Dir::Right);
        assert_eq!(r, Route::Switch { to: Computer::Mac, display: "GSM5CEB#634208".into(), x: 0.0, y: 360.0 });
        // Cursor on the Mac may only use the LG, never the MacBook panel (not in the layout)
        let keys: Vec<_> = w.cursor_displays(Computer::Mac).iter().map(|d| d.key.clone()).collect();
        assert_eq!(keys, vec!["GSM5CEB#634208".to_string()]);
        // Mac LG left edge -> Windows ASUS right edge (even though macOS has the MacBook panel there)
        let r = w.route(Computer::Mac, "GSM5CEB#634208", 0.0, 720.0, Dir::Left);
        assert_eq!(r, Route::Switch { to: Computer::Win, display: "AUS2723".into(), x: -1.0, y: 720.0 });
        // F4 layout
        set(&mut w, Computer::Win, Computer::Mac);
        let r = w.route(Computer::Win, "GSM5CEC", 0.0, 720.0, Dir::Left);
        assert_eq!(r, Route::Switch { to: Computer::Mac, display: "AUS2722#16843009".into(), x: -1513.0, y: 843.0 });
        // learning is idempotent
        assert!(w.learn_aliases(Computer::Mac).is_empty());
    }

    #[test]
    fn clip_non_rectangular() {
        // three monitors in a row, middle one hidden -> bounding box includes hidden
        let mut w = World::new(vec![
            Monitor { name: "A".into(), id: "AAA0001".into(), phys: Rect::new(0.0, 0.0, 100.0, 100.0), fixed: None },
            Monitor { name: "B".into(), id: "BBB0001".into(), phys: Rect::new(100.0, 0.0, 100.0, 100.0), fixed: None },
            Monitor { name: "C".into(), id: "CCC0001".into(), phys: Rect::new(200.0, 0.0, 100.0, 100.0), fixed: None },
        ]);
        for (i, k) in ["AAA0001", "BBB0001", "CCC0001"].iter().enumerate() {
            w.displays[0].push(OsDisplay { key: k.to_string(), name: k.to_string(), rect: Rect::new(i as f64 * 100.0, 0.0, 100.0, 100.0), scale: 1.0, builtin: false });
        }
        w.sources[1] = Some(Computer::Mac);
        assert_eq!(w.clip_rect(Computer::Win), Some(Err(())));
    }
}
