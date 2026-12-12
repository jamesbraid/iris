//! CRIME's rendering engine over RAM the host lends it, shared by iris and QEMU.
//! The host supplies RAM through [`ram::Ram`] and [`ram::RamHost`] and the rest (bus, interrupts) around it.

pub mod ram;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
