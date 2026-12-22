//! Drive a KONA (InfiniteReality) board without a machine: the seam external
//! shells build on. Same shape as `iris-odyssey/src/headless.rs` — a small
//! public [`BoardHandle`] and [`Config`] over this crate's board, with the
//! crate's headless test as the intree user.
//!
//! ## What upstream still owes this seam
//! As on the odyssey module: a quiescence report, the scan-out mode/timing
//! readers, a non-test window setup, a display-registers writer, and the CPU
//! compose entry. None change how the board draws.

use std::sync::Arc;

use iris_base::irq::InterruptController;
use iris_base::traits::{BusDevice, BusRead8, BusRead64, BUS_OK};
use iris_display::status::MachineStatus;

use crate::ident::KonaConfig;
use crate::Kona;

/// Where interrupt packets go when a shell does not care: counted and dropped.
struct Unconnected;

impl InterruptController for Unconnected {
    fn set_line(&self, _line: u32, _level: bool) {}
}

/// How a shell wants the board built.
pub struct Config {
    /// The pipe's configuration: product, raster-manager count, geometry and
    /// texture memory sizes.
    pub kona: KonaConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config { kona: KonaConfig { host_widget: 9, ..KonaConfig::default() } }
    }
}

/// A KONA board driven without a machine.
pub struct BoardHandle {
    board: Arc<Kona>,
}

impl BoardHandle {
    /// Build and start a board of `config`, reaching guest memory through
    /// `mem` (its DMA's reads and writes) and raising interrupts through
    /// `irq`. The flash is a fresh image; a shell that persists the NVRAM
    /// lends its own `std::fs::File` (an upstream addition to pass it here).
    pub fn new(config: &Config, mem: Arc<dyn BusDevice>, irq: Option<Arc<dyn InterruptController>>) -> Result<Self, String> {
        let irq = irq.unwrap_or_else(|| Arc::new(Unconnected));
        let board = Kona::new(config.kona, irq, mem, MachineStatus::detached(), None)?;
        crate::traits::Device::start(&*board);
        Ok(Self { board })
    }

    /// A processor's register read at `off`, `size` bytes (4 is a word). Some
    /// is the value; None is the bus answering Busy (the access waits for
    /// queued work) or a latched fault, which a shell that cannot retry paces
    /// through quiesce.
    pub fn read(&self, off: u64, size: u32) -> Option<u64> {
        let (status, data) = self.board.bus_read(off, size);
        (status == BUS_OK).then_some(data)
    }

    /// A processor's register write at `off`, `size` bytes (4 is a word);
    /// false is Busy or a latched fault, as [`Self::read`].
    pub fn write(&self, off: u64, size: u32, val: u64) -> bool {
        self.board.bus_write(off, size, val) == BUS_OK
    }

}

impl Drop for BoardHandle {
    fn drop(&mut self) {
        crate::traits::Device::stop(&*self.board);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shell's view: build a board and read its identity, no machine.
    #[test]
    fn a_headless_board_programmes_and_answers() {
        // A host the DMA reaches and the interrupts go to, as the tests'
        // Fixture builds one; a shell brings its own equivalent.
        let host = crate::tests::TestHost::new();
        let h = BoardHandle::new(&Config::default(), host.clone(), Some(host.clone())).expect("a board");
        // The widget DID is read-only (presence bit always set): a shell reads
        // it to confirm the board is up.
        let mut did = None;
        for _ in 0..50_000_000u32 {
            if let Some(v) = h.read(0x04, 4) { did = Some(v); break; }
            std::thread::yield_now();
        }
        let did = did.expect("the widget DID answers once the board settles");
        assert_ne!(did & 1, 0, "the DID presence bit is set");
    }

    /// Guest memory the DMA reaches when a test does not build a full host:
    /// reads are zero, writes are accepted.
    pub(super) struct Ram;

    impl BusDevice for Ram {
        fn read8(&self, _addr: u64) -> BusRead8 {
            BusRead8::ok(0)
        }
        fn write8(&self, _addr: u64, _val: u8) -> u32 {
            BUS_OK
        }
        fn read64(&self, _addr: u64) -> BusRead64 {
            BusRead64::ok(0)
        }
        fn write64(&self, _addr: u64, _val: u64) -> u32 {
            BUS_OK
        }
    }
}
