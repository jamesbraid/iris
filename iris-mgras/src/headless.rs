//! Drive an IMPACT (MGRAS) board without a machine: the seam external shells
//! build on. See `iris-odyssey/src/headless.rs` for the shape; the public
//! surface here is the same idea — a [`BoardHandle`], a [`Config`], and the
//! guest-memory / interrupt types a shell provides — over this crate's own
//! board. The crate's headless test below is the intree user.
//!
//! ## What upstream still owes this seam
//! The board runs inside a machine, so a shell's pacing and observation are
//! not all exposed yet (see the odyssey module for the shared list): a
//! quiescence report, the scan-out mode/timing readers, a non-test window
//! setup, a display-registers writer, and the CPU compose entry. None change
//! how the board draws.

use std::sync::Arc;

use iris_base::irq::{InterruptController, IrqLine};
use iris_base::traits::BusDevice;
use iris_display::gfx_display::GraphicsBoard;
use iris_display::status::MachineStatus;

use crate::Mgras;

/// How a shell wants the board built.
pub struct Config {
    /// Which IMPACT: Solid, High, or Maximum.
    pub board: GraphicsBoard,
}

impl Default for Config {
    fn default() -> Self {
        Config { board: GraphicsBoard::HighImpact }
    }
}

/// An IMPACT board driven without a machine.
pub struct BoardHandle {
    board: Arc<Mgras>,
}

impl BoardHandle {
    /// Build a board of `config`, reaching guest memory through `guest` (its
    /// DMA's reads and writes) and raising its FIFO/general/retrace interrupts
    /// through `irq`. Either may be None.
    pub fn new(config: &Config, guest: Option<Arc<dyn BusDevice>>, irq: Option<Arc<dyn InterruptController>>) -> Result<Self, String> {
        let irqs: [IrqLine; 3] = match irq {
            Some(ctrl) => IrqLine::wired_or(IrqLine::new(ctrl, 0)),
            None => [IrqLine::unconnected(), IrqLine::unconnected(), IrqLine::unconnected()],
        };
        let board = Mgras::new(config.board, irqs, MachineStatus::detached());
        if let Some(mem) = guest {
            board.set_phys(mem);
        }
        Ok(Self { board })
    }

    /// A processor's register read of `bits` bits at `addr`: the HQ3/GE
    /// window. None is a fault; a read behind queued work answers the last
    /// committed value, as on the bus.
    pub fn read(&self, addr: u64, bits: u32) -> Option<u64> {
        self.board.do_read(addr, bits)
    }

    /// A processor's register write of `bits` bits at `addr`; the status the
    /// bus would see (`iris_base::traits::BUS_OK` and friends).
    pub fn write(&self, addr: u64, bits: u32, val: u64) -> u32 {
        self.board.do_write(addr, bits, val)
    }

    /// Whether the host-GPU failure is latched, so every access should fault.
    pub fn fault(&self) -> bool {
        self.board.gpu_failed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shell's view: build a board and read a real register, no machine.
    #[test]
    fn a_headless_board_programmes_and_answers() {
        let h = BoardHandle::new(&Config::default(), None, None).expect("a board");
        // A store the board takes, and a real HQ register read answers.
        assert_eq!(h.write(crate::hq3::host::CFIFO_HIGH_MARK as u64, 32, 0x1122_3344), iris_base::traits::BUS_OK);
        assert!(h.read(crate::hq3::host::CFIFO_HIGH_MARK as u64, 32).is_some(), "the HQ window answers");
        assert!(!h.fault(), "no fault on a quiet board");
    }
}
