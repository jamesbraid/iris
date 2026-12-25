//! The built-in VNC (RFB 3.8) server, with an optional password ([`auth`]).
//!
//! It serves whatever the board composes, for every board, and knows nothing
//! about drawing: a grabber thread copies the composed frame (`screen.rgba`)
//! when its sequence number moves, compares it with the last one in 64x64
//! tiles, and stamps each changed tile with the frame's generation. Each
//! viewer remembers the generation it last saw and is sent the tiles newer
//! than that, so a slow viewer skips frames instead of queueing them.
//!
//! Input goes to the guest's PS/2 keyboard and mouse through
//! [`HostInput`]: absolute pointer positions are steered onto the hardware
//! cursor. A window, the monitor and VNC viewers can all type at once.
//!
//! Threads: one accept thread, one grabber, one pointer driver, and two per
//! viewer (reading its messages; sending its updates). All std::net.

pub mod auth;
pub mod encode;
mod session;

use std::collections::VecDeque;
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use crate::gfx_display::GfxDisplay;
use crate::hostinput::{HostInput, MoveResult};

/// In place of x in the pointer queue: release every button, without moving.
const RELEASE: i32 = i32::MIN;
/// Tile side for damage tracking.
pub const TILE: usize = 64;
/// Viewers served at once.
const MAX_CLIENTS: usize = 8;

/// The last frame and which of its tiles changed when.
#[derive(Clone)]
pub struct Frame {
    pub w: usize,
    pub h: usize,
    pub px: Arc<Vec<u32>>,
    /// Per tile (row-major, `tiles_x` a row), the generation it last changed in.
    pub tile_gen: Arc<Vec<u64>>,
    pub tiles_x: usize,
    /// Generation of this frame; bumped when any tile changes.
    pub gen: u64,
    /// Bumped when the size changes.
    pub size_gen: u64,
}

pub(crate) struct Shared {
    pub input: Arc<HostInput>,
    display: Arc<dyn GfxDisplay>,
    pub frame: Mutex<Frame>,
    /// Signalled on a new frame, and by viewers' readers when they want
    /// their sender to look again.
    pub changed: Condvar,
    pub clients: AtomicUsize,
    pub stop: AtomicBool,
    max_fps: u32,
    pub pointer: PointerDriver,
    pub name: String,
    /// Viewers must answer this password's challenge; none means no check.
    password: Option<auth::Password>,
}

pub struct VncServer {
    shared: Arc<Shared>,
    addr: SocketAddr,
    /// The listener's entry in `ports`.
    _port: crate::ports::PortGuard,
}

impl VncServer {
    /// Bind `listen` and start serving `input`'s display.
    pub fn start(input: Arc<HostInput>, listen: &str, max_fps: Option<u32>, name: &str) -> Result<VncServer, String> {
        Self::start_with_password(input, listen, max_fps, name, None)
    }

    /// As [`start`](Self::start), asking each viewer for `password` when given
    /// (see [`auth::load_password`]).
    pub fn start_with_password(
        input: Arc<HostInput>, listen: &str, max_fps: Option<u32>, name: &str, password: Option<auth::Password>,
    ) -> Result<VncServer, String> {
        let display = input.display().cloned()
            .ok_or("VNC needs a display: this machine runs without one (no graphics board)")?;
        let listen = if listen.parse::<u16>().is_ok() { format!("127.0.0.1:{listen}") } else { listen.to_string() };
        let listener = TcpListener::bind(&listen).map_err(|e| format!("VNC: bind {listen}: {e}"))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        if password.is_none() && !addr.ip().is_loopback() {
            eprintln!("iris: WARNING: the VNC server on {addr} has no password: anyone who can reach it controls the guest");
        }
        let shared = Arc::new(Shared {
            input: input.clone(),
            display,
            frame: Mutex::new(Frame {
                w: 0, h: 0, px: Arc::new(Vec::new()), tile_gen: Arc::new(Vec::new()),
                tiles_x: 0, gen: 0, size_gen: 0,
            }),
            changed: Condvar::new(),
            clients: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            max_fps: max_fps.unwrap_or(30).clamp(1, 120),
            pointer: PointerDriver::new(),
            name: name.to_string(),
            password,
        });
        {
            let s = shared.clone();
            std::thread::Builder::new().name("VNC-Grab".into()).spawn(move || grab_loop(&s)).unwrap();
        }
        {
            let s = shared.clone();
            std::thread::Builder::new().name("VNC-Pointer".into()).spawn(move || s.pointer.run(&s.input, &s.stop)).unwrap();
        }
        {
            let s = shared.clone();
            std::thread::Builder::new().name("VNC-Accept".into()).spawn(move || {
                for conn in listener.incoming() {
                    if s.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(stream) = conn else { continue };
                    if s.clients.load(Ordering::Relaxed) >= MAX_CLIENTS {
                        drop(stream);
                        continue;
                    }
                    let s = s.clone();
                    let _ = std::thread::Builder::new().name("VNC-Client".into()).spawn(move || {
                        let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
                        s.clients.fetch_add(1, Ordering::SeqCst);
                        s.changed.notify_all();
                        let r = session::serve(&s, stream);
                        s.clients.fetch_sub(1, Ordering::SeqCst);
                        if let Err(e) = r {
                            eprintln!("iris: VNC {peer}: {e}");
                        }
                    });
                }
            }).unwrap();
        }
        eprintln!("iris: VNC server on {addr}");
        Ok(VncServer { shared, addr, _port: crate::ports::register("tcp", addr, "VNC") })
    }

    /// One server per screen: screen N listens N ports above `listen`. Only the
    /// first is required; a later screen whose port is taken is skipped with a warning.
    pub fn start_screens(
        input: &Arc<HostInput>, listen: &str, max_fps: Option<u32>, name: &str, password: Option<auth::Password>,
    ) -> Result<Vec<VncServer>, String> {
        let mut servers = vec![Self::start_with_password(input.clone(), listen, max_fps, name, password.clone())?];
        for n in 1..input.screen_count() {
            let server = listen_for_screen(listen, n).and_then(|listen| {
                Self::start_with_password(Arc::new(input.for_screen(n)?), &listen, max_fps, &format!("{name} screen {n}"), password.clone())
            });
            match server {
                Ok(s) => servers.push(s),
                Err(e) => eprintln!("iris: screen {n} has no VNC server: {e}"),
            }
        }
        Ok(servers)
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn clients(&self) -> usize {
        self.shared.clients.load(Ordering::Relaxed)
    }
}

/// `listen` (a port, or `host:port`) with `n` added to its port. Port 0 stays 0.
fn listen_for_screen(listen: &str, n: usize) -> Result<String, String> {
    let (host, port) = listen.rsplit_once(':').map_or((None, listen), |(h, p)| (Some(h), p));
    let base: u16 = port.parse().map_err(|_| format!("VNC: bad port in '{listen}'"))?;
    let port = match base {
        0 => 0,
        b => u16::try_from(n).ok().and_then(|n| b.checked_add(n))
            .ok_or_else(|| format!("VNC: port {b} + screen {n} is past 65535"))?,
    };
    Ok(host.map_or_else(|| port.to_string(), |h| format!("{h}:{port}")))
}

impl Drop for VncServer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.changed.notify_all();
        let _ = std::net::TcpStream::connect(self.addr); // wake accept()
    }
}

/// Follow the composed frame while anyone watches.
fn grab_loop(s: &Shared) {
    let period = Duration::from_micros(1_000_000 / s.max_fps as u64);
    let mut capturing = false;
    let mut last_seq = None;
    let mut cur = Vec::new();
    while !s.stop.load(Ordering::Relaxed) {
        let start = Instant::now();
        let watching = s.clients.load(Ordering::Relaxed) > 0;
        if watching != capturing {
            s.display.set_capture(watching);
            capturing = watching;
            last_seq = None;
        }
        if !watching {
            // Sleep until a viewer connects (or a poll period passes).
            let mut f = s.frame.lock();
            s.changed.wait_for(&mut f, Duration::from_millis(200));
            continue;
        }
        let seq = s.display.screen().lock().frame_seq;
        if last_seq != Some(seq) {
            if let Some((w, h, seq)) = crate::gfx_display::copy_frame(&*s.display, &mut cur) {
                last_seq = Some(seq);
                publish(s, w, h, &mut cur);
            }
        }
        let spent = start.elapsed();
        if spent < period {
            std::thread::sleep(period - spent);
        }
    }
    if capturing {
        s.display.set_capture(false);
    }
}

/// Compare `cur` with the published frame and publish it if anything moved.
/// `cur` comes back holding a spare buffer.
fn publish(s: &Shared, w: usize, h: usize, cur: &mut Vec<u32>) {
    let old = s.frame.lock().clone();
    let tiles_x = w.div_ceil(TILE);
    let tiles_y = h.div_ceil(TILE);
    let resized = (old.w, old.h) != (w, h);
    let mut dirty = vec![resized; tiles_x * tiles_y];
    if !resized {
        let prev = &old.px;
        for ty in 0..tiles_y {
            let row_tiles = &mut dirty[ty * tiles_x..(ty + 1) * tiles_x];
            for y in ty * TILE..(ty * TILE + TILE).min(h) {
                let (a, b) = (&cur[y * w..(y + 1) * w], &prev[y * w..(y + 1) * w]);
                if a == b {
                    continue;
                }
                for (tx, d) in row_tiles.iter_mut().enumerate() {
                    if !*d {
                        let x0 = tx * TILE;
                        let x1 = (x0 + TILE).min(w);
                        *d = a[x0..x1] != b[x0..x1];
                    }
                }
            }
        }
        if !dirty.iter().any(|&d| d) {
            return;
        }
    }
    let gen = old.gen + 1;
    let tile_gen: Vec<u64> = if resized {
        vec![gen; tiles_x * tiles_y]
    } else {
        old.tile_gen.iter().zip(&dirty).map(|(&g, &d)| if d { gen } else { g }).collect()
    };
    let px = Arc::new(std::mem::take(cur));
    {
        let mut f = s.frame.lock();
        *f = Frame {
            w, h, px, tile_gen: Arc::new(tile_gen), tiles_x, gen,
            size_gen: old.size_gen + resized as u64,
        };
    }
    // Reuse the frame before last when no viewer still holds it.
    if let Ok(v) = Arc::try_unwrap(old.px) {
        *cur = v;
    }
    s.changed.notify_all();
}

/// Turns viewers' pointer events into steered moves and button changes, in
/// order, on one thread: a click is sent once the pointer is where the
/// viewer clicked.
pub(crate) struct PointerDriver {
    queue: Mutex<VecDeque<(i32, i32, u8)>>,
    ready: Condvar,
}

impl PointerDriver {
    fn new() -> Self {
        Self { queue: Mutex::new(VecDeque::new()), ready: Condvar::new() }
    }

    /// A viewer's pointer event: position and PS/2 buttons.
    pub fn push(&self, x: i32, y: i32, buttons: u8) {
        let mut q = self.queue.lock();
        // Moves with no button change only matter as the latest target.
        if let Some(last) = q.back_mut() {
            if last.2 == buttons && q.len() > 1 && q[q.len() - 2].2 == buttons {
                *q.back_mut().unwrap() = (x, y, buttons);
                drop(q);
                self.ready.notify_one();
                return;
            }
        }
        if q.len() < 1024 {
            q.push_back((x, y, buttons));
        }
        drop(q);
        self.ready.notify_one();
    }

    /// A viewer left holding buttons: release them after the presses it has queued.
    fn release(&self) {
        self.queue.lock().push_back((RELEASE, 0, 0));
        self.ready.notify_one();
    }

    fn run(&self, input: &HostInput, stop: &AtomicBool) {
        // Where the viewer last put the pointer: for moving by difference
        // when there is no cursor to steer by.
        let mut last: Option<(i32, i32)> = None;
        while !stop.load(Ordering::Relaxed) {
            let (x, y, buttons) = {
                let mut q = self.queue.lock();
                if q.is_empty() {
                    self.ready.wait_for(&mut q, Duration::from_millis(200));
                }
                match q.pop_front() {
                    Some(e) => e,
                    None => continue,
                }
            };
            if x == RELEASE {
                input.set_buttons(0);
                continue;
            }
            let held = input.buttons();
            // Take newer moves with the same buttons as the new target; not
            // while a press or release waits for this move to arrive.
            let mut target = (x, y);
            let mut retarget = || {
                let mut q = self.queue.lock();
                match q.front() {
                    Some(&(nx, ny, b)) if b == buttons && buttons == held && nx != RELEASE => {
                        q.pop_front();
                        target = (nx, ny);
                        Some((nx, ny))
                    }
                    _ => None,
                }
            };
            let steered = input.move_to(x, y, Duration::from_millis(400), &mut retarget);
            let target = target;
            match steered {
                Ok(MoveResult::Reached) | Ok(MoveResult::Short(..)) => {}
                Err(_) => {
                    // No cursor to steer by (the X server is not up, or a
                    // program hid it): move by the viewer's difference.
                    if let Some((lx, ly)) = last {
                        input.nudge(target.0 - lx, target.1 - ly);
                    }
                }
            }
            last = Some(target);
            // Again: the move may have waited long for another screen's, and buttons may have been released since.
            let held = input.buttons();
            // On a further screen a failed move leaves the pointer on another one: release, but do not press there.
            let send = if steered.is_err() && input.is_further_screen() { buttons & held } else { buttons };
            if send != held {
                input.set_buttons(send);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hostinput::{BUTTON_LEFT, BUTTON_RIGHT};
    use std::io::{Read, Write};

    #[test]
    fn a_click_on_a_screen_without_the_cursor_presses_nothing() {
        let fake = || Arc::new(crate::gfx_display::testing::FakeDisplay::new(4, 2, false)) as Arc<dyn GfxDisplay>;
        let ps2 = Arc::new(crate::dev::ps2::Ps2Controller::new(None));
        let input = HostInput::with_displays(vec![fake(), fake()], ps2).for_screen(1).unwrap();
        let viewer_sends = |buttons| {
            let (driver, stop) = (PointerDriver::new(), AtomicBool::new(false));
            driver.push(1, 1, buttons);
            std::thread::scope(|s| {
                s.spawn(|| driver.run(&input, &stop));
                while !driver.queue.lock().is_empty() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                stop.store(true, Ordering::SeqCst);
            });
        };
        viewer_sends(BUTTON_LEFT);
        assert_eq!(input.buttons(), 0, "pressed on the other screen");
        // Everything released while the move waits for its cursor: nothing comes back.
        input.set_buttons(BUTTON_LEFT | BUTTON_RIGHT);
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                input.set_buttons(0);
            });
            viewer_sends(BUTTON_LEFT);
        });
        assert_eq!(input.buttons(), 0, "a button released during the move was pressed again");
        input.set_buttons(BUTTON_LEFT);
        viewer_sends(0);
        assert_eq!(input.buttons(), 0, "a release must still go through");
    }

    #[test]
    fn screen_n_listens_n_ports_above_the_first() {
        assert_eq!(listen_for_screen("5900", 1).unwrap(), "5901");
        assert_eq!(listen_for_screen("[::1]:5900", 1).unwrap(), "[::1]:5901");
        assert_eq!(listen_for_screen("127.0.0.1:0", 1).unwrap(), "127.0.0.1:0", "port 0 takes any free port");
        assert!(listen_for_screen("127.0.0.1:65535", 1).is_err());
    }

    #[test]
    fn a_viewer_that_leaves_during_a_press_does_not_leave_the_button_down() {
        let display = Arc::new(crate::gfx_display::testing::FakeDisplay::new(4, 2, false));
        let ps2 = Arc::new(crate::dev::ps2::Ps2Controller::new(None));
        let input = Arc::new(HostInput::new(Some(display), ps2));
        let server = VncServer::start(input.clone(), "127.0.0.1:0", None, "t").unwrap();
        let mut viewer = std::net::TcpStream::connect(server.addr()).unwrap();
        viewer.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut read = [0u8; 25]; // version, security types, result, ServerInit and the name
        viewer.read_exact(&mut read[..12]).unwrap();
        viewer.write_all(b"RFB 003.008\n").unwrap();
        viewer.read_exact(&mut read[..2]).unwrap();
        viewer.write_all(&[1]).unwrap();
        viewer.read_exact(&mut read[..4]).unwrap();
        viewer.write_all(&[1]).unwrap();
        viewer.read_exact(&mut read).unwrap();
        // Press at 1,1 and leave while the press still waits for its move.
        viewer.write_all(&[5, 1, 0, 1, 0, 1]).unwrap();
        drop(viewer);
        // With no cursor, each queued event takes under half a second.
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(input.buttons(), 0);
    }
}
