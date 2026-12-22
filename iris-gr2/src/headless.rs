//! Drive a GR2 (Express) board without a machine: the seam external shells
//! build on. Same shape as `iris-odyssey/src/headless.rs` — a small public
//! [`BoardHandle`] and [`Config`] over this crate's board, with the crate's
//! headless test as the intree user. GR2 is a command/2D board with its own
//! memory, so the seam lends it no guest memory.
//!
//! ## What upstream still owes this seam
//! As on the odyssey module: a quiescence report, the scan-out mode/timing
//! readers, a non-test window setup, a display-registers writer, and the CPU
//! compose entry. None change how the board draws.

use std::sync::Arc;

use iris_base::traits::{BusDevice, BUS_BUSY, BUS_OK};
use iris_display::status::MachineStatus;

use crate::{Gr2, Gr2Variant, GR2_BASE};

/// How a shell wants the board built.
pub struct Config {
    /// Which GR2: XZ (2 GE7), Elan (4), or Extreme (8).
    pub variant: Gr2Variant,
}

impl Default for Config {
    fn default() -> Self {
        Config { variant: Gr2Variant::Xz }
    }
}

/// A GR2 board driven without a machine.
pub struct BoardHandle {
    board: Arc<Gr2>,
}

impl BoardHandle {
    /// Build, reset, and start a board of `config` (its HQ2 and RE3 threads
    /// run from here, as the machine's `start` would arrange).
    pub fn new(config: &Config) -> Result<Self, String> {
        let board = Gr2::new(config.variant, MachineStatus::detached());
        crate::traits::Device::start(&*board);
        Ok(Self { board })
    }

    /// A processor's register read at `off` (the GR2 register window): None
    /// while the bus answers Busy (the store or draw waits), as the CPU's
    /// retry does.
    pub fn read(&self, off: u32) -> Option<u32> {
        let r = self.board.read32(GR2_BASE + off as u64);
        (r.status != BUS_BUSY).then_some(r.data)
    }

    /// A processor's register write at `off`; false while the bus answers
    /// Busy, as [`Self::read`].
    pub fn write(&self, off: u32, val: u32) -> bool {
        self.board.write32(GR2_BASE + off as u64, val) == BUS_OK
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

    /// A shell's view: build a board, programme a VC1 register, read it back.
    #[test]
    fn a_headless_board_programmes_and_answers() {
        let h = BoardHandle::new(&Config::default()).expect("a board");
        // The VC1 revision register: a store the board takes, then readback.
        assert!(h.write(0x60000 + 0x191 * 4, 0x0000_6201), "the board takes a VC1 store");
        assert_eq!(h.read(0x60000 + 0x191 * 4), Some(0x0000_6201));
    }
}
