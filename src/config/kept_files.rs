//! The files each machine keeps its parts' contents in between runs, as data for a front end that makes, moves or resets them.

use super::MachineProfile;

/// A file that keeps a part's contents.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeptFile {
    /// `clock_ram` (a battery-backed clock chip's memory), `clock` (its time), `flash`, `eeprom` or `controller_ram`.
    pub role: &'static str,
    /// The config key that names it.
    pub key: Option<&'static str>,
    pub bytes: Option<usize>,
    /// The name it has when `key` is not set.
    pub default: Option<&'static str>,
    /// While `key` is not set, it is the file this key names with this added.
    pub follows: Option<(&'static str, &'static str)>,
    pub node: u8,
}

const fn file(role: &'static str, key: &'static str, bytes: usize) -> KeptFile {
    KeptFile { role, key: Some(key), bytes: Some(bytes), default: None, follows: None, node: 0 }
}

const fn clock_ram(bytes: usize) -> KeptFile {
    KeptFile { default: Some(super::DEFAULT_NVRAM), ..file("clock_ram", "nvram", bytes) }
}

/// Written once the guest has set the clock.
const CLOCK: KeptFile = KeptFile { role: "clock", key: None, bytes: None, default: None, follows: Some(("nvram", ".clock")), node: 0 };

const fn flash(bytes: usize) -> KeptFile {
    file("flash", "machine.flash", bytes)
}

/// The second node board's flash.
const fn second_flash(bytes: usize) -> KeptFile {
    KeptFile { key: None, follows: Some(("machine.flash", ".1")), node: 1, ..flash(bytes) }
}

const EEPROM: KeptFile = KeptFile { default: Some(super::DEFAULT_NVEEPROM), ..file("eeprom", "nveeprom", 256) };
const CONTROLLER: KeptFile = file("controller_ram", "machine.controller_store", 2048);
/// `nvram` named the O2's flash before `machine.flash` did, and still does when it is not set.
const O2_FLASH: KeptFile = KeptFile { default: Some(super::DEFAULT_NVRAM), follows: Some(("nvram", "")), ..flash(512 << 10) };
const O2_RAM: KeptFile = KeptFile { follows: Some(("machine.flash", ".rtc")), ..file("clock_ram", "machine.rtc", 512) };
const O2_CLOCK: KeptFile = KeptFile { follows: Some(("machine.rtc", ".clock")), ..CLOCK };
const NODE_FLASH: usize = 1 << 20;
const BEDROCK_FLASH: usize = 16 << 20;

impl MachineProfile {
    pub fn kept_files(self) -> Vec<KeptFile> {
        use MachineProfile as P;
        match self {
            P::IndyIp24 => vec![clock_ram(8192), CLOCK],
            P::Indigo2Ip22 | P::Indigo2Ip28 => vec![clock_ram(8192), CLOCK, EEPROM],
            P::O2Ip32 => vec![O2_FLASH, O2_RAM, O2_CLOCK],
            P::OctaneIp30 => vec![clock_ram(512), CLOCK, flash(1 << 20)],
            P::Origin200Ip29 => vec![clock_ram(32768), CLOCK, flash(NODE_FLASH), CONTROLLER],
            P::Origin2000Ip27 | P::Onyx2Ip27 => vec![clock_ram(32768), CLOCK, flash(NODE_FLASH), second_flash(NODE_FLASH), CONTROLLER],
            P::FuelIp34 | P::TezroIp53 => vec![clock_ram(32768), CLOCK, flash(BEDROCK_FLASH)],
            P::Origin3200Ip35 | P::Onyx3000Ip35 => vec![clock_ram(32768), CLOCK, flash(BEDROCK_FLASH), second_flash(BEDROCK_FLASH)],
        }
    }
}
