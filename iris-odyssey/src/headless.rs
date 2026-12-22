//! Drive a VPro board without a machine: the seam external shells (an
//! emulator's device model, a fuzzer, a test) build on.
//!
//! The public surface is deliberately small — a [`BoardHandle`], a [`Config`],
//! and the guest-memory / interrupt types a shell provides. The board's
//! threads, FIFO and raster queues, and the display's shared state stay
//! private; a shell never names them.
//!
//! This module is the crate's own headless user too (see `tests` below), so
//! the seam stays honest.
//!
//! ## What upstream still owes this seam
//! The board today is written to run inside a machine, so a few things a
//! headless shell paces and observes are not exposed yet. Each is a small,
//! self-contained addition, listed here so the seam's shape is honest about
//! its dependencies:
//! - `DisplayShared::mode_size` / `head_timing` made reachable, so a shell
//!   can read the programmed scan-out and pace retrace.
//! - a non-`cfg(test)` scan-out setup (today only `Board::test_screen`),
//!   for a shell that wants a window without programming display modes.
//! - a public display-registers writer (today `DisplayFifo` is crate-private),
//!   so a shell can programme the scan-out LUT and modes
//! - the CPU compose entry (today the display thread owns the composed
//!   frame), so a shell can read pixels without a refresh thread.
//! None of these change how the board draws; they only report or programme
//! what the machine already owns.

use std::sync::Arc;

use iris_base::traits::BusDevice;

use crate::board::Board;
use crate::mmio::BoardLocks;
use crate::reader::ScanoutReader;

/// The crosstalk interrupt packet a board raises, as the machine's interrupt
/// fabric receives it: the destination widget, the address within it, the
/// vector, and whether the source rose or fell.
pub type PacketSender = Arc<dyn Fn(u8, u64, u8, bool) -> bool + Send + Sync>;

/// How a shell wants the board built.
pub struct Config {
    /// The product: `v12`, `v10`, `v8` or `v6`.
    pub product: &'static str,
    /// The widget number the board answers as (11 on an Octane's graphics port).
    pub slot: u32,
    /// A scan-out sized for a window, as the tests draw (1280 x 1024). Off
    /// leaves the board at power-on state, which scans nothing until the
    /// guest programmes a mode.
    pub test_screen: bool,
    /// Draw on the host GPU (the raster unit's work goes into batches on a
    /// GPU buffer). None draws on the CPU rasteriser.
    #[cfg(feature = "wgpu")]
    pub gpu: Option<iris_display::wgpu::GpuOptions>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            product: "v12",
            slot: 11,
            test_screen: false,
            #[cfg(feature = "wgpu")]
            gpu: None,
        }
    }
}

/// A board driven without a machine. Construct it, lend it guest memory and
/// an interrupt route, then feed it MMIO and drive it to idle.
pub struct BoardHandle {
    locks: BoardLocks,
    reader: ScanoutReader,
}

impl BoardHandle {
    /// Build and reset a board of `config`, reaching guest memory through
    /// `guest` (its DMA's reads and writes) and raising interrupts through
    /// `irq`. Either may be None: a board with no guest memory answers DMA
    /// with a fault, and one with no route drops its interrupt packets.
    pub fn new(config: &Config, guest: Option<Arc<dyn BusDevice>>, irq: Option<PacketSender>) -> Result<Self, String> {
        let mut board = Board::new(config.product, config.slot)?;
        board.guest = guest;
        if let Some(irq) = irq {
            board.front.lock().packets = Some(irq);
        }
        #[cfg(feature = "wgpu")]
        if let Some(opts) = &config.gpu {
            board.enable_gpu(opts)?;
        }
        #[cfg(test)]
        if config.test_screen {
            board.test_screen();
        }
        #[cfg(not(test))]
        if config.test_screen {
            // TODO(upstream): a non-test scan-out setup, the piece of
            // `Board::test_screen` a shell needs without programming modes.
            return Err("test_screen is a test helper upstream; a headless screen setup is an upstream addition".into());
        }
        board.reset();
        let mut reader = ScanoutReader::default();
        let locks = BoardLocks::new(board);
        reader.attach(&locks.shared);
        Ok(Self { locks, reader })
    }

    /// A processor's register read at `addr` (widget-relative), `size` bytes (4 is a word).
    /// None is the bus answering Busy (the access waits for queued drawing) or
    /// a latched fault; a shell that cannot retry paces with [`Self::quiesce`].
    pub fn read(&mut self, addr: u64, size: u32) -> Option<u64> {
        self.locks.bus_read(addr, size)
    }

    /// A processor's register write at `addr`, `size` bits; false is Busy or a
    /// latched fault, as [`Self::read`].
    pub fn write(&mut self, addr: u64, value: u64, size: u32) -> bool {
        self.locks.bus_write(addr, value, size)
    }

    /// Stop the board's threads at a quiet point and run `f` with them
    /// stopped, restarting them after: the composer's CPU readback and the
    /// snapshot use it so a frame or a saved state is internally consistent.
    pub fn quiesce<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce() -> R,
    {
        let _guard = self.locks.quiesce(std::time::Duration::from_millis(100))?;
        Some(f())
    }

    /// A shell's wake-up: register `f` to run each time the board's thread
    /// retires stores (queued room returns), and `g` each time it ends a slice
    /// (the first moment it can report idle). `f`/`g` may only schedule the
    /// shell's pump; they must not call back into the board.
    pub fn on_activity(&self, retire: Box<dyn Fn() + Send + Sync>, idle: Box<dyn Fn() + Send + Sync>) {
        self.locks.fifo.on_retire(retire);
        self.locks.fifo.on_idle(idle);
    }

    /// Whether the sticky host-GPU failure has been reported. (The message
    /// text itself is a test-only accessor upstream; a shell usually only
    /// needs whether to fault every call.)
    pub fn fault(&self) -> bool {
        self.locks.gpu_failed()
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shell's view: build a board, programme a scan-out, and read a
    /// register back, with no machine around it.
    #[test]
    fn a_headless_board_programmes_and_answers() {
        let mut h = BoardHandle::new(&Config { test_screen: true, ..Default::default() }, None, None).expect("a board");
        // The board answers a register read (not Busy) and takes a store.
        assert!(h.read(0x0, 4).is_some(), "a quiet board answers a register read");
        assert!(h.write(0x1004, 0, 4), "the board takes a store");
        assert!(!h.fault(), "no fault on a quiet board");
    }
}
