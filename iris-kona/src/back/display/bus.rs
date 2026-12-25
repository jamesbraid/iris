//! The display bus as storage: the words no part of the model answers read back as they were last written.
//!
//! The host reaches the bus through a register pair and through display requests 1 and 2. The evidence's advice to
//! a model is to keep the words, because SGI's diagnostics write patterns and read them back (kona
//! devices/dg/external-status.md, "What a model must expose"). Left out, and read as 0: status words, ports whose
//! word depends on an index, and the chips of channels and option boards that are not fitted.
//!
//! A graphics-to-video option adds its own registers (kona devices/dg/gvo-option.md, section 3).

use crate::defs::OPTION_GVO;
use crate::ident::Display;
use crate::stream::Stream;
use std::collections::BTreeMap;

/// The base board's range; the option boards' follows (kona devices/dg/README.md, the table of bus addresses).
const END: u32 = 0x2000;

/// The GVO's logic load control and data.
const LOGIC_CONTROL: u32 = 0x8900;
const LOGIC_DATA: u32 = 0x8a02;
/// What the data address reads once a byte is taken. Its other bits are unknown and read 0.
const LOGIC_TAKEN: u32 = 0x80;
/// The GVO's status, read-only: both serializers locked and timing codes on the links.
const GVO_STATUS: u32 = 0xcf00;
const GVO_HEALTHY: u32 = 0xc;

/// Whether a video output chip keeps a write to `register`: not its status word, its sequencer's indexed
/// ports, or its clock's read-back and data.
fn chip_plain(register: u32) -> bool {
    !matches!(register, 0 | 0x09..=0x13 | 0x72 | 0x73)
}

/// Whether the GVO keeps a write to `address`. Its serial port, strobe and frame-buffer port are not storage,
/// and 0x8000 may be the display generator's own.
fn gvo_plain(address: u32) -> bool {
    match address {
        0x8400 | LOGIC_CONTROL | LOGIC_DATA => true,
        0xc000 | 0xc001 | 0xc003 | 0xc006 | 0xc007 | 0xc100..=0xc104 | 0xc200..=0xc216 => true,
        0xc800..=0xc9ff => chip_plain(address & 0xff),
        0xf000..=0xf3ff => true,
        _ => false,
    }
}

/// The bus writes, address and word, of a LoadXilinx request the board takes: [0, count, bytes...], a count of
/// -1 for the clear. Inferred: the bytes lie in each word from the top down.
pub fn logic_writes(data: &[u32]) -> Vec<(u32, u32)> {
    match data {
        [_, u32::MAX, ..] => vec![(LOGIC_CONTROL, 1)],
        [_, count, words @ ..] => words.iter().flat_map(|w| w.to_be_bytes()).take(*count as usize).map(|b| (LOGIC_DATA, b as u32)).collect(),
        _ => vec![],
    }
}

/// Whether a board with `channels` channels keeps a write to `address` as it is.
fn plain(address: u32, channels: u32) -> bool {
    match address {
        // The mode byte of each display ID, which the scan-out tables hold, and the frame manager's status.
        0..=0x7f | 0x8d => false,
        // The XMAP's status words and its indexed data ports.
        0x10a | 0x112 | 0x119..=0x11f => false,
        // Each channel's video output chip.
        0x200..=0x9ff => (address - 0x200) >> 8 < channels && chip_plain(address & 0xff),
        // Each video DAC's index and data ports.
        0xb00..=0x12ff => (address - 0xb00) >> 8 < channels && address & 0xff > 2,
        // The encoder's indexed control and colour-map data.
        0x1802 | 0x1803 => false,
        _ => address < END,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bus {
    channels: u32,
    gvo: bool,
    words: BTreeMap<u32, u32>,
}

impl Bus {
    pub(crate) fn new(display: &Display) -> Bus {
        let gvo = display.option_board.is_some_and(|o| o.mask == OPTION_GVO);
        Bus { channels: display.channels, gvo, words: BTreeMap::new() }
    }

    fn keeps(&self, address: u32) -> bool {
        plain(address, self.channels) || self.gvo && gvo_plain(address)
    }

    pub fn clear(&mut self) {
        self.words.clear();
    }

    pub fn write(&mut self, address: u32, value: u32) {
        match address {
            // The GVO's broadcast address, which writes both of its video output chips.
            0xe800..=0xe8ff if self.gvo => [0xc800, 0xc900].into_iter().for_each(|chip| self.write(chip | address & 0xff, value)),
            _ if !self.keeps(address) => {}
            LOGIC_DATA => _ = self.words.insert(address, LOGIC_TAKEN),
            _ => {
                if address == LOGIC_CONTROL && value & 1 != 0 {
                    self.words.remove(&LOGIC_DATA);
                }
                self.words.insert(address, value);
            }
        }
    }

    pub fn read(&self, address: u32) -> u32 {
        match address {
            GVO_STATUS if self.gvo => GVO_HEALTHY,
            _ => self.words.get(&address).copied().unwrap_or(0),
        }
    }

    pub fn visit<S: Stream>(&mut self, s: &mut S) {
        let mut pairs: Vec<u32> = self.words.iter().flat_map(|(&a, &w)| [a, w]).collect();
        s.vec_u32(&mut pairs);
        if s.loading() {
            if pairs.len() % 2 != 0 || pairs.chunks_exact(2).any(|p| !self.keeps(p[0])) {
                s.fail("a saved display-bus word has no plain address");
                pairs.clear();
            }
            self.words = pairs.chunks_exact(2).map(|p| (p[0], p[1])).collect();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every byte of a packet reaches the data address, in order and once: a short last word, a whole packet and
    /// none. The clear is one write to the control.
    #[test]
    fn a_logic_packets_bytes_are_written_in_order() {
        let data = |bytes: std::ops::RangeInclusive<u32>| bytes.map(|b| (0x8a02, b)).collect::<Vec<_>>();
        assert_eq!(logic_writes(&[0, 5, 0x0102_0304, 0x0506_0708, 0x0909_0909, 0]), data(1..=5));
        assert_eq!(logic_writes(&[0, 16, 0x0102_0304, 0x0506_0708, 0x090a_0b0c, 0x0d0e_0f10]), data(1..=16));
        assert_eq!(logic_writes(&[0, 0, 0x0102_0304, 0, 0, 0]), []);
        assert_eq!(logic_writes(&[0, u32::MAX, 0x0102_0304, 0, 0, 0]), [(0x8900, 1)]);
    }
}
