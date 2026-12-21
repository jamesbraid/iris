//! The back end under a front end with no thread and no machine: what a drawing test drives with
//! `Job`s, over a RAM it can look at, without iris's board or its test harness.
//!
//! The front end is the pipe's own state (`Core`) with the return page and the reason page
//! registered and context 0 current, as the board's tests set it up.

use std::sync::Arc;

use parking_lot::Mutex;

use crate::back::KonaBackend;
use crate::flash::Flash;
use crate::front::{Front, Host};
use crate::ident::KonaConfig;
use crate::job::{BackPort, Grammar, Job, Reply};
use crate::pipe::Core;
use iris_base::irq::InterruptController;
use iris_base::traits::{BusDevice, BusRead8, BusRead64, BUS_ERR, BUS_OK};

/// The page the pipe answers queries and reads on, and the page it posts reasons on.
pub const RETURN_PAGE: u64 = 0x30_0000;
pub const REASON_PAGE: u64 = 0x31_0000;
const RAM: usize = 16 << 20;

/// Guest memory, big-endian words, and an interrupt controller that takes the packets.
struct Ram(Mutex<Vec<u8>>);

impl InterruptController for Ram {
    fn set_line(&self, _line: u32, _level: bool) {}
}

impl BusDevice for Ram {
    fn read8(&self, addr: u64) -> BusRead8 {
        match self.0.lock().get(addr as usize) {
            Some(&b) => BusRead8::ok(b),
            None => BusRead8 { status: BUS_ERR, data: 0 },
        }
    }

    fn write8(&self, addr: u64, val: u8) -> u32 {
        match self.0.lock().get_mut(addr as usize) {
            Some(b) => { *b = val; BUS_OK }
            None => BUS_ERR,
        }
    }

    fn read64(&self, addr: u64) -> BusRead64 {
        match self.0.lock().get(addr as usize..addr as usize + 8) {
            Some(s) => BusRead64::ok(u64::from_be_bytes(s.try_into().unwrap())),
            None => BusRead64 { status: BUS_ERR, data: 0 },
        }
    }

    fn write64(&self, addr: u64, val: u64) -> u32 {
        match self.0.lock().get_mut(addr as usize..addr as usize + 8) {
            Some(s) => { s.copy_from_slice(&val.to_be_bytes()); BUS_OK }
            None => BUS_ERR,
        }
    }

    fn read_block(&self, addr: u64, buf: &mut [u64]) -> u32 {
        match self.0.lock().get(addr as usize..addr as usize + std::mem::size_of_val(buf)) {
            Some(s) => {
                for (slot, chunk) in buf.iter_mut().zip(s.chunks_exact(8)) {
                    *slot = u64::from_be_bytes(chunk.try_into().unwrap());
                }
                BUS_OK
            }
            None => BUS_ERR,
        }
    }

    fn write_block(&self, addr: u64, buf: &[u64]) -> u32 {
        let mut ram = self.0.lock();
        match ram.get_mut(addr as usize..addr as usize + std::mem::size_of_val(buf)) {
            Some(s) => {
                for (dst, w) in s.chunks_exact_mut(8).zip(buf) { dst.copy_from_slice(&w.to_be_bytes()); }
                BUS_OK
            }
            None => BUS_ERR,
        }
    }
}

/// A back end and the front end behind it.
pub struct Rig {
    pub back: KonaBackend,
    host: Host,
    core: Core,
    ram: Arc<Ram>,
}

impl Rig {
    /// A pipe of configuration `cfg` on the CPU.
    pub fn new(cfg: KonaConfig) -> Rig {
        Rig::on(cfg, None)
    }

    /// As `new`, drawing and composing on `gpu`.
    pub fn on(cfg: KonaConfig, gpu: Option<crate::SharedGpu>) -> Rig {
        let ram = Arc::new(Ram(Mutex::new(vec![0; RAM])));
        let host = Host::new(Front::new(&cfg), ram.clone(), ram.clone());
        let mut core = Core::new(cfg, Flash::fresh());
        core.current = Some(0);
        core.return_page = Some(RETURN_PAGE);
        core.reason_page = Some(REASON_PAGE);
        Rig { back: KonaBackend::with_gpu(cfg, gpu).expect("a back end"), host, core, ram }
    }

    /// One job through the back end.
    pub fn send(&mut self, job: Job<'_>) -> Reply {
        self.back.job(&mut BackPort { core: &mut self.core, host: &self.host }, job)
    }

    /// A command the front end framed, in `grammar`.
    pub fn command(&mut self, grammar: Grammar, selector: u32, args: &[u32]) -> Reply {
        self.send(Job::Command { grammar, selector, args, packed: 0, handled: false })
    }

    /// An X server command (the kernel's grammar).
    pub fn x(&mut self, selector: u32, args: &[u32]) -> Reply {
        self.command(Grammar::Kernel, selector, args)
    }

    /// Word `w` of the pixel at (x, y), after the drawing behind it has run.
    pub fn read(&mut self, x: u32, y: u32, w: usize) -> u32 {
        self.back.drain();
        self.back.pixels().word(x, y, w)
    }

    /// A reader of the store, as the monitor and the shell's scan-out have one.
    pub fn pixels(&self) -> crate::back::display::Pixels {
        self.back.pixels()
    }

    pub fn put(&self, addr: u64, bytes: &[u8]) {
        self.ram.0.lock()[addr as usize..addr as usize + bytes.len()].copy_from_slice(bytes);
    }

    pub fn put_words(&self, addr: u64, words: &[u32]) {
        for (i, w) in words.iter().enumerate() {
            self.put(addr + 4 * i as u64, &w.to_be_bytes());
        }
    }

    pub fn bytes(&self, addr: u64, len: usize) -> Vec<u8> {
        self.ram.0.lock()[addr as usize..addr as usize + len].to_vec()
    }

    pub fn word(&self, addr: u64) -> u32 {
        u32::from_be_bytes(self.bytes(addr, 4).try_into().unwrap())
    }

    /// The context a job runs under: None is no context current, which answers nothing.
    pub fn set_current(&mut self, slot: Option<usize>) {
        self.core.current = slot;
    }

    /// Whether the last DMA read from host memory failed.
    pub fn dma_fault(&self) -> bool {
        self.core.dma_fault
    }

    /// The pipe's map RAM entry `index`, which the host buffers a DMA names are mapped through.
    pub fn map_ram(&mut self) -> &mut [u32] {
        &mut self.core.map_ram
    }
}
