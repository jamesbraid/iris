//! CRIME's rendering engine (RE) in iris: its bus device, snapshot, annotated
//! trace, recording and monitor commands. The engine itself, which draws
//! into RAM through the window it is lent, is the `sgi-crime-re` crate.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use sgi_crime_re::ram::{RamHost, Scope};
use sgi_crime_re::{Engine, DITHER_ENABLED, TEX_ENV_TRUNC, TEX_TRUNC, TEX_WEIGHT_BITS};

use crate::dev::crime::mem::{O2Memory, RamWindow};
use crate::dev::crime::trace::{self as trc, Block, O2Trace};
use crate::snapshot::{get_field, load_u32_slice, u32_slice_to_toml};
use crate::traits::{BusDevice, BusRead32, BusRead64, Saveable, BUS_BUSY, BUS_OK};

pub use sgi_crime_re::{gl_coord, re_reg};
use re_reg::STATUS;

#[cfg(test)]
mod tests;

/// What the engine asks of iris around its RAM: the annotated trace, the
/// recording and the profiler's tracks.
struct O2Host {
    ram: Arc<O2Memory>,
    tr: Arc<O2Trace>,
    /// `re rec`: interface buffer entries as text the replay test reads.
    rec: Mutex<Option<crate::trace_writer::TraceWriter>>,
    rec_on: AtomicBool,
    pf_busy: crate::PfLevel,
    pf_full: crate::PfLevel,
    pf_level: crate::PfValue,
}

impl RamHost for O2Host {
    type Window = RamWindow;

    fn window(&self) -> Option<RamWindow> {
        Some(self.ram.window())
    }

    fn note(&self, what: std::fmt::Arguments<'_>) {
        eprintln!("crime-re: not modelled: {what}");
    }

    #[inline(always)]
    fn tapping(&self) -> bool {
        cfg!(feature = "gputrace") && (self.rec_on.load(Relaxed) || self.tr.on(trc::TRACE_RE))
    }

    fn tap(&self, off: u32, val: u64, wide: bool, regs: &dyn Fn() -> Vec<u32>) {
        if self.rec_on.load(Relaxed) {
            self.rec_entry(off, val, wide);
        }
        if self.tr.on(trc::TRACE_RE) {
            self.tr.re_entry(off, val, wide, &regs());
        }
    }

    fn busy(&self, busy: bool) {
        crate::pf_level!(self.pf_busy, crate::perfetto::events::RE_BUSY, busy);
    }

    fn ib_full(&self, full: bool) {
        crate::pf_level!(self.pf_full, crate::perfetto::events::RE_IB_FULL, full);
    }

    fn ib_level(&self, len: impl FnOnce() -> usize) {
        crate::pf_value!(self.pf_level, crate::perfetto::events::RE_IB_LEVEL, len());
    }

    #[cfg(feature = "perfetto")]
    fn scope(&self, kind: Scope, n: u64) -> Option<Box<dyn std::any::Any>> {
        let def = match kind {
            Scope::Primitive => &crate::perfetto::events::RE_PRIM,
            Scope::Transfer => &crate::perfetto::events::RE_MTE,
        };
        Some(Box::new(crate::perfetto::Scope::begin(def, n)))
    }
}

impl O2Host {
    fn rec_entry(&self, off: u32, val: u64, wide: bool) {
        if let Some(f) = self.rec.lock().unwrap().as_mut() {
            if wide {
                f.line(format_args!("w64 {off:05x} {val:016x}"));
            } else {
                f.line(format_args!("w32 {off:05x} {:08x}", val as u32));
            }
        }
    }
}

pub struct CrimeRe {
    re: Arc<Engine<O2Host>>,
    host: Arc<O2Host>,
    /// The annotated trace, shared with CRIME and GBE.
    pub tr: Arc<O2Trace>,
}

impl CrimeRe {
    pub fn new(ram: Arc<O2Memory>, tr: Arc<O2Trace>) -> Self {
        let host = Arc::new(O2Host {
            ram,
            tr: tr.clone(),
            rec: Mutex::new(None),
            rec_on: AtomicBool::new(false),
            pf_busy: crate::PfLevel::new(),
            pf_full: crate::PfLevel::new(),
            pf_level: crate::PfValue::new(),
        });
        #[cfg(feature = "crm-jit")]
        sgi_crime_re::host_simd::set_jit_isa(crate::host_simd::jit_isa);
        let re = Arc::new(Engine::new(host.clone()).expect("the O2's memory window"));
        // Test aid: the engine's thread waits this long before each MTE transfer, as if the
        // host had kept it off a processor, which opens the race a status read guards against.
        re.set_transfer_lag(std::env::var("IRIS_IP32_RE_LAG_US").ok().and_then(|v| v.parse().ok()).unwrap_or(0));
        CrimeRe { re, host, tr }
    }

    /// Draw on `threads` threads in all, the workers owning bins `bin` pixels square. Before
    /// [`Self::start`].
    pub fn set_threads(&self, threads: usize, bin: u32) {
        self.re.set_threads(threads, bin);
    }

    /// Start the engine's thread. Nothing is drawn before.
    pub fn start(&self) {
        self.re.start();
    }

    /// End the engine's thread once it has carried out what is queued.
    pub fn stop(&self) {
        self.re.stop();
    }

    /// Wait up to `limit` for the engine to finish what is queued.
    pub fn drain(&self, limit: std::time::Duration) -> bool {
        self.re.drain(limit)
    }

    /// Primitives drawn so far.
    pub fn drawn(&self) -> u64 {
        self.re.drawn()
    }

    /// What the guest asked for that is not modelled, with counts (`re notes`).
    pub fn unhandled(&self) -> BTreeMap<String, u64> {
        self.re.unhandled()
    }

    fn read_reg(&self, off: u32) -> Option<u32> {
        let v = self.re.read_reg(off);
        if self.tr.on(trc::TRACE_CPU) {
            if let Some(v) = v {
                self.tr.access(Block::Cpu, false, 32, off & !3, v as u64, off & !7 == STATUS, false);
            }
        }
        v
    }

    /// `re rec FILE`: stream the engine's writes in the form RE_REPLAY reads,
    /// starting with every register as it stands so a replay begins from the
    /// same state. What the CPU keeps in memory (textures, pixmaps) is not in
    /// it: RE_REPLAY_PRELOAD and `o2 peek` are for that.
    fn start_rec(&self, path: &str) -> Result<(), String> {
        if !cfg!(feature = "gputrace") {
            return Err("re rec needs a build with the gputrace feature (on with developer)".into());
        }
        let mut f = crate::trace_writer::TraceWriter::create(path).map_err(|e| format!("re rec {path}: {e}"))?;
        self.re.drain(std::time::Duration::from_secs(1));
        for (i, &v) in self.re.regs_snapshot().iter().enumerate() {
            if v != 0 {
                f.line(format_args!("w32 {:05x} {v:08x}", i * 4));
            }
        }
        *self.host.rec.lock().unwrap() = Some(f);
        self.host.rec_on.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    fn stop_rec(&self) -> Option<String> {
        self.host.rec_on.store(false, std::sync::atomic::Ordering::SeqCst);
        let f = self.host.rec.lock().unwrap().take()?;
        let path = f.path.clone();
        Some(match f.finish() {
            Ok(bytes) => format!("{path} ({bytes} bytes)"),
            Err(e) => format!("{path}: write failed: {e}"),
        })
    }

    #[cfg(test)]
    fn wait_idle(&self) {
        self.re.wait_idle();
    }
}

impl BusDevice for CrimeRe {
    fn read32(&self, addr: u64) -> BusRead32 {
        self.read_reg((addr as u32) & 0x7ffc).map_or(BusRead32::busy(), BusRead32::ok)
    }
    fn read64(&self, addr: u64) -> BusRead64 {
        let a = (addr as u32) & 0x7ff8;
        if a == STATUS {
            return self.read_reg(STATUS).map_or(BusRead64::busy(), |v| BusRead64::ok(v as u64));
        }
        match (self.read_reg(a), self.read_reg(a + 4)) {
            (Some(hi), Some(lo)) => BusRead64::ok((hi as u64) << 32 | lo as u64),
            _ => BusRead64::busy(),
        }
    }
    fn write32(&self, addr: u64, val: u32) -> u32 {
        if self.re.write((addr as u32) & 0x7ffc, val as u64, 32) { BUS_OK } else { BUS_BUSY }
    }
    fn write64(&self, addr: u64, val: u64) -> u32 {
        if self.re.write((addr as u32) & 0x7ff8, val, 64) { BUS_OK } else { BUS_BUSY }
    }
}

/// The engine's registers, once what is queued has been drawn: the interface
/// buffer is empty in every snapshot, so a load only sets registers.
impl Saveable for CrimeRe {
    fn save_state(&self) -> toml::Value {
        if !self.re.drain(std::time::Duration::from_secs(2)) {
            eprintln!("crime-re: saving with {} writes still queued; they are lost", self.re.ib_len());
        }
        let mut t = toml::map::Map::new();
        t.insert("regs".into(), u32_slice_to_toml(&self.re.regs_snapshot()));
        toml::Value::Table(t)
    }

    fn load_state(&self, v: &toml::Value) -> Result<(), String> {
        if !self.re.drain(std::time::Duration::from_secs(2)) {
            return Err("crime-re: the engine is still busy".into());
        }
        if let Some(r) = get_field(v, "regs") {
            let mut regs = self.re.regs_snapshot();
            load_u32_slice(r, &mut regs);
            self.re.import_regs(&regs);
        }
        Ok(())
    }
}

impl crate::traits::Device for CrimeRe {
    fn step(&self, _cycles: u64) {}
    fn stop(&self) {}
    fn start(&self) {}
    fn is_running(&self) -> bool { true }

    fn register_commands(&self) -> Vec<(String, String)> {
        vec![("re".to_string(), "CRIME rendering engine: re status | re notes | re regs <offset> [count] | re dither [on|off] | re texbits [1-16] [frac|trunc|level] | re texenv [round|trunc] | re jit [on|off|sync] | re trace <file> [re,cpu,gbe,crime,irq|all] | re trace off|flush | re rec <file>|off".to_string())]
    }

    fn execute_command(&self, cmd: &str, args: &[&str], mut w: Box<dyn std::io::Write + Send>) -> Result<(), String> {
        use std::io::Write;
        use std::sync::atomic::Ordering::Relaxed;
        if cmd != "re" {
            return Err("Command not found".to_string());
        }
        match args.first().copied().unwrap_or("status") {
            "status" => {
                writeln!(w, "CRIME RE: {} primitives drawn, {}, {} of {} interface buffer entries",
                    self.re.drawn(),
                    if self.re.is_idle() { "idle" } else { "busy" },
                    self.re.ib_len(), Engine::<O2Host>::IB_DEPTH - 1).ok();
                writeln!(w, "render-state versions: {} started", self.re.state_versions()).ok();
                match self.re.pool_info() {
                    Some((workers, bin)) => writeln!(w, "drawing on {} threads: this one and {} workers on {}-pixel bins", workers + 1, workers, bin).ok(),
                    None => writeln!(w, "drawing on this thread alone").ok(),
                };
            }
            "notes" => {
                for (what, n) in self.unhandled() {
                    writeln!(w, "  {n:8}  {what}").ok();
                }
            }
            "regs" => {
                let num = |a: Option<&&str>, d: u32| a.map_or(Ok(d), |t| {
                    let t = t.trim_start_matches("0x");
                    u32::from_str_radix(t, 16).map_err(|_| "Usage: re regs <offset> [count] (hex)".to_string())
                });
                let off = num(args.get(1), 0)? & 0x7ff8;
                let n = num(args.get(2), 1)?.min(0x800);
                let r = self.re.regs_snapshot();
                for i in 0..n {
                    let o = off + 8 * i;
                    if o as usize + 8 > r.len() * 4 {
                        break;
                    }
                    writeln!(w, "{o:04x}  {:08x} {:08x}", r[(o / 4) as usize], r[(o / 4 + 1) as usize]).ok();
                }
            }
            "trace" => return self.tr.command(&args[1..], &mut w),
            "dither" => {
                match args.get(1).copied() {
                    Some("on") => DITHER_ENABLED.store(true, Relaxed),
                    Some("off") => DITHER_ENABLED.store(false, Relaxed),
                    None => {}
                    _ => return Err("Usage: re dither [on|off]".to_string()),
                }
                writeln!(w, "dithering {}", if DITHER_ENABLED.load(Relaxed) { "on" } else { "off" }).ok();
            }
            "texbits" => {
                match args.get(1).map(|a| a.parse::<u32>()) {
                    Some(Ok(n)) if (1..=16).contains(&n) => TEX_WEIGHT_BITS.store(n, Relaxed),
                    None => {}
                    _ => return Err("Usage: re texbits [1-16] [frac|trunc]".to_string()),
                }
                match args.get(2).copied() {
                    Some("frac") => TEX_TRUNC.store(0, Relaxed),
                    Some("trunc") => TEX_TRUNC.store(1, Relaxed),
                    Some("level") => TEX_TRUNC.store(2, Relaxed),
                    None => {}
                    _ => return Err("Usage: re texbits [1-16] [frac|trunc|level]".to_string()),
                }
                let cut = ["with their fraction", "cut to 8 bits", "cut to 8 bits at each level"][TEX_TRUNC.load(Relaxed).min(2) as usize];
                writeln!(w, "bilinear weights {} bits, filtered texels {cut}", TEX_WEIGHT_BITS.load(Relaxed)).ok();
            }
            "jit" => {
                {
                    match args.get(1).copied() {
                        Some("keys") => {
                            let path = args.get(2).ok_or("Usage: re jit keys <file>")?;
                            // Merged with the keys already there.
                            let mut keys: std::collections::BTreeSet<String> = std::fs::read_to_string(path).unwrap_or_default().lines().map(str::to_string).collect();
                            let before = keys.len();
                            keys.extend(sgi_crime_re::jit_store().keys());
                            let body: String = keys.iter().map(|k| format!("{k}\n")).collect();
                            std::fs::write(path, body).map_err(|e| format!("{path}: {e}"))?;
                            writeln!(w, "{} keys in {path} ({} new)", keys.len(), keys.len() - before).ok();
                            return Ok(());
                        }
                        Some("on") | Some("async") => sgi_crime_re::jit_set_mode(sgi_crime_re::MODE_ASYNC),
                        Some("off") => sgi_crime_re::jit_set_mode(sgi_crime_re::MODE_OFF),
                        Some("sync") => sgi_crime_re::jit_set_mode(sgi_crime_re::MODE_SYNC),
                        None => {}
                        _ => return Err("Usage: re jit [on|off|sync] | re jit keys <file>".to_string()),
                    }
                    writeln!(w, "{}", sgi_crime_re::jit_report()).ok();
                }
            }
            "texenv" => {
                match args.get(1).copied() {
                    Some("round") => TEX_ENV_TRUNC.store(false, Relaxed),
                    Some("trunc") => TEX_ENV_TRUNC.store(true, Relaxed),
                    None => {}
                    _ => return Err("Usage: re texenv [round|trunc]".to_string()),
                }
                writeln!(w, "texture env divides {}", if TEX_ENV_TRUNC.load(Relaxed) { "truncated" } else { "to nearest" }).ok();
            }
            "rec" => match args.get(1).copied() {
                Some("off") | None => {
                    match self.stop_rec() {
                        Some(s) => writeln!(w, "recording stopped: {s}").ok(),
                        None => writeln!(w, "no recording running").ok(),
                    };
                }
                Some(path) => {
                    self.start_rec(path)?;
                    writeln!(w, "recording to {path}").ok();
                }
            },
            _ => return Err("Usage: re status | notes | regs <offset> [count] | dither [on|off] | trace <file> [re,cpu,gbe,crime,irq|all] | trace off|flush | rec <file>|off | jit [on|off|sync] | jit keys <file>".to_string()),
        }
        Ok(())
    }
}
