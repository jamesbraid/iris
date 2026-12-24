//! The display option board: what the display generator's firmware does on the display bus for it, so a
//! shell that models the board as a device of its own sees the accesses the firmware makes.
//!
//! The firmware is not run; the display requests it answers are. For an option mask of 0x10 (a GVO, the
//! board whose type 6 is in the display identity word, bits 21:19) the requests reach the shell's device
//! through [`DisplayBusSlave`] as the bus accesses the firmware makes (kona 9d9f07de,
//! `devices/dg/gvo-option.md`, established from `arm1.u` and `irsaudit` unless said):
//!
//! - Requests 17 (rebuild the default display state) and 83 (window-system video initialise) probe the video
//!   output chips: each of the VOCs 0xc6 and 0xc7 is present when id + 0x3e8 written to its register 0x31
//!   (bus 0xc831 and 0xc931) reads back the same. Request 83 also pulses 0xc000 (soft reset), 1 then 0.
//!   The channel exists only when both are present.
//! - Request 82 loads the board's logic, whether or not the probe has run (the X server sends it first): type 0, count -1 writes 1 to 0x8900 (clear) and otherwise up to 16
//!   bytes, packed four to a word in words 2 to 5 (first byte in the top byte: inferred), each written to
//!   0x8a02 and acknowledged by bit 7 of that word within 999 reads. The reply (27) is 1 on success, 0 on
//!   a refusal or a timeout.
//! - Request 88 (data format: VOC id, format, flag) writes the option mode word 0x8400 (bits 12:11 = 1 for a
//!   GVO), the control register 0xc006 (0x484, the firmware's default after loading a GVO format: frame-buffer
//!   mode, external clock, true 10-bit output) and the converter's control registers 0xc214 to 0xc216 for
//!   the format. The converter matrix (0xc200 to 0xc213, its values from two tables the firmware holds) and the
//!   genlock chip's image are not written: their values are not in the sources read.
//! - Blanking the board's channel (request 31) writes 1024 zero words to its colour look-up table at 0xf000, so the
//!   board outputs black (established). The blank field the firmware also sets in 0xc104 is not modelled: its value
//!   is not in the sources read.
//! - Requests 1 and 2 write and read a display-bus word, so the diagnostic's register tests reach the device.
//!
//! The board's logic family and what the download implements are unknown, so the model keeps no more of it
//! than what the firmware polls.
//!
//! A TVO (mask 0x40) plays the requests the shipped firmware answers for it (qemu `vbob-hd-options.rst`).

use super::channels::GVO_ID;

/// The shell's device on the display bus for the option board: a read of display-bus word `addr` answers
/// `Some(value)` when the board has the register; a write returns whether the board took it. Called from the
/// engine's calls, on the thread making them, and must not call the engine.
pub trait DisplayBusSlave: Send {
    fn read(&mut self, addr: u32) -> Option<u32>;
    fn write(&mut self, addr: u32, data: u32) -> bool;
}

/// A 10-bit output component with its two low bits formed as `0xc006` bits 10-9 (`mode`) say (established, kona
/// `devices/dg/gvo-option.md`): 0 zero, 2 the gamma output's own bits, 3 a duplicate of the top bits (bits 9:8). Mode 1 is
/// unnamed in the sources: shown as 2.
pub fn low_bits(c: u32, mode: u32) -> u32 {
    match mode {
        0 => c & !3,
        3 => c & !3 | c >> 8 & 3,
        _ => c,
    }
}

/// The option mask a GVO reports (request 18).
pub const MASK_GVO: u32 = 0x10;
/// The option mask a TVO reports (request 18).
pub const MASK_TVO: u32 = 0x40;

/// The option board's logic load control and data, and its mode word.
const LOAD_CONTROL: u32 = 0x8900;
const LOAD_DATA: u32 = 0x8a02;
const MODE_WORD: u32 = 0x8400;
const MODE_GVO: u32 = 1 << 11;
const SOFT_RESET: u32 = 0xc000;
const CONTROL: u32 = 0xc006;
const CONTROL_DEFAULT: u32 = 0x484;
const CONVERTER_CONTROL: u32 = 0xc214;
const LUT: u32 = 0xf000;
const LUT_WORDS: u32 = 1024;

/// Reads of the load data's bit 7 before the firmware gives a byte up.
const LOAD_POLLS: u32 = 999;
/// The most bytes one request carries.
const LOAD_BYTES: u32 = 16;

/// The TVO's video-output chip ids and its own channel, the one whose requests play.
const TVO_VOCS: std::ops::RangeInclusive<u32> = 0x5e..=0x60;
const TVO_CHANNEL: u32 = 0x5e;
/// Words of the format record (request 22) the packets read, and the frame rates (x 65536) the HD packet tests.
const REC_RATE: usize = 19;
const REC_FIELDS: usize = 20;
const REC_LINES: usize = 21;
const REC_PIXELS: usize = 22;
const REC_ACTIVE_PIXELS: usize = 24;
const REC_SENDS: usize = 275;
const REC_FIELD0_LINES: usize = 303;
const REC_NEXT_LINES: usize = 304;
const RATES_04: [u32; 3] = [3928227, 1964113, 1571291];
/// The box's controller words, its write address on the bus, and the packets' command bytes (the nine format
/// packets' meaning in the box is unknown).
const TVO_SERIAL_DATA: u32 = 0xa000;
const TVO_SERIAL_CONTROL: u32 = 0xa001;
const BOX_WRITE: u32 = 0xee;
const CMD_DATA_FORMAT: u32 = 0x99;
const CMD_BLANK: u32 = 0x9b;
const CMD_INFO: u32 = 0x98;
const CMD_A2: u32 = 0xa2;
const CMD_9A: u32 = 0x9a;
const CMD_PHASE: u32 = 0xa3;
const CMD_A0: u32 = 0xa0;
const CMD_A4: u32 = 0xa4;
/// The option mode word a TVO writes: bits 12:11 are 1.
const MODE_TVO: u32 = 1 << 11;
/// The controller's control values (a start, its second write, a stop), the busy status bit, the status bits that
/// make a probe reset and repeat (lost arbitration, addressed as a slave, bus error) and the poll limits.
const SERIAL_START: u32 = 0xc1;
const SERIAL_START_SEND: u32 = 0xc5;
const SERIAL_STOP: u32 = 0xc3;
const SERIAL_BUSY: u32 = 1 << 7;
const SERIAL_RETRY: u32 = 0x16;
const SERIAL_POLLS: u32 = 30000;
const DDC_POLLS: u32 = 10000;
/// The model's bound on a probe's retries; the firmware's is not known.
const PROBE_RETRIES: u32 = 3;
/// What `report` has said.
const REPORT_BOX: u8 = 1;
/// The data byte for each data-format code from 3 to 9.
const TVO_DATA_FORMAT: [u32; 7] = [7, 3, 4, 1, 2, 5, 6];

/// The VOC ids the probe walks, and the bus address of one's register 0x31.
const VOCS: [u32; 2] = [GVO_ID, GVO_ID + 1];
fn probe_address(id: u32) -> u32 {
    0x200 + 0x100 * id + 0x31
}

pub struct OptionBoard {
    mask: u32,
    slave: Option<Box<dyn DisplayBusSlave>>,
    /// The last probe found the board's VOCs.
    present: bool,
    /// Display-bus words written by request 1, by address: what a read of a word no shell device answers returns (the
    /// diagnostics' register tests write patterns and read them back; kona `devices/dg/external-status.md`, the model
    /// must do this, established). At most `MAX_WORDS`.
    words: std::collections::BTreeMap<u32, u32>,
    /// The pipe's own drive of the swap-ready line, from the words the firmware writes, and a change not yet reported.
    drive: bool,
    drive_changed: Option<bool>,
    /// What the TVO path has already logged, so a stuck board costs one line.
    reported: u8,
    /// EDID bytes 9 to 11 of the last monitor read for the TVO's channel, or none.
    monitor: Option<[u8; 3]>,
    tvo: Tvo,
}

/// What the firmware keeps for the TVO's channel between requests.
#[derive(Clone, Copy, Default)]
struct Tvo {
    /// A format load's condition word (275) was nonzero: the phase and blank packets are sent.
    sends: bool,
    /// The last format load's total lines, and the phases last stored, in lines and pixels.
    total_lines: u32,
    vertical: i32,
    horizontal: i32,
    /// Request 31's stored blank bit for the channel, and the count of request 60's all-channel blanks in force.
    blank_bit: bool,
    blanks: u32,
}

/// The words a board keeps at most (the display bus has far fewer addresses the software writes).
const MAX_WORDS: usize = 8192;
/// The swap-ready drive bits (bit 0 of each): bus 0x1920 on a DG5, 0x8001 on a board flagged DPLEX, 0xe500 the DPLEX's own
/// `SWAP_RDY_DRV` (kona `devices/dg/swap-ready-and-swap-barrier.md`, established as writes; the polarity is unknown).
const SWAP_DRIVE_WORDS: [u32; 3] = [0x1920, 0x8001, 0xe500];

/// The format load's nine packets (length, flag, command, payload) from the record. For a total the info block has no
/// tail for, the block is its first eight bytes with the full block's length bytes.
fn format_packets(rec: &[u32]) -> Vec<Vec<u32>> {
    let w = |i: usize| rec.get(i).copied().unwrap_or(0);
    let (total, next) = (w(REC_LINES), w(REC_NEXT_LINES));
    let sd = total == 525 || total == 625;
    let pair = |v: u32| [v >> 8 & 0xff, v & 0xff];
    let mut info: Vec<u32> = [w(REC_PIXELS), w(REC_ACTIVE_PIXELS), total, w(REC_FIELD0_LINES) + (total == 525) as u32].into_iter().flat_map(pair).collect();
    let tail: &[u32] = match total {
        525 => &[0x01, 0x0a, next >> 8 & 0xff, next & 0xff, 0x10, 0x11],
        625 => &[0x01, 0x39, next >> 8 & 0xff, next & 0xff, 0x16, 0x17],
        750 => &[0x02, total & 0xff, 0x00, 0x00, 0x19, 0x00],
        1125 if w(REC_FIELDS) == 2 => &[0x02, 0x34, next >> 8 & 0xff, next & 0xff, 0x14, 0x14],
        1125 => &[0x04, total & 0xff, 0x00, 0x00, 0x29, 0x00],
        _ => &[],
    };
    info.extend_from_slice(tail);
    let pick = |sd_value: u32, hd_value: u32| if sd { sd_value } else { hd_value };
    let tail_byte = pick(1, if RATES_04.contains(&w(REC_RATE)) { 4 } else { 5 });
    let with = |head: &[u32], body: &[u32]| [head, body].concat();
    vec![
        with(&[0x10, 1, CMD_INFO], &info),
        [&[0x12, 1, CMD_A2, pick(6, 5)][..], &info, &[tail_byte]].concat(),
        vec![3, 1, CMD_9A, pick(2, 1)],
        vec![4, 1, CMD_A0, 2, pick(2, 1)],
        vec![4, 1, CMD_A0, 3, pick(2, 1)],
        vec![4, 1, CMD_A4, pick(3, 1), 7],
        vec![4, 1, CMD_A4, pick(4, 2), 8],
        vec![4, 1, CMD_A4, pick(1, 3), pick(9, 0x0a)],
        vec![4, 1, CMD_A4, pick(2, 4), pick(9, 0x0a)],
    ]
}

/// The display-data slave's (7-bit 0x4d) write and read address bytes, the probe count, the block size and its header.
const DDC_WRITE: u32 = 0x9a;
const DDC_READ: u32 = 0x9b;
const DDC_PROBES: u32 = 6;
const EDID_BYTES: usize = 128;
const EDID_HEADER: [u8; 8] = [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0];
/// The control value the firmware writes before the last byte of a read.
const SERIAL_LAST: u32 = 0x40;

/// The monitor read: six probes of the write address, each reset and repeated before any stop on a `SERIAL_RETRY`
/// status bit, then the read address, a dummy read and 128 polled ones. A poll that times out does not stop it.
fn read_display_data(slave: &mut dyn DisplayBusSlave) -> Vec<u8> {
    for _ in 0..DDC_PROBES {
        for attempt in 0..=PROBE_RETRIES {
            slave.write(TVO_SERIAL_CONTROL, SERIAL_START);
            slave.write(TVO_SERIAL_DATA, DDC_WRITE);
            slave.write(TVO_SERIAL_CONTROL, SERIAL_START_SEND);
            let status = poll_status(slave, DDC_POLLS);
            if attempt < PROBE_RETRIES && status.is_ok_and(|s| s & SERIAL_RETRY != 0) {
                let _ = serial_reset(slave);
                continue;
            }
            slave.write(TVO_SERIAL_CONTROL, SERIAL_STOP);
            break;
        }
    }
    slave.write(TVO_SERIAL_DATA, DDC_READ);
    slave.write(TVO_SERIAL_CONTROL, SERIAL_START_SEND);
    let _ = slave.read(TVO_SERIAL_DATA);
    let mut out = Vec::new();
    for i in 0..EDID_BYTES {
        if i == EDID_BYTES - 1 {
            slave.write(TVO_SERIAL_CONTROL, SERIAL_LAST);
        }
        let _ = poll_status(slave, DDC_POLLS);
        out.push(slave.read(TVO_SERIAL_DATA).unwrap_or(0) as u8);
    }
    slave.write(TVO_SERIAL_CONTROL, SERIAL_STOP);
    out
}

fn poll_status(slave: &mut dyn DisplayBusSlave, limit: u32) -> Result<u32, Failure> {
    for _ in 0..limit {
        match slave.read(TVO_SERIAL_CONTROL) {
            None => return Err(("the box's controller has no status word", TVO_SERIAL_CONTROL)),
            Some(status) if status & SERIAL_BUSY == 0 => return Ok(status),
            Some(_) => {}
        }
    }
    Err(("the box's controller stayed busy", TVO_SERIAL_CONTROL))
}

type Failure = (&'static str, u32);

fn store(slave: &mut dyn DisplayBusSlave, addr: u32, data: u32) -> Result<(), Failure> {
    if slave.write(addr, data) { Ok(()) } else { Err(("the box's controller refused a store", addr)) }
}

fn wait_not_busy(slave: &mut dyn DisplayBusSlave) -> Result<(), Failure> {
    poll_status(slave, SERIAL_POLLS).map(|_| ())
}

/// The controller's reset: own address 0x50 and clock 0x1c in the registers 0x80 and 0xa0 select, a read back of the
/// first, 0x50 again and serial output on. A read back of anything but 0x50 ends it there.
fn serial_reset(slave: &mut dyn DisplayBusSlave) -> Result<(), Failure> {
    for (control, data) in [(0x80, 0x50), (0xa0, 0x1c)] {
        store(slave, TVO_SERIAL_CONTROL, control)?;
        store(slave, TVO_SERIAL_DATA, data)?;
    }
    store(slave, TVO_SERIAL_CONTROL, 0x80)?;
    if slave.read(TVO_SERIAL_DATA).map(|v| v & 0xff) != Some(0x50) {
        return Err(("the box's controller did not read back its address", TVO_SERIAL_DATA));
    }
    store(slave, TVO_SERIAL_CONTROL, 0x80)?;
    store(slave, TVO_SERIAL_DATA, 0x50)?;
    store(slave, TVO_SERIAL_CONTROL, 0xc0)
}

/// Start with the box's write address, each byte stored and its status polled until not busy, stop. The firmware
/// tests no byte's acknowledge, so none is acted on. Stop is sent even after a failure.
fn serial_message(slave: &mut dyn DisplayBusSlave, bytes: &[u32]) -> Result<(), Failure> {
    let sent = (|| {
        store(slave, TVO_SERIAL_CONTROL, SERIAL_START)?;
        store(slave, TVO_SERIAL_DATA, BOX_WRITE)?;
        store(slave, TVO_SERIAL_CONTROL, SERIAL_START_SEND)?;
        for &byte in bytes {
            store(slave, TVO_SERIAL_DATA, byte)?;
            wait_not_busy(slave)?;
        }
        Ok(())
    })();
    slave.write(TVO_SERIAL_CONTROL, SERIAL_STOP);
    sent
}

impl OptionBoard {
    /// A board that reports option mask `mask` (0 for none).
    pub fn new(mask: u32) -> OptionBoard {
        OptionBoard { mask, slave: None, present: false, words: Default::default(), drive: false, drive_changed: None, reported: 0, monitor: None, tvo: Tvo::default() }
    }

    pub fn mask(&self) -> u32 {
        self.mask
    }

    /// Whether the channel exists: the firmware found the VOCs.
    pub fn present(&self) -> bool {
        self.present
    }

    /// The shell's device, or none; it stays through a reset and a load.
    pub fn set_slave(&mut self, slave: Option<Box<dyn DisplayBusSlave>>) {
        self.slave = slave;
    }

    /// Power-on: the firmware has not probed yet, and no display-bus word has been written.
    pub fn reset(&mut self) {
        self.present = false;
        self.words.clear();
        self.drive = false;
        self.drive_changed = None;
        self.reported = 0;
        self.tvo = Tvo::default();
        self.monitor = None;
    }

    /// The change of the pipe's swap-ready drive since the last call, if any.
    pub fn take_drive_change(&mut self) -> Option<bool> {
        self.drive_changed.take()
    }

    fn store_word(&mut self, addr: u32, data: u32) {
        if self.words.len() < MAX_WORDS || self.words.contains_key(&addr) {
            self.words.insert(addr, data);
        }
        let drive = SWAP_DRIVE_WORDS.iter().any(|a| self.words.get(a).is_some_and(|w| w & 1 != 0));
        if drive != self.drive {
            self.drive = drive;
            self.drive_changed = Some(drive);
        }
    }

    /// The words as saved (version 7 of the engine's state): address, value pairs.
    pub fn saved_words(&self) -> Vec<u32> {
        self.words.iter().flat_map(|(&a, &w)| [a, w]).collect()
    }

    /// Set from saved words; the drive follows them, with no change to report.
    pub fn restore_words(&mut self, pairs: &[u32]) {
        self.words = pairs.chunks_exact(2).take(MAX_WORDS).map(|p| (p[0], p[1])).collect();
        self.drive = SWAP_DRIVE_WORDS.iter().any(|a| self.words.get(a).is_some_and(|w| w & 1 != 0));
        self.drive_changed = None;
    }

    /// The TVO's state as saved (version 9 of the engine's state): the gate, total lines, phases, blank count and bit,
    /// then the monitor bytes with a flag for whether there are any.
    pub fn saved_tvo(&self) -> Vec<u32> {
        let t = &self.tvo;
        let m = self.monitor.unwrap_or_default();
        vec![t.sends as u32, t.total_lines, t.vertical as u32, t.horizontal as u32, t.blanks, t.blank_bit as u32, self.monitor.is_some() as u32, m[0] as u32, m[1] as u32, m[2] as u32]
    }

    /// Set from saved TVO state; anything but the ten words it saves is the power-on state.
    pub fn restore_tvo(&mut self, w: &[u32]) {
        let [sends, total_lines, vertical, horizontal, blanks, blank_bit, has_monitor, m0, m1, m2] = *w else {
            self.tvo = Tvo::default();
            self.monitor = None;
            return;
        };
        self.tvo = Tvo { sends: sends != 0, total_lines, vertical: vertical as i32, horizontal: horizontal as i32, blank_bit: blank_bit != 0, blanks };
        self.monitor = (has_monitor != 0).then_some([m0 as u8, m1 as u8, m2 as u8]);
    }

    /// Set from a saved state; the device's own state travels with the shell's.
    pub fn restore(&mut self, present: bool) {
        self.present = present;
    }

    fn probe(&mut self) {
        let Some(slave) = self.slave.as_mut().filter(|_| self.mask == MASK_GVO) else {
            self.present = false;
            return;
        };
        self.present = VOCS.iter().all(|&id| {
            let (at, value) = (probe_address(id), id + 0x3e8);
            slave.write(at, value) && slave.read(at) == Some(value)
        });
    }

    /// The display request `command` with its data words: the bus accesses the firmware makes, and the
    /// first data word of its reply when it has one that comes from the board (the word read, the logic
    /// load's status).
    pub fn request(&mut self, command: u32, data: &[u32]) -> Option<u32> {
        let d = |i: usize| data.get(i).copied().unwrap_or(0);
        match command {
            0x01 => {
                self.store_word(d(0), d(1));
                if let Some(s) = self.slave.as_mut() {
                    s.write(d(0), d(1));
                }
                None
            }
            // The shell's device answers its own registers; any other word reads what was last written.
            0x02 => Some(self.slave.as_mut().and_then(|s| s.read(d(0))).or_else(|| self.words.get(&d(0)).copied()).unwrap_or(0)),
            0x11 if self.mask == MASK_TVO => {
                self.tvo_start_up();
                None
            }
            0x11 => {
                self.probe();
                None
            }
            0x16 if self.mask == MASK_TVO && d(0) == TVO_CHANNEL => {
                self.tvo_format_load(data);
                None
            }
            0x50 if self.mask == MASK_TVO && d(0) == TVO_CHANNEL => {
                self.tvo_monitor();
                None
            }
            0x0b if self.mask == MASK_TVO && d(0) == TVO_CHANNEL => {
                self.tvo_phase(false, d(1) as i32 / 100);
                None
            }
            0x0d if self.mask == MASK_TVO && d(0) >> 22 == TVO_CHANNEL + 1 => {
                let magnitude = (d(0) & 0xf_ffff) as i32;
                self.tvo_phase(true, if d(0) & 1 << 20 != 0 { -magnitude } else { magnitude });
                None
            }
            0x1f if self.mask == MASK_TVO && d(0) == TVO_CHANNEL => {
                self.tvo_channel_blank(d(1));
                None
            }
            0x3c if self.mask == MASK_TVO => {
                self.tvo_all_blank(d(0) != 0);
                None
            }
            // Requests 26 and 65 hold the all-channel blank for their duration. Request 26's genlock clock enable
            // is not modelled.
            0x1a | 0x41 if self.mask == MASK_TVO => {
                self.tvo_all_blank(true);
                self.tvo_all_blank(false);
                None
            }
            0x53 => {
                self.probe();
                if self.present {
                    if let Some(s) = self.slave.as_mut() {
                        s.write(SOFT_RESET, 1);
                        s.write(SOFT_RESET, 0);
                    }
                }
                None
            }
            0x52 => Some(self.load_logic(data) as u32),
            0x58 => {
                self.data_format(d(0), d(1));
                self.tvo_data_format(d(0), d(1));
                None
            }
            _ => None,
        }
    }

    /// The control register's value as the board holds it (0xc006: bits 10-9 say how the two low bits of the
    /// 10-bit output are formed), read from the shell's device; None without one or when it has no such register.
    pub fn control(&mut self) -> Option<u32> {
        self.slave.as_mut().filter(|_| self.present).and_then(|s| s.read(CONTROL))
    }

    /// The board's channel is blanked: the firmware zeroes the colour look-up table.
    pub fn blank_channel(&mut self) {
        if let (Some(slave), true) = (self.slave.as_mut(), self.present) {
            (0..LUT_WORDS).for_each(|i| {
                slave.write(LUT + i, 0);
            });
        }
    }

    /// Request 82: type, count (-1 clears), the bytes. True when the board took it.
    fn load_logic(&mut self, data: &[u32]) -> bool {
        let d = |i: usize| data.get(i).copied().unwrap_or(0);
        // The X server loads the logic before it probes the board (the screen set-up loads it first, the firmware's
        // load routine checks nothing of the probe), so the board only has to be there to answer.
        let (Some(slave), true) = (self.slave.as_mut(), d(0) == 0) else { return false };
        let count = d(1);
        if count == u32::MAX {
            return slave.write(LOAD_CONTROL, 1);
        }
        if count > LOAD_BYTES {
            return false;
        }
        for i in 0..count as usize {
            let byte = d(2 + i / 4) >> (24 - 8 * (i % 4)) & 0xff;
            if !slave.write(LOAD_DATA, byte) || !(0..LOAD_POLLS).any(|_| slave.read(LOAD_DATA).is_some_and(|v| v & 0x80 != 0)) {
                return false;
            }
        }
        true
    }

    /// Request 88 for a TVO chip: the option mode word, then `03 01 99 <byte>` for a code of 3 to 9, else `03 01 99`.
    fn tvo_data_format(&mut self, voc: u32, code: u32) {
        if self.mask != MASK_TVO || !TVO_VOCS.contains(&voc) || self.slave.is_none() {
            return;
        }
        self.write_mode();
        match code {
            3..=9 => self.send_to_box(&[3, 1, CMD_DATA_FORMAT, TVO_DATA_FORMAT[code as usize - 3]]),
            _ => self.send_to_box(&[3, 1, CMD_DATA_FORMAT]),
        }
    }

    /// Requests 11 and 13 for the TVO's channel: store the horizontal (pixels) or vertical (lines) phase, and once a
    /// format load has opened the gate send `07 00 a3 m Vh Vl Hh Hl` with the other axis as last stored.
    fn tvo_phase(&mut self, vertical: bool, value: i32) {
        let (limit, slot) = if vertical { (600, &mut self.tvo.vertical) } else { (625, &mut self.tvo.horizontal) };
        *slot = value;
        if !self.tvo.sends {
            return;
        }
        let mode = if self.tvo.total_lines <= limit { 2 } else { 1 };
        let (v, h) = (self.tvo.vertical as u32, self.tvo.horizontal as u32);
        self.send_to_box(&[7, 0, CMD_PHASE, mode, v >> 8 & 0xff, v & 0xff, h >> 8 & 0xff, h & 0xff]);
    }

    /// The words of a monitor query's reply this board sets, from word 2: EDID bytes 9 to 11 in the low bytes.
    pub fn reply_tail(&self, command: u32, channel: u32) -> Vec<(usize, u32)> {
        match (command, channel, self.monitor) {
            (0x50, TVO_CHANNEL, Some(b)) => b.iter().enumerate().map(|(i, v)| (2 + i, *v as u32)).collect(),
            _ => Vec::new(),
        }
    }

    /// Request 80 for the TVO's channel: reset the controller, then read the display-data slave 0x4d and keep bytes 9 to
    /// 11 when the block has the EDID header. With no device the reply stays zero.
    fn tvo_monitor(&mut self) {
        self.monitor = None;
        let Some(slave) = self.slave.as_mut() else { return };
        if serial_reset(slave.as_mut()).is_err() {
            self.report(REPORT_BOX, format_args!("the monitor read's controller reset failed; it reads nothing"));
            return;
        }
        let edid = read_display_data(slave.as_mut());
        if edid[..8] == EDID_HEADER {
            self.monitor = Some([edid[9], edid[10], edid[11]]);
        }
    }

    /// The option mode word, stored and written to the shell's device; a refused write is logged once.
    fn write_mode(&mut self) {
        self.store_word(MODE_WORD, MODE_TVO);
        let Some(slave) = self.slave.as_mut() else { return };
        if let Err((what, addr)) = store(slave.as_mut(), MODE_WORD, MODE_TVO) {
            self.report(REPORT_BOX, format_args!("{what} (word {addr:#x})"));
        }
    }

    /// Request 17 for a TVO: the option mode word, then the box's controller reset. A failed reset is not acted on.
    fn tvo_start_up(&mut self) {
        self.write_mode();
        let Some(slave) = self.slave.as_mut() else { return };
        if let Err((what, addr)) = serial_reset(slave.as_mut()) {
            self.report(REPORT_BOX, format_args!("{what} (word {addr:#x}); the controller reset stops there"));
        }
    }

    /// Request 31: store bit 0 of the flag as the channel's blank bit. Unless a request 60 blank is in force, and once the
    /// gate is open, send `03 00 9b` with 1 when the flag is nonzero or the bit is set.
    fn tvo_channel_blank(&mut self, flag: u32) {
        self.tvo.blank_bit = flag & 1 != 0;
        if self.tvo.sends && self.tvo.blanks == 0 {
            self.send_to_box(&[3, 0, CMD_BLANK, (flag != 0 || self.tvo.blank_bit) as u32]);
        }
    }

    /// Request 60: a nonzero flag counts one more all-channel blank, a zero flag one less (never below none) and, at none,
    /// redraws from the blank bit. Sent only once the gate is open.
    fn tvo_all_blank(&mut self, blank: bool) {
        let packet = if blank {
            self.tvo.blanks = self.tvo.blanks.saturating_add(1);
            (self.tvo.blanks == 1).then_some(1)
        } else {
            self.tvo.blanks = self.tvo.blanks.saturating_sub(1);
            (self.tvo.blanks == 0).then_some(self.tvo.blank_bit as u32)
        };
        if let (true, Some(blank)) = (self.tvo.sends, packet) {
            self.send_to_box(&[3, 0, CMD_BLANK, blank]);
        }
    }

    /// Request 22 for the TVO's channel: store the total lines, and when the condition word is nonzero open the gate
    /// (nothing closes it again but a reset) and send the nine packets.
    fn tvo_format_load(&mut self, data: &[u32]) {
        let word = |i: usize| data.get(i).copied().unwrap_or(0);
        self.tvo.total_lines = word(REC_LINES);
        if word(REC_SENDS) != 0 {
            self.tvo.sends = true;
            for packet in format_packets(data) {
                self.send_to_box(&packet);
            }
        }
    }

    /// Log `what` the first time `bit` is seen since a reset.
    fn report(&mut self, bit: u8, what: std::fmt::Arguments) {
        if self.reported & bit == 0 {
            self.reported |= bit;
            crate::dlog!(crate::devlog::LogModule::Kona, "kona: {what}");
        }
    }

    /// One message to the box through the serial controller. A failure is logged once and drops the message, so a
    /// stuck controller costs one byte's polls.
    fn send_to_box(&mut self, bytes: &[u32]) {
        let Some(slave) = self.slave.as_mut() else { return };
        if let Err((what, addr)) = serial_message(slave.as_mut(), bytes) {
            self.report(REPORT_BOX, format_args!("{what} (word {addr:#x}); the message is dropped"));
        }
    }

    /// Request 88: for the GVO's VOC, its mode word, control register and converter control.
    fn data_format(&mut self, voc: u32, format: u32) {
        let Some(slave) = self.slave.as_mut().filter(|_| self.present && voc == GVO_ID) else { return };
        let format = if format > 9 { 3 } else { format };
        slave.write(MODE_WORD, MODE_GVO);
        slave.write(CONTROL, CONTROL_DEFAULT);
        slave.write(CONVERTER_CONTROL, if matches!(format, 2 | 3) { 0x31 } else { 0x10 });
        slave.write(CONVERTER_CONTROL + 1, if format == 3 { 0xa7 } else { 0xa3 });
        slave.write(CONVERTER_CONTROL + 2, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    /// A board that stores every register and answers bit 7 of the load data at once.
    #[derive(Clone, Default)]
    pub(crate) struct Fake {
        pub regs: Arc<Mutex<BTreeMap<u32, u32>>>,
        pub log: Arc<Mutex<Vec<(u32, u32)>>>,
        pub refuse: bool,
    }

    impl DisplayBusSlave for Fake {
        fn read(&mut self, addr: u32) -> Option<u32> {
            if self.refuse {
                return None;
            }
            let v = self.regs.lock().unwrap().get(&addr).copied().unwrap_or(0);
            Some(if addr == LOAD_DATA { v | 0x80 } else { v })
        }

        fn write(&mut self, addr: u32, data: u32) -> bool {
            self.log.lock().unwrap().push((addr, data));
            self.regs.lock().unwrap().insert(addr, data);
            !self.refuse
        }
    }

    fn board(fake: &Fake) -> OptionBoard {
        let mut b = OptionBoard::new(MASK_GVO);
        b.set_slave(Some(Box::new(fake.clone())));
        b
    }

    #[test]
    fn the_two_low_bits_of_the_output_follow_control_register_bits_10_9() {
        let c = 0x2a5;
        assert_eq!([0, 1, 2, 3].map(|m| low_bits(c, m)), [0x2a4, 0x2a5, 0x2a5, 0x2a6]);
        assert_eq!(low_bits(0x3ff, 0), 0x3fc);
        assert_eq!(low_bits(0x001, 3), 0x000, "the top bits of 1 are zero");
    }

    #[test]
    fn the_probe_writes_each_vocs_id_plus_0x3e8_to_its_register_0x31_and_reads_it_back() {
        let fake = Fake::default();
        let mut b = board(&fake);
        assert!(!b.present());
        b.request(0x11, &[0]);
        assert!(b.present());
        assert_eq!(*fake.log.lock().unwrap(), vec![(0xc831, 0xc6 + 0x3e8), (0xc931, 0xc7 + 0x3e8)]);
        b.request(0x53, &[0]);
        assert_eq!(fake.log.lock().unwrap()[2..], [(0xc831, 0x4ae), (0xc931, 0x4af), (0xc000, 1), (0xc000, 0)], "request 83 probes, then pulses the soft reset");
        // A board that stores nothing, or none, is absent.
        let mut gone = board(&Fake { refuse: true, ..Fake::default() });
        gone.request(0x11, &[0]);
        assert!(!gone.present());
        let mut none = OptionBoard::new(MASK_GVO);
        none.request(0x11, &[0]);
        assert!(!none.present());
        let mut plain = OptionBoard::new(0);
        plain.set_slave(Some(Box::new(fake.clone())));
        plain.request(0x11, &[0]);
        assert!(!plain.present(), "a board without the option never probes");
    }

    #[test]
    fn the_logic_load_clears_then_sends_each_byte_to_0x8a02_and_polls_its_bit_7() {
        let fake = Fake::default();
        let mut b = board(&fake);
        assert_eq!(b.request(0x52, &[0, u32::MAX, 0, 0, 0, 0]), Some(1), "before the probe: the X server loads the logic first");
        assert!(!b.present());
        b.request(0x11, &[0]);
        fake.log.lock().unwrap().clear();
        assert_eq!(b.request(0x52, &[0, u32::MAX, 0, 0, 0, 0]), Some(1));
        assert_eq!(*fake.log.lock().unwrap(), vec![(0x8900, 1)]);
        fake.log.lock().unwrap().clear();
        assert_eq!(b.request(0x52, &[0, 5, 0x0102_0304, 0x0500_0000, 0, 0]), Some(1));
        assert_eq!(*fake.log.lock().unwrap(), (1..=5).map(|v| (0x8a02, v)).collect::<Vec<_>>());
        assert_eq!(b.request(0x52, &[0, 17, 0, 0, 0, 0]), Some(0), "more than 16 bytes is refused");
        assert_eq!(b.request(0x52, &[1, 1, 0, 0, 0, 0]), Some(0), "only type 0");
        let mut absent = OptionBoard::new(MASK_GVO);
        assert_eq!(absent.request(0x52, &[0, u32::MAX, 0, 0, 0, 0]), Some(0), "no board, no load");
    }

    #[test]
    fn the_data_format_sets_the_mode_word_the_control_register_and_the_converter_control() {
        let fake = Fake::default();
        let mut b = board(&fake);
        b.request(0x11, &[0]);
        for (format, c214, c215) in [(0, 0x10, 0xa3), (2, 0x31, 0xa3), (3, 0x31, 0xa7), (99, 0x31, 0xa7)] {
            b.request(0x58, &[0xc6, format, 0]);
            let regs = fake.regs.lock().unwrap();
            assert_eq!((regs[&0x8400], regs[&0xc006], regs[&0xc214], regs[&0xc215], regs[&0xc216]), (0x800, 0x484, c214, c215, 0), "format {format}");
        }
        fake.log.lock().unwrap().clear();
        b.request(0x58, &[0, 3, 0]);
        assert!(fake.log.lock().unwrap().is_empty(), "another VOC's format is not the option board's");
    }

    #[test]
    fn a_display_bus_word_nobody_answers_reads_back_what_was_written() {
        let mut none = OptionBoard::new(0);
        assert_eq!(none.request(0x02, &[0x1234]), Some(0));
        none.request(0x01, &[0x1234, 0xa5a5]);
        assert_eq!(none.request(0x02, &[0x1234]), Some(0xa5a5));
        assert_eq!(none.request(0x02, &[0x1235]), Some(0));
        let fake = Fake::default();
        let mut b = board(&fake);
        b.request(0x01, &[0x1234, 7]);
        assert_eq!(b.request(0x02, &[0x1234]), Some(7), "the device answers its own registers");
        // A word the device has no register for still reads back.
        let mut refusing = board(&Fake { refuse: true, ..Fake::default() });
        refusing.request(0x01, &[0x77, 9]);
        assert_eq!(refusing.request(0x02, &[0x77]), Some(9));
        none.reset();
        assert_eq!(none.request(0x02, &[0x1234]), Some(0), "a reset forgets them");
    }

    #[test]
    fn requests_1_and_2_reach_the_device_and_a_missing_device_reads_zero() {
        let fake = Fake::default();
        let mut b = board(&fake);
        b.request(0x01, &[0xc104, 0x5a]);
        assert_eq!(b.request(0x02, &[0xc104]), Some(0x5a));
        assert_eq!(b.request(0x02, &[0xc105]), Some(0));
        assert_eq!(OptionBoard::new(0).request(0x02, &[0xc104]), Some(0));
    }

    /// The display-data slave at 7-bit 0x4d behind the box's controller, with the register select the reset needs.
    #[derive(Clone, Default)]
    struct Ddc {
        edid: Option<Vec<u8>>,
        /// The first probe's status carries a bus error.
        bus_error_once: bool,
        log: Arc<Mutex<Vec<(u32, u32)>>>,
        state: Arc<Mutex<DdcState>>,
    }

    #[derive(Default)]
    struct DdcState {
        select: u32,
        regs: BTreeMap<u32, u32>,
        data: u32,
        nack: bool,
        reading: bool,
        next: usize,
        errors_sent: bool,
    }

    impl DisplayBusSlave for Ddc {
        fn read(&mut self, addr: u32) -> Option<u32> {
            let mut s = self.state.lock().unwrap();
            Some(match addr {
                0xa001 if self.bus_error_once && !s.errors_sent => {
                    s.errors_sent = true;
                    0x10
                }
                0xa001 => (s.nack as u32) << 3,
                0xa000 if s.select & 0x40 == 0 => s.regs.get(&s.select).copied().unwrap_or(0),
                0xa000 if s.reading => {
                    let at = s.next;
                    s.next += 1;
                    // The first read is the dummy: it clocks in byte 0.
                    if at == 0 { 0 } else { self.edid.as_ref().and_then(|e| e.get(at - 1)).copied().unwrap_or(0) as u32 }
                }
                _ => 0,
            })
        }

        fn write(&mut self, addr: u32, data: u32) -> bool {
            self.log.lock().unwrap().push((addr, data));
            let mut s = self.state.lock().unwrap();
            match addr {
                0xa001 if data == 0xc5 => {
                    let ours = s.data == DDC_WRITE || s.data == DDC_READ;
                    s.nack = !(ours && self.edid.is_some());
                    s.reading = s.data == DDC_READ && !s.nack;
                    s.next = 0;
                }
                0xa001 => s.select = data,
                0xa000 if s.select & 0x40 == 0 => {
                    let sel = s.select;
                    s.regs.insert(sel, data);
                }
                0xa000 => s.data = data,
                _ => {}
            }
            true
        }
    }

    fn tvo_board(ddc: &Ddc) -> OptionBoard {
        let mut b = OptionBoard::new(MASK_TVO);
        b.set_slave(Some(Box::new(ddc.clone())));
        b
    }

    fn edid(bytes_9_to_11: [u8; 3]) -> Vec<u8> {
        let mut e = vec![0u8; EDID_BYTES];
        e[..8].copy_from_slice(&EDID_HEADER);
        e[9..12].copy_from_slice(&bytes_9_to_11);
        e
    }

    fn controls(log: &[(u32, u32)]) -> Vec<u32> {
        log.iter().filter(|w| w.0 == 0xa001).map(|w| w.1).collect()
    }

    /// Request 80 for the TVO's channel resets the controller, probes 0x9a six times, reads 0x9b and, for a block with
    /// the EDID header, reports bytes 9 to 11 as reply words 2 to 4.
    #[test]
    fn a_monitor_read_reports_edid_bytes_9_to_11_when_the_block_has_the_header() {
        let ddc = Ddc { edid: Some(edid([0x11, 0x22, 0x33])), ..Default::default() };
        let mut b = tvo_board(&ddc);
        b.request(0x50, &[0x5e]);
        assert_eq!(b.reply_tail(0x50, 0x5e), [(2, 0x11), (3, 0x22), (4, 0x33)]);
        let log = ddc.log.lock().unwrap();
        assert_eq!(log.iter().filter(|w| **w == (0xa000, 0x9a)).count(), 6);
        assert_eq!(log.iter().filter(|w| **w == (0xa000, 0x9b)).count(), 1);
    }

    /// The control writes after the reset: six probes (start, address, start with send, stop), then the read with no
    /// start before its address, 0x40 once before the last of 128 bytes, and the stop.
    #[test]
    fn a_monitor_read_writes_the_controller_in_the_firmwares_order() {
        let ddc = Ddc { edid: Some(edid([1, 2, 3])), ..Default::default() };
        let mut b = tvo_board(&ddc);
        b.request(0x50, &[0x5e]);
        let log = ddc.log.lock().unwrap().clone();
        let after_reset = log.iter().rposition(|w| *w == (0xa001, 0xc0)).unwrap() + 1;
        let probe = [(0xa001, 0xc1), (0xa000, 0x9a), (0xa001, 0xc5), (0xa001, 0xc3)];
        assert_eq!(log[after_reset..after_reset + 24], probe.repeat(6));
        assert_eq!(log[after_reset + 24..after_reset + 27], [(0xa000, 0x9b), (0xa001, 0xc5), (0xa001, 0x40)]);
        assert_eq!(log[after_reset + 27..], [(0xa001, 0xc3)]);
        assert_eq!(controls(&log[after_reset + 24..]), [0xc5, 0x40, 0xc3]);
    }

    /// A probe whose status carries a bus error is reset and repeated before any stop: seven probes, two resets, six
    /// stops in the probes, one read.
    #[test]
    fn a_probe_with_a_bus_error_is_reset_and_retried_before_its_stop() {
        let ddc = Ddc { edid: Some(edid([1, 2, 3])), bus_error_once: true, ..Default::default() };
        let mut b = tvo_board(&ddc);
        b.request(0x50, &[0x5e]);
        let log = ddc.log.lock().unwrap().clone();
        assert_eq!(log.iter().filter(|w| **w == (0xa000, 0x9a)).count(), 7);
        assert_eq!(log.iter().filter(|w| **w == (0xa001, 0xc0)).count(), 2, "the start-up reset and one retry's");
        let first = log.iter().position(|w| *w == (0xa000, 0x9a)).unwrap();
        let next_start = first + 1 + log[first + 1..].iter().position(|w| w.0 == 0xa000 && w.1 == 0x9a).unwrap();
        assert!(!log[first..next_start].contains(&(0xa001, 0xc3)), "no stop between the failed probe and its repeat");
        assert_eq!(log.iter().filter(|w| **w == (0xa001, 0xc3)).count(), 7, "six probes and the read");
        assert_eq!(b.reply_tail(0x50, 0x5e), [(2, 1), (3, 2), (4, 3)]);
    }

    /// With nothing at 0x4d, or no header, or a failed reset, the reply stays zero; another channel does not touch
    /// the controller and never sees the TVO channel's bytes.
    #[test]
    fn a_monitor_read_with_no_display_or_no_header_leaves_the_reply_zero() {
        let none = Ddc::default();
        let mut b = tvo_board(&none);
        b.request(0x50, &[0x5e]);
        assert!(b.reply_tail(0x50, 0x5e).is_empty());
        assert_eq!(none.log.lock().unwrap().iter().filter(|w| **w == (0xa000, 0x9a)).count(), 6, "an unacknowledged probe is not retried");
        let mut blank = edid([1, 2, 3]);
        blank[0] = 1;
        let headless = Ddc { edid: Some(blank), ..Default::default() };
        let mut b = tvo_board(&headless);
        b.request(0x50, &[0x5e]);
        assert!(b.reply_tail(0x50, 0x5e).is_empty());
        let mut b = OptionBoard::new(MASK_TVO);
        b.set_slave(Some(Box::new(Fake { refuse: true, ..Fake::default() })));
        b.request(0x50, &[0x5e]);
        assert!(b.reply_tail(0x50, 0x5e).is_empty(), "a failed reset reads nothing");
    }

    /// The monitor bytes and the TVO state travel through `saved_tvo` and `restore_tvo`, and a malformed save is power-on.
    #[test]
    fn the_monitor_bytes_and_tvo_state_round_trip_through_the_saved_words() {
        let ddc = Ddc { edid: Some(edid([0x11, 0x22, 0x33])), ..Default::default() };
        let mut b = tvo_board(&ddc);
        b.request(0x50, &[0x5e]);
        b.request(0x3c, &[1]);
        let mut c = OptionBoard::new(MASK_TVO);
        c.restore_tvo(&b.saved_tvo());
        assert_eq!(c.reply_tail(0x50, 0x5e), [(2, 0x11), (3, 0x22), (4, 0x33)]);
        assert_eq!(c.saved_tvo(), b.saved_tvo());
        c.restore_tvo(&[1, 2]);
        assert_eq!(c.saved_tvo(), OptionBoard::new(MASK_TVO).saved_tvo());
        assert!(c.reply_tail(0x50, 0x5e).is_empty());
    }

    /// Channels 0 to 7 use another controller the model does not play: a request 80 for one touches no bus word and its
    /// reply never carries the TVO channel's bytes, read before.
    #[test]
    fn a_monitor_read_for_another_channel_plays_nothing_and_gets_no_tvo_bytes() {
        let ddc = Ddc { edid: Some(edid([0x11, 0x22, 0x33])), ..Default::default() };
        let mut b = tvo_board(&ddc);
        b.request(0x50, &[0x5e]);
        let before = ddc.log.lock().unwrap().len();
        b.request(0x50, &[0]);
        assert_eq!(ddc.log.lock().unwrap().len(), before);
        assert!(b.reply_tail(0x50, 0).is_empty());
        assert_eq!(b.reply_tail(0x50, 0x5e), [(2, 0x11), (3, 0x22), (4, 0x33)], "the TVO's own state is untouched");
    }
}
