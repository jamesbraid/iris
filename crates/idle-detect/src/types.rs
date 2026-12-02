//! What the emulator tells the engine about a processor, and why a proof refuses.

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
    /// Cause.IP, the raw pending lines. One that `im` also has is deliverable and refuses a park;
    /// a masked one cannot be taken, and the loop cannot unmask it (it has no CP0 access).
    pub pending: u8,
    pub exl: bool,
    pub erl: bool,
    /// The instruction at `pc` is a branch delay slot. No loop can be anchored there.
    pub delay_slot: bool,
    /// A CP0 watch register or a debugger watchpoint is armed.
    pub watch: bool,
    /// The whole Status register as `mfc0` returns it. It must agree with `ie`, `im`, `exl`
    /// and `erl`, or a pass that reads or writes Status is refused.
    pub status: u32,
}

/// The registers a pass depends on at the anchor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Regs {
    pub gpr: [u64; 32],
    pub hi: u64,
    pub lo: u64,
}

/// What a translated address is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessKind {
    Fetch,
    Load,
    Store,
}

macro_rules! reasons {
    ($($(#[$m:meta])* $v:ident $n:literal,)*) => {
        /// Why a proof refused.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u8)]
        pub enum Reason {
            $($(#[$m])* $v,)*
        }

        impl Reason {
            #[cfg(any(test, feature = "ffi"))]
            pub(crate) const ALL: &'static [Reason] = &[$(Reason::$v,)*];

            /// The name with a NUL at the end, for the C interface.
            pub(crate) fn name_nul(self) -> &'static str {
                match self {
                    $(Reason::$v => concat!($n, "\0"),)*
                }
            }

            pub fn name(self) -> &'static str {
                let s = self.name_nul();
                &s[..s.len() - 1]
            }
        }
    };
}

reasons! {
    /// The processor is not in kernel mode.
    UserMode "user-mode",
    /// Status.IE is clear.
    IeOff "ie-off",
    /// Status.IM is zero, so no interrupt could end the wait.
    MaskZero "mask-zero",
    /// A deliverable line is pending: Cause.IP and Status.IM share a bit.
    Pending "pending",
    /// EXL or ERL is set.
    ExceptionLevel "exception-level",
    /// The anchor is a branch delay slot.
    DelaySlot "delay-slot",
    /// A watch register or watchpoint is armed.
    Watch "watch",
    /// The machine's policy said no.
    Denied "denied",
    /// The processor would take an exception on the access (TLB miss, clean page).
    Fault "fault",
    /// An uncached access.
    Uncached "uncached",
    /// A device, ROM, staged or otherwise not plain RAM.
    Device "device",
    /// k0 or k1 read before written.
    K0K1 "k0k1",
    Cp0Read "cp0-read",
    Cp0Write "cp0-write",
    Tlb "tlb",
    Eret "eret",
    Wait "wait",
    /// SYSCALL, BREAK or a taken conditional trap.
    Trap "trap",
    /// Overflow, divide by zero, or the most negative value divided by -1.
    ExceptionArithmetic "exception-arithmetic",
    /// A misaligned address, or a pc that is not a multiple of 4.
    ExceptionAddress "exception-address",
    Fp "fp",
    /// LWL, LWR and the other unaligned halves.
    Unaligned "unaligned",
    /// An LL or LLD that opens a link while one is open, or leaves one open at the end of
    /// the pass.
    LoadLinked "load-linked",
    /// An SC or SCD whose address and size are not those of the LL before it, or with a
    /// load, store or other LL or SC in between.
    StoreConditional "store-conditional",
    CacheInstruction "cache-instruction",
    /// An opcode the interpreter does not know, or a form the manual leaves undefined: a
    /// branch or jump in a delay slot, JALR with rd == rs, a branch-and-link on r31.
    UnknownInsn "unknown-insn",
    /// The pass did not come back to the anchor in the instruction budget.
    NoRepeat "no-repeat",
    /// A register the pass read first came back different.
    RegsDiffer "regs-differ",
    /// A store left a byte changed at the end of the pass, or changed a byte outside the
    /// stack window.
    NotIdempotent "not-idempotent",
    /// The pass touched more words than a park can list.
    OverCapacity "over-capacity",
    /// The pass fetched an instruction from bytes it had stored a different value to.
    StoreToCode "store-to-code",
    /// A value read from a counter word reaches something other than a counter word.
    CounterFlow "counter-flow",
    /// The pass reads or writes Status while `Snapshot::status` disagrees with `ie`, `im`, `exl`
    /// and `erl` or has a mode bit set: the machine did not fill it in, or filled it in wrongly.
    StatusMismatch "status-mismatch",
}

#[cfg(test)]
mod tests {
    use super::Reason;

    #[test]
    fn every_reason_is_in_the_spec_table_under_its_number() {
        let spec = include_str!("../SPEC.md");
        for (n, r) in Reason::ALL.iter().enumerate() {
            assert_eq!(*r as usize, n);
            let listed = spec.lines().any(|l| {
                let mut c = l.split('|').map(str::trim).skip(1);
                c.next().and_then(|x| x.parse().ok()) == Some(n)
                    && c.next().map(|x| x.trim_matches('`')) == Some(r.name())
            });
            assert!(listed, "reason {n} is not in SPEC.md");
        }
        // The table has no row the enum lacks, and the API table states the same count.
        let rows = spec
            .lines()
            .filter(|l| {
                l.split('|')
                    .nth(1)
                    .is_some_and(|c| c.trim().parse::<usize>().is_ok())
            })
            .count();
        assert_eq!(rows, Reason::ALL.len(), "reason table rows");
        let stated = spec
            .split("and the ")
            .filter_map(|t| t.split_once(" variants of the table"))
            .find_map(|(n, _)| n.parse::<usize>().ok());
        assert_eq!(
            stated,
            Some(Reason::ALL.len()),
            "variant count in the API table"
        );
    }
}
