//! What the emulator tells the engine about a processor.

/// A processor's state at one instruction, before any exception changes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The address of the next instruction to run.
    pub pc: u64,
    /// Kernel mode: not supervisor or user.
    pub kernel: bool,
    /// Status.IE.
    pub ie: bool,
    /// Status.IM, the eight interrupt mask bits.
    pub im: u8,
    /// Cause.IP, every pending line, masked or not.
    pub pending: u8,
    pub exl: bool,
    pub erl: bool,
    /// The instruction at `pc` is a branch delay slot. No loop can be anchored there.
    pub delay_slot: bool,
    /// A CP0 watch register or a debugger watchpoint is armed.
    pub watch: bool,
}
