//! The host's hands on the guest: look at the screen, put the pointer on a
//! pixel, click, press keys. Shared by the VNC server and the monitor's
//! `screen`, `ptr` and `key` commands, for every machine and board.
//!
//! The guest's mouse is relative (PS/2), and the X server accelerates what
//! it reads, so a position cannot be sent. Instead the pointer is steered:
//! send a move, read back where the board's hardware cursor went (IRIX always
//! uses it), and correct until the pointer sits on the target. The hardware
//! knows the glyph's top-left, not its hotspot. A hotspot is known exactly
//! when the pointer is pinned in the top-left corner (X keeps the pointer on
//! screen, so it is at 0,0), which the first move does once, or when a new
//! shape appears after a move small enough that X does not accelerate it
//! (the pointer then moved exactly that far). Until then a new shape's
//! hotspot is guessed as its tip plus the offset the known shapes showed.
//! Only the top and left edges pin reliably: the size X uses can differ
//! from the board's visible size by a few pixels.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use winit::keyboard::KeyCode;

use crate::dev::ps2::Ps2Controller;
use crate::gfx_display::{GfxDisplay, HwCursor};

/// PS/2 button bits.
pub const BUTTON_LEFT: u8 = 1;
pub const BUTTON_RIGHT: u8 = 2;
pub const BUTTON_MIDDLE: u8 = 4;

/// How long a move waits for the cursor to answer one packet.
const MOVE_ANSWER: Duration = Duration::from_millis(250);
/// How long the cursor must stay put after a move before the next step.
const SETTLE: Duration = Duration::from_millis(20);
/// How long the cursor may be off before a move gives up on it.
const CURSOR_GAP: Duration = Duration::from_millis(400);
/// How long the pointer may ignore the mouse (the guest busy) before a move
/// gives up.
const STALL_LIMIT: Duration = Duration::from_millis(3000);
/// Moves this small (mickeys) are sent exactly: under X's acceleration
/// threshold, they move the pointer as far as they say.
const EXACT_STEP: i32 = 3;

pub struct HostInput {
    /// The machine's screens in head order; empty when headless.
    displays: Vec<Arc<dyn GfxDisplay>>,
    /// The one this input shows and steers on.
    screen: usize,
    ps2: Arc<Ps2Controller>,
    /// Buttons held now (PS/2 bits), sent with every move. One mouse, so every screen's input shares it.
    buttons: Arc<AtomicU8>,
    /// Hotspots seen exactly, by glyph shape.
    hotspots: Arc<Mutex<HashMap<u64, (i32, i32)>>>,
    /// Hotspot minus tip of the last shape learnt: the guess for a new one.
    bias: Arc<Mutex<(i32, i32)>>,
    /// Pixels the pointer moves per mickey on a large move (X's
    /// acceleration), learnt as moves are made.
    gain: Mutex<f32>,
    /// One steering loop at a time: two would fight over the pointer.
    seek: Arc<Mutex<()>>,
    /// The corner calibration has succeeded. The hotspot map alone does not say: further screens fill it too.
    calibrated: AtomicBool,
}

/// Where a move ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveResult {
    /// The pointer is on the target.
    Reached,
    /// Time ran out this far (x, y) from the target.
    Short(i32, i32),
}

impl HostInput {
    pub fn new(display: Option<Arc<dyn GfxDisplay>>, ps2: Arc<Ps2Controller>) -> Self {
        Self::with_displays(display.into_iter().collect(), ps2)
    }

    pub(crate) fn with_displays(displays: Vec<Arc<dyn GfxDisplay>>, ps2: Arc<Ps2Controller>) -> Self {
        Self {
            displays,
            screen: 0,
            ps2,
            buttons: Default::default(),
            hotspots: Default::default(),
            bias: Default::default(),
            gain: Mutex::new(1.0),
            seek: Default::default(),
            calibrated: AtomicBool::new(false),
        }
    }

    /// Build one for a machine and add its commands to the machine's monitor.
    pub fn attach(machine: &dyn crate::workstation::Workstation) -> Arc<Self> {
        let displays = (0..).map_while(|n| machine.display(n)).collect();
        let hi = Arc::new(Self::with_displays(displays, machine.get_ps2()));
        machine.register_monitor_device(hi.clone());
        hi
    }

    pub fn display(&self) -> Option<&Arc<dyn GfxDisplay>> {
        self.displays.get(self.screen)
    }

    /// How many screens the machine has.
    pub fn screen_count(&self) -> usize {
        self.displays.len()
    }

    /// An input for screen `n`: the same keyboard and mouse, steering by that screen's cursor.
    pub fn for_screen(&self, n: usize) -> Result<HostInput, String> {
        if n >= self.displays.len() {
            return Err(format!("no screen {n}: this machine has {} (screen list)", self.displays.len()));
        }
        Ok(Self {
            screen: n,
            buttons: self.buttons.clone(),
            hotspots: self.hotspots.clone(),
            bias: self.bias.clone(),
            seek: self.seek.clone(),
            ..Self::with_displays(self.displays.clone(), self.ps2.clone())
        })
    }

    /// Whether this input steers on a screen after the first, where the pointer may not be.
    pub(crate) fn is_further_screen(&self) -> bool {
        self.screen != 0
    }

    pub fn ps2(&self) -> &Arc<Ps2Controller> {
        &self.ps2
    }

    /// The display's visible size, (0, 0) before it has a mode.
    pub fn screen_size(&self) -> (usize, usize) {
        self.display().map(|d| {
            let s = d.screen().lock();
            (s.width, s.height)
        }).unwrap_or((0, 0))
    }

    fn cursor(&self) -> Option<HwCursor> {
        self.display()?.hw_cursor()
    }

    /// The cursor, waiting out a short gap: X servers turn the hardware
    /// cursor off for a moment while they draw under it or change it.
    fn cursor_settled(&self) -> Option<HwCursor> {
        let start = Instant::now();
        loop {
            if let Some(c) = self.cursor() {
                return Some(c);
            }
            if start.elapsed() >= CURSOR_GAP {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The hotspot of a glyph: seen exactly, or else guessed.
    pub fn hotspot(&self, c: &HwCursor) -> (i32, i32) {
        self.known_hotspot(c).unwrap_or_else(|| {
            let (tx, ty) = c.tip();
            let (bx, by) = *self.bias.lock();
            (tx + bx, ty + by)
        })
    }

    fn known_hotspot(&self, c: &HwCursor) -> Option<(i32, i32)> {
        self.hotspots.lock().get(&c.shape_key()).copied()
    }

    fn learn(&self, c: &HwCursor, hot: (i32, i32)) {
        if !hotspot_plausible(c, hot) {
            return;
        }
        self.hotspots.lock().insert(c.shape_key(), hot);
        let (tx, ty) = c.tip();
        *self.bias.lock() = (hot.0 - tx, hot.1 - ty);
    }

    /// Where the pointer is, by the hardware cursor; None while it is off.
    pub fn pointer(&self) -> Option<(i32, i32)> {
        let c = self.cursor()?;
        let (hx, hy) = self.hotspot(&c);
        Some((c.x + hx, c.y + hy))
    }

    /// Steer the pointer onto (x, y), clamped to the screen. `retarget` is
    /// asked between steps for a newer target (a VNC viewer still moving).
    /// Errors when there is no cursor to steer by or it does not move.
    pub fn move_to(&self, x: i32, y: i32, timeout: Duration,
                   retarget: &mut dyn FnMut() -> Option<(i32, i32)>) -> Result<MoveResult, String> {
        let _one = self.seek.lock();
        // Not on a further screen: pushing for its corner could take the pointer to the screen beside it.
        if !self.is_further_screen() && !self.calibrated.load(Ordering::Relaxed) {
            // Once: pin the pointer in the corner to know a hotspot exactly.
            self.calibrate_locked()?;
        }
        let deadline = Instant::now() + timeout;
        let (mut tx, mut ty) = (x, y);
        let mut stalls = [0u32; 2];
        let mut last_motion = Instant::now();
        // How far right/down the pointer goes, once seen pinned there: a
        // board that draws the cursor a pixel off leaves the last column or
        // row out of reach, and a move there ends at the edge.
        let mut far_edge: [Option<i32>; 2] = [None; 2];
        loop {
            if let Some(t) = retarget() {
                (tx, ty) = t;
                stalls = [0; 2];
            }
            let (w, h) = self.screen_size();
            if w == 0 {
                return Err("the display has no video mode yet".into());
            }
            let (tx, ty) = (tx.clamp(0, w as i32 - 1), ty.clamp(0, h as i32 - 1));
            let (tx, ty) = (far_edge[0].map_or(tx, |e| tx.min(e)), far_edge[1].map_or(ty, |e| ty.min(e)));
            let c = self.cursor_settled().ok_or("the hardware cursor is off (no X server yet?)")?;
            let (hx, hy) = self.hotspot(&c);
            let (ex, ey) = (tx - (c.x + hx), ty - (c.y + hy));
            if ex == 0 && ey == 0 {
                return Ok(MoveResult::Reached);
            }
            if Instant::now() >= deadline {
                return Ok(MoveResult::Short(ex, ey));
            }
            let gain = *self.gain.lock();
            let step = |e: i32| -> i32 {
                if e.abs() <= EXACT_STEP {
                    e
                } else {
                    match ((e as f32 / gain).round() as i32).clamp(-127, 127) {
                        0 => e.signum(),
                        s => s,
                    }
                }
            };
            let (sx, sy) = (step(ex), step(ey));
            // Steer from where the cursor is, not from moves still queued:
            // let a busy guest catch up before sending more.
            let queued = Instant::now();
            while self.ps2.mouse_pending() > 0 && queued.elapsed() < MOVE_ANSWER {
                std::thread::sleep(Duration::from_millis(1));
            }
            if self.ps2.mouse_pending() > 0 {
                if last_motion.elapsed() >= STALL_LIMIT {
                    return Err("the guest is not reading the mouse".into());
                }
                continue;
            }
            self.ps2.push_mouse_input(self.buttons.load(Ordering::Relaxed), sx, sy, 0);

            // Wait for the X server to read it and move the cursor, then
            // for the cursor to settle: a board may show a move a frame late,
            // and steering from a position before the last step oscillates.
            let sent = Instant::now();
            let mut now_at: Option<HwCursor> = None;
            let mut changed_at = sent;
            while sent.elapsed() < MOVE_ANSWER {
                std::thread::sleep(Duration::from_millis(1));
                match self.cursor() {
                    Some(n) if (n.x, n.y) != (c.x, c.y) || n.mask != c.mask => {
                        if now_at.as_ref().is_none_or(|m| (m.x, m.y, &m.mask) != (n.x, n.y, &n.mask)) {
                            changed_at = Instant::now();
                            now_at = Some(n);
                        } else if changed_at.elapsed() >= SETTLE {
                            break;
                        }
                    }
                    Some(_) | None => {}
                }
            }
            let (mx, my) = match &now_at {
                Some(n) if n.mask == c.mask => (n.x - c.x, n.y - c.y),
                Some(n) => {
                    // A new shape. After an unaccelerated step from a known
                    // shape the pointer moved exactly (sx, sy): that gives
                    // the new hotspot.
                    if sx.abs() <= EXACT_STEP && sy.abs() <= EXACT_STEP && self.known_hotspot(n).is_none() {
                        if let Some((ohx, ohy)) = self.known_hotspot(&c) {
                            // Let X finish the move before reading the glyph.
                            std::thread::sleep(Duration::from_millis(5));
                            if let Some(n) = self.cursor().filter(|m| m.mask == n.mask) {
                                let (px, py) = (c.x + ohx + sx, c.y + ohy + sy);
                                self.learn(&n, (px - n.x, py - n.y));
                            }
                        }
                    }
                    stalls = [0; 2];
                    continue;
                }
                None => (0, 0),
            };
            // Learn the acceleration from large steps.
            for (m, s) in [(mx, sx), (my, sy)] {
                if s.abs() > EXACT_STEP * 2 && m != 0 && m.signum() == s.signum() {
                    let mut g = self.gain.lock();
                    *g = (*g * 0.5 + (m as f32 / s as f32) * 0.5).clamp(0.25, 8.0);
                }
            }
            // An axis that will not move although pushed: pinned at an edge
            // (X keeps the pointer on screen). At the left or top edge the
            // pointer is at 0, which tells the hotspot. Or the guest is not
            // reading the mouse.
            let size = c.size as i32;
            let mut learnt = false;
            for (axis, (m, s, pos)) in [(mx, sx, c.x), (my, sy, c.y)].into_iter().enumerate() {
                if s == 0 || m != 0 {
                    stalls[axis] = 0;
                    continue;
                }
                stalls[axis] += 1;
                if stalls[axis] < 2 {
                    continue;
                }
                if s > 0 {
                    // Within a glyph of the right or bottom edge: that is
                    // the edge.
                    let p = pos + [hx, hy][axis];
                    if p >= [w, h][axis] as i32 - size {
                        far_edge[axis] = Some(p);
                        learnt = true;
                    }
                    continue;
                }
                let hot = -pos;
                if (-size..size).contains(&hot) && hot != [hx, hy][axis] {
                    let mut both = (hx, hy);
                    if axis == 0 { both.0 = hot } else { both.1 = hot }
                    self.learn(&c, both);
                    stalls[axis] = 0;
                    learnt = true;
                }
            }
            if mx != 0 || my != 0 || learnt {
                last_motion = Instant::now();
            }
            if last_motion.elapsed() >= STALL_LIMIT {
                return Err(if self.ps2.mouse_enabled() {
                    "the cursor does not follow the mouse (guest busy, or no X server?)".into()
                } else {
                    "the guest has not enabled the mouse".into()
                });
            }
        }
    }

    /// Move, then check the move arrived.
    pub fn move_to_exact(&self, x: i32, y: i32) -> Result<(), String> {
        match self.move_to(x, y, Duration::from_secs(3), &mut || None)? {
            MoveResult::Reached => Ok(()),
            MoveResult::Short(ex, ey) => Err(format!("pointer stopped {ex},{ey} short of {x},{y}")),
        }
    }

    /// Push the pointer into the top-left corner and learn the current
    /// glyph's hotspot from where the cursor stops. Returns the hotspot.
    pub fn calibrate(&self) -> Result<(i32, i32), String> {
        let _one = self.seek.lock();
        self.calibrate_locked()
    }

    fn calibrate_locked(&self) -> Result<(i32, i32), String> {
        // Keep pushing up-left until the cursor has stayed put for a while
        // although the guest read every packet: then X has it pinned.
        const PINNED: Duration = Duration::from_millis(150);
        let start = Instant::now();
        let mut still: Option<((i32, i32), Instant)> = None;
        while start.elapsed() < Duration::from_secs(10) {
            let drained = Instant::now();
            while self.ps2.mouse_pending() > 0 && drained.elapsed() < Duration::from_millis(500) {
                std::thread::sleep(Duration::from_millis(2));
            }
            let c = self.cursor_settled().ok_or("the hardware cursor is off")?;
            match still {
                Some((at, since)) if at == (c.x, c.y) && self.ps2.mouse_pending() == 0 => {
                    if since.elapsed() >= PINNED {
                        let hot = (-c.x, -c.y);
                        if !hotspot_plausible(&c, hot) {
                            return Err(format!("the cursor stopped at {},{}, not in the corner", c.x, c.y));
                        }
                        self.learn(&c, hot);
                        self.calibrated.store(true, Ordering::Relaxed);
                        return Ok(hot);
                    }
                }
                _ => still = Some(((c.x, c.y), Instant::now())),
            }
            self.ps2.push_mouse_input(self.buttons.load(Ordering::Relaxed), -100, -100, 0);
            std::thread::sleep(Duration::from_millis(20));
        }
        Err("the cursor never settled in the corner".into())
    }

    /// A raw relative move, as a mouse would send it.
    pub fn nudge(&self, dx: i32, dy: i32) {
        let b = self.buttons.load(Ordering::Relaxed);
        // Packets carry 9-bit deltas.
        let (mut dx, mut dy) = (dx, dy);
        while dx != 0 || dy != 0 {
            let (sx, sy) = (dx.clamp(-200, 200), dy.clamp(-200, 200));
            self.ps2.push_mouse_input(b, sx, sy, 0);
            (dx, dy) = (dx - sx, dy - sy);
        }
    }

    /// Hold exactly `mask` (PS/2 bits) from now on.
    pub fn set_buttons(&self, mask: u8) {
        if self.buttons.swap(mask, Ordering::Relaxed) != mask {
            self.ps2.push_mouse_input(mask, 0, 0, 0);
        }
    }

    pub fn buttons(&self) -> u8 {
        self.buttons.load(Ordering::Relaxed)
    }

    /// Wheel clicks (positive away from the user); only reaches a guest
    /// that has switched the mouse to its wheel mode.
    pub fn wheel(&self, dz: i32) {
        self.ps2.push_mouse_input(self.buttons.load(Ordering::Relaxed), 0, 0, dz);
    }

    /// Press and release `button` `count` times where the pointer is.
    pub fn click(&self, button: u8, count: u32) {
        let held = self.buttons.load(Ordering::Relaxed);
        for i in 0..count {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(60));
            }
            self.set_buttons(held | button);
            std::thread::sleep(Duration::from_millis(40));
            self.set_buttons(held & !button);
        }
    }

    pub fn key(&self, code: KeyCode, down: bool) {
        self.ps2.push_kb(code, down);
    }

    /// Press a chord such as `ctrl+alt+F1`, or with `down` = Some, only
    /// press or only release it.
    pub fn chord(&self, chord: &str, down: Option<bool>) -> Result<(), String> {
        let keys = chord.split('+').filter(|s| !s.is_empty())
            .map(|n| crate::keysym::from_name(n).ok_or_else(|| format!("unknown key '{n}'")))
            .collect::<Result<Vec<_>, _>>()?;
        if keys.is_empty() {
            return Err("no key named".into());
        }
        if down != Some(false) {
            for &k in &keys {
                self.key(k, true);
            }
        }
        if down.is_none() {
            std::thread::sleep(Duration::from_millis(30));
        }
        if down != Some(true) {
            for &k in keys.iter().rev() {
                self.key(k, false);
            }
        }
        Ok(())
    }

    /// Type text on a US keyboard; returns how many characters had a key.
    pub fn type_text(&self, text: &str) -> usize {
        text.chars().filter(|&ch| match crate::keysym::char_key(ch) {
            Some((k, shifted)) => {
                if shifted { self.ps2.push_kb_us(KeyCode::ShiftLeft, true); }
                self.ps2.push_kb_us(k, true);
                self.ps2.push_kb_us(k, false);
                if shifted { self.ps2.push_kb_us(KeyCode::ShiftLeft, false); }
                true
            }
            None => self.ps2.type_char(ch),
        }).count()
    }

    /// A frame, tight, with its size, and whether it is fresh: false when the
    /// board did not compose a new one within 250 ms, so it is the last one
    /// it did.
    pub fn frame(&self) -> Result<(usize, usize, Vec<u32>, bool), String> {
        let d = self.display().ok_or("no display (no graphics board)")?;
        let fresh = crate::gfx_display::wait_fresh_frame(&**d, Duration::from_millis(250));
        let mut px = Vec::new();
        let (w, h, _) = crate::gfx_display::copy_frame(&**d, &mut px).ok_or("the display has no video mode yet")?;
        Ok((w, h, px, fresh))
    }

    /// Wait until the screen has not changed for `quiet`, at most `timeout`.
    /// Returns whether it settled. Only fresh frames count: an old frame
    /// repeats whatever the guest draws.
    pub fn wait_still(&self, quiet: Duration, timeout: Duration) -> Result<bool, String> {
        let start = Instant::now();
        let mut last = None;
        let mut since = Instant::now();
        while start.elapsed() < timeout {
            let (w, h, px, fresh) = self.frame()?;
            if fresh {
                if last.as_ref() != Some(&(w, h, px.clone())) {
                    last = Some((w, h, px));
                    since = Instant::now();
                } else if since.elapsed() >= quiet {
                    return Ok(true);
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(false)
    }
}

/// The programmed rate, not a measured one: 60 Hz, or the last mode, while the board has none it
/// can decode from the guest; always 60 Hz on InfiniteReality.
fn rate(d: &dyn GfxDisplay) -> String {
    let t = d.head().timing();
    let frames = t.refresh_mhz() as f64 / 1000.0;
    let hz = match t.fields {
        1 => format!("{frames:.3} Hz"),
        n => format!("{frames:.3} frames/s, {:.3} retraces/s", frames * n as f64),
    };
    format!(" at {hz} ({}x{} total)", t.h_total, t.v_total)
}

/// blake3 of a frame: width and height as little-endian `u32`s, then each
/// pixel's red, green and blue bytes.
fn frame_hash(w: usize, h: usize, px: &[u32]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&(w as u32).to_le_bytes());
    hasher.update(&(h as u32).to_le_bytes());
    let rgb: Vec<u8> = px.iter().flat_map(|p| [*p as u8, (*p >> 8) as u8, (*p >> 16) as u8]).collect();
    hasher.update(&rgb);
    hasher.finalize().to_hex().to_string()
}

/// What a reply adds when its frame is not a fresh one.
fn stale_note(fresh: bool) -> &'static str {
    if fresh { "" } else { " (an old frame: the display composed no new one in 250 ms)" }
}

/// A hotspot is inside its glyph, give or take how far the board draws the
/// cursor from where the guest put it: a board whose cursor offset we have
/// slightly wrong shows a hotspot a few pixels outside.
fn hotspot_plausible(c: &HwCursor, (hx, hy): (i32, i32)) -> bool {
    let size = c.size as i32;
    (-8..size + 8).contains(&hx) && (-8..size + 8).contains(&hy)
}

pub use crate::disp::save_png;


fn parse_button(s: Option<&&str>) -> Result<u8, String> {
    Ok(match s.copied().unwrap_or("left") {
        "left" | "l" | "1" => BUTTON_LEFT,
        "middle" | "m" | "2" => BUTTON_MIDDLE,
        "right" | "r" | "3" => BUTTON_RIGHT,
        b => return Err(format!("unknown button '{b}' (left, middle, right)")),
    })
}

fn num<T: std::str::FromStr>(args: &[&str], i: usize, what: &str) -> Result<T, String> {
    args.get(i).ok_or(format!("missing {what}"))?.parse().map_err(|_| format!("bad {what} '{}'", args[i]))
}

const SCREEN_HELP: &str = "screen info | screen cursor | screen shot <file.png> [x y w h] | screen pix <x> <y> | screen hash | screen wait [quiet_ms] [timeout_ms] | screen list | screen <N> <verb>";
const PTR_HELP: &str = "ptr pos | ptr move <x> <y> | ptr click <x> <y> [left|middle|right] [count] | ptr down|up [button] | ptr drag <x1> <y1> <x2> <y2> [button] | ptr rel <dx> <dy> | ptr calibrate";
const KEY_HELP: &str = "key <name>[+<name>...] [down|up] | key type <text> | key names";

impl crate::traits::Device for HostInput {
    fn step(&self, _cycles: u64) {}
    fn stop(&self) {}
    fn start(&self) {}
    fn is_running(&self) -> bool { true }

    fn register_commands(&self) -> Vec<(String, String)> {
        vec![
            ("screen".into(), format!("The guest's screen, any board: {SCREEN_HELP}")),
            ("ptr".into(), format!("Pointer at screen pixels, steered by the hardware cursor: {PTR_HELP}")),
            ("key".into(), format!("Keyboard by key name (X keysym names, ctrl/alt/shift/enter/esc..., KeyA): {KEY_HELP}")),
        ]
    }

    fn execute_command(&self, cmd: &str, args: &[&str], mut w: Box<dyn Write + Send>) -> Result<(), String> {
        let sub = args.first().copied().unwrap_or("");
        let out = |w: &mut Box<dyn Write + Send>, s: String| { let _ = writeln!(w, "{s}"); };
        // With nobody watching, the size and the cursor's position are an old frame's.
        if matches!((cmd, sub), ("screen", "" | "info" | "cursor") | ("ptr", "" | "pos" | "move" | "click" | "drag" | "calibrate")) {
            if let Some(d) = &self.display {
                crate::gfx_display::wait_fresh_frame(&**d, Duration::from_millis(250));
            }
        }
        match (cmd, sub) {
            ("screen", n) if n.parse::<usize>().is_ok() => {
                let n = n.parse().unwrap_or_default();
                if n == self.screen && self.display().is_some() {
                    self.execute_command(cmd, &args[1..], w)
                } else {
                    self.for_screen(n)?.execute_command(cmd, &args[1..], w)
                }
            }
            ("screen", "list") => {
                for (n, d) in self.displays.iter().enumerate() {
                    let (sw, sh) = { let s = d.screen().lock(); (s.width, s.height) };
                    out(&mut w, format!("{n}: {sw}x{sh}{}", rate(&**d)));
                }
                if self.displays.is_empty() {
                    out(&mut w, "no screens (headless)".into());
                }
                Ok(())
            }
            ("screen", "info") | ("screen", "") => {
                let (sw, sh) = self.screen_size();
                let (seq, rate) = self.display().map(|d| (d.screen().lock().frame_seq, rate(&**d))).unwrap_or_default();
                out(&mut w, format!("screen {sw}x{sh} frame {seq}{rate}"));
                match self.cursor() {
                    Some(c) => {
                        let (hx, hy) = self.hotspot(&c);
                        out(&mut w, format!("cursor glyph at {},{} size {} hotspot {hx},{hy} -> pointer {},{}",
                            c.x, c.y, c.size, c.x + hx, c.y + hy));
                    }
                    None => out(&mut w, "cursor off".into()),
                }
                out(&mut w, format!("mouse {}, buttons held {:#x}",
                    if self.ps2.mouse_enabled() { "enabled" } else { "not enabled by the guest" }, self.buttons()));
                Ok(())
            }
            ("screen", "cursor") => {
                let c = self.cursor().ok_or("cursor off")?;
                let (hx, hy) = self.hotspot(&c);
                out(&mut w, format!("glyph at {},{} size {} shape {:016x} hotspot {hx},{hy} (tip {:?})",
                    c.x, c.y, c.size, c.shape_key(), c.tip()));
                for (y, m) in c.mask.iter().enumerate() {
                    let row: String = (0..c.size).map(|x| match (m >> x & 1 != 0, (x as i32, y as i32) == (hx, hy)) {
                        (_, true) => '@',
                        (true, _) => '#',
                        _ => '.',
                    }).collect();
                    out(&mut w, row);
                }
                Ok(())
            }
            ("screen", "shot") => {
                let path = args.get(1).ok_or("Usage: screen shot <file.png> [x y w h]")?;
                let crop = if args.len() >= 6 {
                    Some((num(args, 2, "x")?, num(args, 3, "y")?, num(args, 4, "w")?, num(args, 5, "h")?))
                } else { None };
                let (fw, fh, px, fresh) = self.frame()?;
                let (cw, ch) = save_png(path, &px, fw, fh, crop)?;
                out(&mut w, format!("saved {path} {cw}x{ch} (screen {fw}x{fh}){}", stale_note(fresh)));
                Ok(())
            }
            ("screen", "pix") => {
                let (x, y): (usize, usize) = (num(args, 1, "x")?, num(args, 2, "y")?);
                let (fw, fh, px, fresh) = self.frame()?;
                if x >= fw || y >= fh {
                    return Err(format!("{x},{y} is outside the {fw}x{fh} screen"));
                }
                let p = px[y * fw + x];
                out(&mut w, format!("{x},{y} = {:02x}{:02x}{:02x}{}", p & 0xff, (p >> 8) & 0xff, (p >> 16) & 0xff, stale_note(fresh)));
                Ok(())
            }
            ("screen", "hash") => {
                let (fw, fh, px, fresh) = self.frame()?;
                out(&mut w, format!("{} {fw}x{fh}{}", frame_hash(fw, fh, &px), stale_note(fresh)));
                Ok(())
            }
            ("screen", "wait") => {
                let quiet = args.get(1).map(|_| num::<u64>(args, 1, "quiet_ms")).transpose()?.unwrap_or(500);
                let timeout = args.get(2).map(|_| num::<u64>(args, 2, "timeout_ms")).transpose()?.unwrap_or(10_000);
                let t = Instant::now();
                let still = self.wait_still(Duration::from_millis(quiet), Duration::from_millis(timeout))?;
                out(&mut w, if still {
                    format!("still for {quiet} ms after {} ms", t.elapsed().as_millis())
                } else {
                    format!("still changing after {timeout} ms")
                });
                Ok(())
            }
            ("screen", _) => Err(format!("Usage: {SCREEN_HELP}")),

            ("ptr", "pos") | ("ptr", "") => {
                match self.pointer() {
                    Some((x, y)) => out(&mut w, format!("{x} {y}")),
                    None => out(&mut w, "cursor off".into()),
                }
                Ok(())
            }
            ("ptr", "move") => {
                let (x, y) = (num(args, 1, "x")?, num(args, 2, "y")?);
                self.move_to_exact(x, y)?;
                let (px, py) = self.pointer().unwrap_or((x, y));
                out(&mut w, format!("pointer at {px} {py}"));
                Ok(())
            }
            ("ptr", "click") => {
                let (x, y) = (num(args, 1, "x")?, num(args, 2, "y")?);
                let b = parse_button(args.get(3))?;
                let n = args.get(4).map(|_| num::<u32>(args, 4, "count")).transpose()?.unwrap_or(1);
                self.move_to_exact(x, y)?;
                self.click(b, n.clamp(1, 3));
                let (px, py) = self.pointer().unwrap_or((x, y));
                out(&mut w, format!("clicked at {px} {py}"));
                Ok(())
            }
            ("ptr", "down") | ("ptr", "up") => {
                let b = parse_button(args.get(1))?;
                let held = self.buttons();
                self.set_buttons(if sub == "down" { held | b } else { held & !b });
                out(&mut w, format!("buttons held {:#x}", self.buttons()));
                Ok(())
            }
            ("ptr", "drag") => {
                let (x1, y1, x2, y2) = (num(args, 1, "x1")?, num(args, 2, "y1")?, num(args, 3, "x2")?, num(args, 4, "y2")?);
                let b = parse_button(args.get(5))?;
                self.move_to_exact(x1, y1)?;
                let held = self.buttons();
                self.set_buttons(held | b);
                std::thread::sleep(Duration::from_millis(40));
                let r = self.move_to_exact(x2, y2);
                std::thread::sleep(Duration::from_millis(40));
                self.set_buttons(held);
                r?;
                out(&mut w, format!("dragged {x1} {y1} -> {x2} {y2}"));
                Ok(())
            }
            ("ptr", "rel") => {
                let (dx, dy) = (num(args, 1, "dx")?, num(args, 2, "dy")?);
                self.nudge(dx, dy);
                out(&mut w, format!("sent {dx} {dy}"));
                Ok(())
            }
            ("ptr", "calibrate") => {
                let (hx, hy) = self.calibrate()?;
                out(&mut w, format!("hotspot {hx},{hy}; pointer at 0 0"));
                Ok(())
            }
            ("ptr", _) => Err(format!("Usage: {PTR_HELP}")),

            ("key", "type") => {
                let text = args[1..].join(" ");
                let n = self.type_text(&text);
                out(&mut w, format!("typed {n} of {} chars", text.chars().count()));
                Ok(())
            }
            ("key", "names") => {
                out(&mut w, crate::keysym::names().collect::<Vec<_>>().join(" "));
                Ok(())
            }
            ("key", "") => Err(format!("Usage: {KEY_HELP}")),
            ("key", chord) => {
                let down = match args.get(1).copied() {
                    None => None,
                    Some("down") => Some(true),
                    Some("up") => Some(false),
                    Some(o) => return Err(format!("'{o}': down or up")),
                };
                self.chord(chord, down)?;
                out(&mut w, format!("key {chord}{}", match down { Some(true) => " down", Some(false) => " up", None => "" }));
                Ok(())
            }
            _ => Err("Command not found".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_text_keeps_us_mapping_on_every_host_keyboard_shape() {
        use crate::config::KeyboardLayout;
        use crate::traits::Device;

        for layout in KeyboardLayout::ALL {
            for set in 1..=3 {
                let ps2 = Arc::new(Ps2Controller::new(None));
                ps2.set_layout(layout);
                ps2.start();
                // Select the scan set, make/break/typematic mode, and scanning.
                for byte in [0xf0, set, 0xfa, 0xf4] { ps2.write_to(byte, false); }
                let drain = || std::iter::from_fn(|| ps2.pop_from(false)).collect::<Vec<_>>();
                drain();
                let input = HostInput::new(None, ps2.clone());
                assert_eq!(input.type_text("\\|"), 2);
                let (slash, shift, release) = match set {
                    1 => (0x2b, 0x2a, vec![0xab]),
                    2 => (0x5d, 0x12, vec![0xf0, 0x5d]),
                    _ => (0x5c, 0x12, vec![0xf0, 0x5c]),
                };
                let mut expected = vec![slash];
                expected.extend_from_slice(&release);
                expected.extend_from_slice(&[shift, slash]);
                expected.extend_from_slice(&release);
                expected.extend(if set == 1 { vec![shift | 0x80] } else { vec![0xf0, shift] });
                assert_eq!(drain(), expected, "typed text: {layout:?}, set {set}");
                input.key(KeyCode::Backslash, true);
                input.key(KeyCode::Backslash, false);
                let physical = if set == 3 && layout != KeyboardLayout::Ansi {
                    vec![0x53, 0xf0, 0x53]
                } else {
                    let mut keys = vec![slash];
                    keys.extend_from_slice(&release);
                    keys
                };
                assert_eq!(drain(), physical, "physical key: {layout:?}, set {set}");
            }
        }
    }

    #[test]
    fn tip_and_shape() {
        let mut mask = vec![0u64; 32];
        mask[2] = 0b1100;
        mask[3] = 0b1110;
        let c = HwCursor { x: 10, y: 20, size: 32, mask: mask.clone() };
        assert_eq!(c.tip(), (2, 2));
        let mut other = mask;
        other[4] = 1;
        let d = HwCursor { x: 0, y: 0, size: 32, mask: other };
        assert_ne!(c.shape_key(), d.shape_key());
    }

    /// A board that composes no new frame says nothing about whether the
    /// screen is still: the old frame repeats however the guest draws, so
    /// `screen wait` must not call that settled.
    #[test]
    fn a_screen_that_composes_no_frame_is_not_still() {
        let display: Arc<dyn GfxDisplay> = Arc::new(crate::gfx_display::testing::FakeDisplay::new(4, 2, true));
        let hi = HostInput::new(Some(display), Arc::new(Ps2Controller::new(None)));
        assert!(!hi.wait_still(Duration::from_millis(1), Duration::from_millis(600)).unwrap());
        let display: Arc<dyn GfxDisplay> = Arc::new(crate::gfx_display::testing::FakeDisplay::new(4, 2, false));
        let hi = HostInput::new(Some(display), Arc::new(Ps2Controller::new(None)));
        assert!(hi.wait_still(Duration::from_millis(1), Duration::from_secs(5)).unwrap(), "a composed, unchanging screen is still");
    }

    /// With nobody watching no frame has the size of a new video mode until one is asked for.
    #[test]
    fn screen_info_shows_a_mode_set_while_nobody_watched() {
        struct Idle { stop: crate::gfx_display::DisplayStop, renderer: Mutex<Option<Box<dyn crate::display::Renderer>>>, screen: Mutex<crate::disp::Screen> }
        impl GfxDisplay for Idle {
            fn display_stop(&self) -> &crate::gfx_display::DisplayStop { &self.stop }
            fn renderer_slot(&self) -> &Mutex<Option<Box<dyn crate::display::Renderer>>> { &self.renderer }
            fn screen(&self) -> &Mutex<crate::disp::Screen> { &self.screen }
            fn request_screenshot(&self) {}
            fn cycles(&self) -> crate::traits::CyclesPtr { crate::traits::CyclesPtr::dangling() }
            fn request_frame(&self) { let mut s = self.screen.lock(); (s.width, s.height) = (6, 3); }
        }
        #[derive(Clone, Default)]
        struct Out(Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Out {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { self.0.lock().unwrap().extend_from_slice(b); Ok(b.len()) }
            fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
        }
        use crate::traits::Device;
        let display = Idle { stop: Default::default(), renderer: Mutex::new(None), screen: Mutex::new(crate::disp::Screen::new()) };
        let hi = HostInput::new(Some(Arc::new(display)), Arc::new(Ps2Controller::new(None)));
        let out = Out::default();
        hi.execute_command("screen", &["info"], Box::new(out.clone())).unwrap();
        assert!(String::from_utf8_lossy(&out.0.lock().unwrap()).starts_with("screen 6x3 "));
    }

    /// Equal frames hash equal and one changed pixel changes the hash.
    #[test]
    fn screen_hash_follows_the_pixels() {
        struct Out(Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Out {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { self.0.lock().unwrap().extend_from_slice(b); Ok(b.len()) }
            fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
        }
        std::thread::Builder::new().stack_size(64 * 1024 * 1024).spawn(|| {
            let display = Arc::new(crate::gfx_display::testing::FakeDisplay::new(4, 2, false));
            let hi = HostInput::new(Some(display.clone() as Arc<dyn GfxDisplay>), Arc::new(Ps2Controller::new(None)));
            let hash = || {
                let buf = Arc::new(std::sync::Mutex::new(Vec::new()));
                crate::traits::Device::execute_command(&hi, "screen", &["hash"], Box::new(Out(buf.clone()))).unwrap();
                let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
                text.split_whitespace().next().unwrap().to_string()
            };
            let first = hash();
            assert_eq!(first.len(), 64);
            assert_eq!(hash(), first, "an unchanged screen hashes the same");
            display.screen().lock().rgba[crate::disp::FB_STRIDE + 1] ^= 0x01;
            assert_ne!(hash(), first, "one changed pixel changes it");
            assert_ne!(frame_hash(4, 2, &[0; 8]), frame_hash(2, 4, &[0; 8]), "the size is part of the hash");
        }).unwrap().join().unwrap();
    }

    #[test]
    fn screen_commands_take_a_screen_index() {
        use crate::traits::Device;
        #[derive(Clone, Default)]
        struct Out(Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Out {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { self.0.lock().unwrap().extend_from_slice(b); Ok(b.len()) }
            fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
        }
        let fake = |w, h| Arc::new(crate::gfx_display::testing::FakeDisplay::new(w, h, false)) as Arc<dyn GfxDisplay>;
        let hi = HostInput::with_displays(vec![fake(4, 2), fake(6, 3)], Arc::new(Ps2Controller::new(None)));
        let run = |args: &[&str]| {
            let out = Out::default();
            hi.execute_command("screen", args, Box::new(out.clone()))
                .map(|()| String::from_utf8(out.0.lock().unwrap().clone()).unwrap())
        };
        let hz76 = crate::display::VideoTiming { h_total: 1712, v_total: 1079, pixel_clock_hz: 140_250_000, vblank_lines: 55, fields: 1 };
        assert!(hi.displays[1].head().set_timing(hz76));
        assert_eq!(run(&["list"]).unwrap(), "0: 4x2 at 60.000 Hz (1688x1066 total)\n1: 6x3 at 75.923 Hz (1712x1079 total)\n");
        assert!(hi.displays[1].head().set_timing(crate::display::VideoTiming { fields: 2, ..hz76 }));
        assert!(run(&["list"]).unwrap().ends_with("1: 6x3 at 75.923 frames/s, 151.846 retraces/s (1712x1079 total)\n"));
        assert_eq!(run(&["info"]).unwrap().lines().next(), Some("screen 4x2 frame 0 at 60.000 Hz (1688x1066 total)"));
        assert!(run(&["1", "info"]).unwrap().starts_with("screen 6x3 frame "));
        assert!(run(&["1", "pix", "5", "2"]).unwrap().starts_with("5,2 = "));
        assert!(run(&["pix", "5", "2"]).unwrap_err().contains("outside the 4x2 screen"));
        assert_eq!(run(&["2", "info"]).unwrap_err(), "no screen 2: this machine has 2 (screen list)");
    }

    #[test]
    fn a_further_screen_moves_without_pinning_the_pointer() {
        let fake = || crate::gfx_display::testing::FakeDisplay::new(64, 64, false);
        let mut second = fake();
        second.cursor = Some(HwCursor { x: 10, y: 10, size: 32, mask: vec![1; 32] });
        let hi = HostInput::with_displays(vec![Arc::new(fake()), Arc::new(second)], Arc::new(Ps2Controller::new(None)));
        hi.for_screen(1).unwrap().move_to_exact(10, 10).unwrap();
    }

    #[test]
    fn the_screens_share_one_mouse() {
        let fake = || Arc::new(crate::gfx_display::testing::FakeDisplay::new(4, 2, false)) as Arc<dyn GfxDisplay>;
        let first = HostInput::with_displays(vec![fake(), fake()], Arc::new(Ps2Controller::new(None)));
        let second = first.for_screen(1).unwrap();
        first.set_buttons(BUTTON_LEFT);
        assert_eq!(second.buttons(), BUTTON_LEFT);
        let _steering = first.seek.lock();
        assert!(second.seek.try_lock().is_none(), "two screens could steer at once");
    }

    #[test]
    fn a_hotspot_learnt_on_a_further_screen_does_not_skip_the_first_screen_s_calibration() {
        let cursor = HwCursor { x: 10, y: 10, size: 32, mask: vec![1; 32] };
        let fake = || {
            let mut d = crate::gfx_display::testing::FakeDisplay::new(64, 64, false);
            d.cursor = Some(cursor.clone());
            Arc::new(d) as Arc<dyn GfxDisplay>
        };
        let first = HostInput::with_displays(vec![fake(), fake()], Arc::new(Ps2Controller::new(None)));
        first.for_screen(1).unwrap().learn(&cursor, (0, 0));
        // This cursor never moves, so a calibration that runs ends away from the corner.
        assert!(first.move_to_exact(10, 10).unwrap_err().contains("not in the corner"));
    }

    #[test]
    fn png_crop_bounds() {
        let px = vec![0u32; 4 * 3];
        assert!(save_png("/nonexistent/x.png", &px, 4, 3, Some((3, 0, 2, 1))).is_err());
    }
}
