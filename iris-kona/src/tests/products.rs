//! What differs between the products the pipe can be: the board set and texture
//! size its configuration block reports, the boards its records name, the word the
//! driver's attach classes it by, and the chassis it installs in. The InfiniteReality2's
//! block is checked byte for byte in `config`; these check the fields that move.

use super::config::read_config;
use super::regs::{geometry_rom, Wire};
use super::*;
use crate::ident::{DisplayBoard, Host, Product, PRODUCTS};

const INDIRECT_SELECT: u64 = 0x8003c0;
const INDIRECT_DATA: u64 = 0x8003d0;
const ONEWIRE: u64 = 0x98;

fn pipe(product: Product, rms: u32) -> Fixture {
    Fixture::with(KonaConfig::new(product, rms).unwrap(), Recorder::default())
}

fn word(block: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(block[at..at + 4].try_into().unwrap())
}

/// A right-justified text field of an identity record, trimmed.
fn field(block: &[u8], from: usize, to: usize) -> String {
    String::from_utf8_lossy(&block[from..to]).trim().to_string()
}

/// The first raster manager's identity record starts at 0x3e8, the first texture
/// board's at 0x564: part at +0x17, name at +0x3c.
fn rm_part_and_name(block: &[u8]) -> (String, String) {
    (field(block, 0x3e8 + 0x17, 0x3e8 + 0x2a), field(block, 0x3e8 + 0x3c, 0x3e8 + 0x4a))
}

fn tm_part_and_name(block: &[u8]) -> (String, String) {
    (field(block, 0x564 + 0x17, 0x564 + 0x2a), field(block, 0x564 + 0x3c, 0x564 + 0x4a))
}

#[test]
fn the_board_set_and_texture_size_follow_the_product() {
    // (product, board set, texture size code, texture MiB)
    for (product, set, code, mb) in [(Product::Ir2, 1, 2, 64), (Product::Ir2e, 4, 2, 64), (Product::Ir3, 5, 4, 256), (Product::Ir4, 6, 6, 1024)] {
        let block = read_config(&pipe(product, 2));
        let name = product.spec().name;
        assert_eq!(word(&block, 0x00), set, "{name} board set");
        assert_eq!(word(&block, 0x04), 4, "{name} engines");
        assert_eq!(word(&block, 0x08), 2, "{name} raster managers");
        for rm in 0..2 {
            assert_eq!((word(&block, 0x24 + 8 * rm), word(&block, 0x28 + 8 * rm)), (1, code), "{name} RM{rm}");
        }
        // The texture pool counts 1 KiB granules.
        assert_eq!(word(&block, 0xe4 + 0x18) as u64, mb << 10, "{name} texture pool");
        assert_eq!(KonaConfig::new(product, 1).unwrap().texture_bytes_per_rm(), mb << 20);
    }
}

#[test]
fn a_single_raster_manager_leaves_the_second_slot_empty() {
    let block = read_config(&pipe(Product::Ir3, 1));
    assert_eq!((word(&block, 0x24), word(&block, 0x28)), (1, 4));
    assert_eq!((word(&block, 0x2c), word(&block, 0x30)), (0, 0));
    assert_eq!(word(&block, 0x58), 1);
}

#[test]
fn the_records_name_each_products_boards() {
    let ir2 = read_config(&pipe(Product::Ir2, 1));
    assert_eq!(rm_part_and_name(&ir2), ("030-1054-001".into(), "RM7".into()));
    assert_eq!(tm_part_and_name(&ir2), ("030-1053-001".into(), "TM7".into()));
    assert_eq!(word(&ir2, 0x114), 0x0302_0c06, "InfiniteReality2 raster board word");
    for product in [Product::Ir2e, Product::Ir3] {
        let block = read_config(&pipe(product, 1));
        assert_eq!(rm_part_and_name(&block), ("030-1402-001".into(), "RM9".into()), "{product:?}");
        assert_eq!(word(&block, 0x100), 0x80f6_1806, "{product:?} geometry board word");
        // Every product presents the DG5-8 by default.
        assert_eq!(word(&block, 0x344), 0x51bf_1002, "{product:?} display word");
    }
    // The 2E's raster slot is type 6 with texture code 2, as the 2's: type 0xb
    // makes the pipe present as an InfiniteReality3 with 256 MB.
    let ir2e = read_config(&pipe(Product::Ir2e, 1));
    assert_eq!(word(&ir2e, 0x114), 0x0302_0c06);
    assert_eq!((word(&ir2e, 0x114) >> 9) & 0x7f, 6, "slot board type");
    assert_eq!(tm_part_and_name(&ir2e), ("030-1053-001".into(), "TM7".into()));
    // The 2E's RM9 and TM7 revisions are unknown, so the records leave them blank.
    assert_eq!(field(&ir2e, 0x3e8 + 0x32, 0x3e8 + 0x36), "");
    assert_eq!(field(&ir2e, 0x564 + 0x32, 0x564 + 0x36), "");
    // The 3's raster slot is type 0xb with code 4, and its 256 MB texture board
    // is the TM8, 030-1588-001, revision unknown.
    let ir3 = read_config(&pipe(Product::Ir3, 1));
    assert_eq!(word(&ir3, 0x114), 0x0304_1606);
    assert_eq!((word(&ir3, 0x114) >> 9) & 0x7f, 0xb, "slot board type");
    assert_eq!(tm_part_and_name(&ir3), ("030-1588-001".into(), "TM8".into()));
    assert_eq!(field(&ir3, 0x564 + 0x32, 0x564 + 0x36), "");
    // The 4's RM11 answers with the name RM10, type 0xe, and has ten image processors.
    let ir4 = read_config(&pipe(Product::Ir4, 1));
    assert_eq!(rm_part_and_name(&ir4), ("030-1651-004".into(), "RM10".into()));
    assert_eq!(tm_part_and_name(&ir4), ("030-1650-004".into(), "TM9-1024".into()));
    assert_eq!(word(&ir4, 0x114), 0x0306_1c04);
    assert_eq!((word(&ir4, 0x118), word(&ir4, 0x11c)), (0x0503_2057, 0x3543_1057));
    assert_eq!((word(&ir4, 0x150 + 4 * 9), word(&ir4, 0x150 + 4 * 10)), (0x5493_8057, 0));
    assert_eq!(word(&ir4, 0x344), 0xf939_1002, "an IR4 needs a DG5-2");
    // Board set 3 has no producer: no product emits it.
    for row in &PRODUCTS {
        assert_ne!(word(&read_config(&pipe(row.product, 1)), 0), 3, "{}", row.name);
    }
}

/// An Onyx 3000 graphics module's first pipe has four raster manager slots; three boards is no
/// configuration of a pipe.
#[test]
fn an_onyx_3000_pipe_holds_four_raster_managers() {
    let onyx = KonaConfig::new(Product::Ir3, 1).unwrap().with_host(Host::Onyx3000);
    let cfg = onyx.with_raster_managers(4).unwrap();
    let block = read_config(&Fixture::with(cfg, Recorder::default()));
    assert_eq!((word(&block, 0x08), word(&block, 0x58)), (4, 4));
    for rm in 0..4 {
        assert_eq!((word(&block, 0x24 + 8 * rm), word(&block, 0x28 + 8 * rm)), (1, 4), "RM{rm}");
        assert_eq!(field(&block, 0x3e8 + 0x4c * rm + 0x3c, 0x3e8 + 0x4c * rm + 0x4a), "RM9", "RM{rm}");
        assert_eq!(field(&block, 0x564 + 0x4c * rm + 0x3c, 0x564 + 0x4c * rm + 0x4a), "TM8", "TM{rm}");
    }
    assert_eq!(word(&block, 0x344), 0x51bf_1002, "the fourth board's chips end where the display word starts");
    assert_eq!(cfg.record_words(), 64);
    assert!(onyx.with_raster_managers(3).is_err());
}

/// The DG5-2 reports two channels everywhere a guest counts them: the block's two counts and its
/// channel chips. 0x6f7 starts the display board's part number.
#[test]
fn a_dg5_2_pipe_reports_two_channels() {
    let cfg = KonaConfig::new(Product::Ir2, 1).unwrap().with_display(Some(DisplayBoard::Dg5_2));
    let block = read_config(&Fixture::with(cfg, Recorder::default()));
    assert_eq!((word(&block, 0x14), word(&block, 0x44), word(&block, 0x20)), (2, 2, 0));
    assert_eq!(word(&block, 0x344), 0xf939_1002);
    assert_eq!((word(&block, 0x18), word(&block, 0x48), word(&block, 0x4c)), (7, 1, 0), "no option board");
    assert_eq!((word(&block, 0x360), word(&block, 0x364)), (0x1563_1057, 0));
    assert_eq!(field(&block, 0x6f7, 0x70a), "030-1055-001");
}

/// The option board shows in the identity word, the two option numbers the setup tools read, and the
/// pipe's last one-wire record, at 0x72c; a plain board has none of them.
#[test]
fn an_option_board_reports_its_numbers_and_record() {
    for (display, id, numbers, dg, part, name) in [
        (DisplayBoard::Dg5_2, 0xf939_1002, (7, 0), "030-1055-001", "", ""),
        (DisplayBoard::Dg5_2Gvo, 0xf931_1002, (6, 3), "030-1242-001", "030-1184-002", "GVO"),
    ] {
        let cfg = KonaConfig::new(Product::Ir3, 1).unwrap().with_display(Some(display));
        let block = read_config(&Fixture::with(cfg, Recorder::default()));
        assert_eq!((word(&block, 0x344), word(&block, 0x18), word(&block, 0x4c)), (id, numbers.0, numbers.1));
        assert_eq!(word(&block, 0x48), 1);
        assert_eq!((word(&block, 0x14), field(&block, 0x6f7, 0x70a)), (2, dg.into()));
        let text = |from, to| field(&block, from, to).trim_matches('\0').to_string();
        assert_eq!((text(0x743, 0x756), text(0x768, 0x776)), (part.into(), name.into()));
        assert_eq!(cfg.with_heads(Some(3)).is_ok(), name != "", "the option's channel can have a window");
    }
}

/// The attach names a pipe InfiniteReality2E when the geometry board's record
/// holds "GE16-", so the one-wire record is what makes the guest's `hinv`
/// differ between the 2 and the 2E.
#[test]
fn the_geometry_boards_one_wire_record_is_the_products() {
    for (product, part, revision, name) in
        [(Product::Ir2, "030-1129-002", "F", "GE14-4"), (Product::Ir2e, "030-1398-001", "E", "GE16-4"), (Product::Ir3, "030-1398-001", "E", "GE16-4"), (Product::Ir4, "030-1398-002", "B", "GE16-4")]
    {
        let f = pipe(product, 1);
        let w = Wire::new(&f, ONEWIRE);
        assert!(w.match_rom(&geometry_rom()));
        let (_, mem) = w.read_memory(0, 64);
        let text = |a: usize, n: usize| String::from_utf8(mem[a..a + n].to_vec()).unwrap();
        assert_eq!(format!("{}{}", text(21, 9), text(35, 3)), part, "{product:?}");
        assert_eq!(text(38, revision.len()), revision, "{product:?}");
        assert_eq!(text(48, name.len()), name, "{product:?}");
    }
}

#[test]
fn an_onyx_3000_pipe_carries_the_002_geometry_board() {
    let cfg = KonaConfig::new(Product::Ir3, 2).unwrap().with_host(Host::Onyx3000);
    let f = Fixture::with(cfg, Recorder::default());
    let w = Wire::new(&f, ONEWIRE);
    assert!(w.match_rom(&geometry_rom()));
    let (_, mem) = w.read_memory(0, 64);
    let text = |a: usize, n: usize| String::from_utf8(mem[a..a + n].to_vec()).unwrap();
    assert_eq!((format!("{}{}", text(21, 9), text(35, 3)), text(38, 1)), ("030-1398-002".into(), "B".into()));
}

/// The link board between a host and its graphics module has a record of its own on the
/// first pipe's chain; the second pipe and the deskside show none.
#[test]
fn a_racked_pipes_chain_holds_its_link_boards_record() {
    let deskside = pipe(Product::Ir3, 1);
    assert_eq!(Wire::new(&deskside, ONEWIRE).search(), [geometry_rom()]);
    for (host, part, revision, name) in [(Host::Onyx2Rack, "030-1067-001", "F", "KTOWN"), (Host::Onyx3000, "030-1593-001", "H", "KTOWN2")] {
        let cfg = KonaConfig::new(Product::Ir3, 1).unwrap().with_host(host);
        let f = Fixture::with(cfg, Recorder::default());
        let w = Wire::new(&f, ONEWIRE);
        let mut roms = w.search();
        roms.retain(|r| *r != geometry_rom());
        assert_eq!(roms.len(), 1, "{name}");
        assert!(w.match_rom(&roms[0]));
        let (_, mem) = w.read_memory(0, 64);
        let text = |a: usize, n: usize| String::from_utf8(mem[a..a + n].to_vec()).unwrap();
        assert_eq!((format!("{}{}", text(21, 9), text(35, 3)), text(38, 1), text(48, name.len())), (part.into(), revision.into(), name.into()));
        let second = Fixture::with(cfg.in_slot(1).unwrap(), Recorder::default());
        assert_eq!(Wire::new(&second, ONEWIRE).search().len(), 1, "{name}");
    }
}

/// After selecting 0x8800 the attach reads the product in the low two bits:
/// 1 classes the pipe InfiniteReality3. After 0xb00 bit 10 stays clear for all.
#[test]
fn the_class_words_follow_the_product() {
    for (product, low) in [(Product::Ir2, 0), (Product::Ir2e, 0), (Product::Ir3, 1), (Product::Ir4, 2)] {
        let f = pipe(product, 1);
        f.w(INDIRECT_SELECT, 0x8800);
        assert_eq!(f.r(INDIRECT_DATA) & 3, low, "{product:?}");
        f.w(INDIRECT_SELECT, 0xb00);
        assert_eq!(f.r(INDIRECT_DATA) & 0x400, 0, "{product:?}");
    }
}

#[test]
fn a_chassis_the_product_did_not_ship_in_is_refused_with_the_reason() {
    let spec = |p: Product| p.spec();
    assert!(spec(Product::Ir2).check_host(Host::Onyx2Deskside).is_ok());
    assert!(spec(Product::Ir2).check_host(Host::Onyx2Rack).is_err());
    assert!(spec(Product::Ir2e).check_host(Host::Onyx2Deskside).is_ok());
    assert!(spec(Product::Ir2e).check_host(Host::Onyx2Rack).is_ok());
    assert!(spec(Product::Ir3).check_host(Host::Onyx2Rack).is_ok());
    assert!(spec(Product::Ir3).check_host(Host::Onyx3000).is_ok());
    assert!(spec(Product::Ir3).check_host(Host::Onyx2Deskside).is_ok());
    let e = spec(Product::Ir2).check_host(Host::Onyx3000).unwrap_err();
    assert!(e.contains("InfiniteReality2") && e.contains("Onyx 3000") && e.contains("Onyx2 deskside"), "{e}");
    for row in &PRODUCTS {
        assert!(!row.hosts.is_empty(), "{}", row.name);
    }
}

#[test]
fn the_deskside_raster_manager_counts_hold_for_every_product() {
    for row in &PRODUCTS {
        assert!(KonaConfig::new(row.product, 2).is_ok());
        let e = KonaConfig::new(row.product, 4).unwrap_err();
        assert!(e.contains("one or two raster managers"), "{}: {e}", row.name);
    }
}
