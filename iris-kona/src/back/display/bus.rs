//! The display bus as storage: the words no part of the model answers read back as they were last written.
//!
//! The host reaches the bus through a register pair and through display requests 1 and 2. The evidence's advice to
//! a model is to keep the words, because SGI's diagnostics write patterns and read them back (kona
//! devices/dg/external-status.md, "What a model must expose"). Left out, and read as 0: status words, ports whose
//! word depends on an index, and the chips of channels and option boards that are not fitted.

use crate::stream::Stream;
use std::collections::BTreeMap;

/// The base board's range; the option boards' follows (kona devices/dg/README.md, the table of bus addresses).
const END: u32 = 0x2000;

/// Whether a board with `channels` channels keeps a write to `address` as it is.
fn plain(address: u32, channels: u32) -> bool {
    match address {
        // The mode byte of each display ID, which the scan-out tables hold, and the frame manager's status.
        0..=0x7f | 0x8d => false,
        // The XMAP's status words and its indexed data ports.
        0x10a | 0x112 | 0x119..=0x11f => false,
        // Each channel's video output chip: its status word, its sequencer's indexed ports, its clock's read-back and data.
        0x200..=0x9ff => (address - 0x200) >> 8 < channels && !matches!(address & 0xff, 0 | 0x09..=0x13 | 0x72 | 0x73),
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
    words: BTreeMap<u32, u32>,
}

impl Bus {
    pub fn new(channels: u32) -> Bus {
        Bus { channels, words: BTreeMap::new() }
    }

    pub fn clear(&mut self) {
        self.words.clear();
    }

    pub fn write(&mut self, address: u32, value: u32) {
        if plain(address, self.channels) {
            self.words.insert(address, value);
        }
    }

    pub fn read(&self, address: u32) -> u32 {
        self.words.get(&address).copied().unwrap_or(0)
    }

    pub fn visit<S: Stream>(&mut self, s: &mut S) {
        let mut pairs: Vec<u32> = self.words.iter().flat_map(|(&a, &w)| [a, w]).collect();
        s.vec_u32(&mut pairs);
        if s.loading() {
            if pairs.len() % 2 != 0 || pairs.chunks_exact(2).any(|p| !plain(p[0], self.channels)) {
                s.fail("a saved display-bus word has no plain address");
                pairs.clear();
            }
            self.words = pairs.chunks_exact(2).map(|p| (p[0], p[1])).collect();
        }
    }
}
