//! The back end's bulk state as a snapshot's named parts.
//!
//! Every allocated word array of the pixel store (the colour, depth, stencil and
//! the other words of a pixel's record, and the display-ID, overlay and popup
//! planes beside them) is a part, `pixel-<position>`, and so are the cursor's
//! glyph memory, `cursor-ram`, and each texture page held, `texture-g<plane>-<page>`.
//! An allocated array that is all zero still gets its part, so a restored store
//! allocates what the saved one had (the store's hash tells an unallocated array
//! from a zero one).
//!
//! Not saved here: the tile ring and the draw-state table (the board is
//! stopped, so both are empty), the composed frame and the baked display tables
//! (rebuilt from the tables as loaded), and the small state (the pipe's registers,
//! the display tables, the contexts), which is the board's `state` part.

use super::display::tables::Tables;
use super::store::texture::{Page, PLANES};
use super::store::{PixelStore, POSITIONS};
use crate::traits::BoardParts;

/// Save the store's allocated arrays, the cursor memory and the texture pages held.
pub fn save(store: &PixelStore, tables: &Tables) -> BoardParts {
    let mut out = BoardParts::new();
    for w in store.allocated() {
        let a = store.array(w).expect("allocated");
        // SAFETY: `i` is below the array's length.
        out.push((format!("pixel-{w}"), (0..a.len()).map(|i| unsafe { a.load(i) }).collect()));
    }
    out.push(("cursor-ram".into(), tables.cursor_words().to_vec()));
    let tex = store.texture();
    for (plane, pages) in tex.used() {
        out.extend((0..pages).filter_map(|n| Some((format!("texture-g{plane}-{n}"), tex.page(plane, n)?.to_vec()))));
    }
    out
}

/// A snapshot's bulk state, checked and ready to apply.
pub struct Prepared<'a> {
    data: Vec<(usize, &'a [u32])>,
    cursor: &'a [u32],
    /// Texture memory's planes, by number.
    planes: Vec<(u16, Vec<Option<Box<Page>>>)>,
}

/// Check every part `save` made of a board whose managed area is `area`, for the texture memory and tables
/// of the same configuration, and change nothing.
pub fn prepare<'a>(store: &PixelStore, area: (u32, u32), tables: &Tables, parts: &'a [(String, Vec<u32>)]) -> Result<Prepared<'a>, String> {
    let entries = area.0 as usize * area.1 as usize;
    let (mut data, mut cursor) = (Vec::new(), None);
    let mut planes: Vec<(u16, Vec<Option<Box<Page>>>)> = Vec::new();
    let mut held = 0;
    for (name, words) in parts {
        let sized = |n: usize| if words.len() == n { Ok(()) } else { Err(format!("{name}: {} words saved, {n} expected", words.len())) };
        if name == "cursor-ram" {
            sized(tables.cursor_words().len())?;
            if cursor.replace(&words[..]).is_some() {
                return Err(format!("part {name} is there twice"));
            }
        } else if let Some(w) = name.strip_prefix("pixel-") {
            let w = w.parse::<usize>().ok().filter(|&w| w < POSITIONS && data.iter().all(|&(o, _)| o != w)).ok_or_else(|| format!("part {name} names no word position or repeats one"))?;
            sized(entries)?;
            data.push((w, &words[..]));
        } else if let Some((p, n)) = name.strip_prefix("texture-g").and_then(|r| r.split_once('-')) {
            let (Ok(p), Ok(n)) = (p.parse::<u16>(), n.parse::<usize>()) else { return Err(format!("unknown part {name}")) };
            if p as usize >= PLANES || n >= store.texture().plane_pages() {
                return Err(format!("part {name} is outside one raster manager's texture memory"));
            }
            let at = planes.iter().position(|&(q, _)| q == p).unwrap_or_else(|| {
                planes.push((p, Vec::new()));
                planes.len() - 1
            });
            let pages = &mut planes[at].1;
            if pages.len() <= n {
                pages.resize_with(n + 1, || None);
            }
            let page = Box::<Page>::try_from(words.clone().into_boxed_slice()).map_err(|_| format!("part {name} is not a page long"))?;
            if pages[n].replace(page).is_some() {
                return Err(format!("part {name} is there twice"));
            }
            held += 1;
        } else {
            return Err(format!("unknown part {name}"));
        }
    }
    if held > store.texture().cap_pages() {
        return Err(format!("{held} texture pages saved, past the {} the product's memory holds", store.texture().cap_pages()));
    }
    Ok(Prepared { data, cursor: cursor.ok_or("the cursor memory is missing")?, planes })
}

/// Put what `prepare` read into the store and tables: every array the snapshot names is allocated
/// and filled, and the others are zeroed, so the store reads as it did when saved.
pub fn apply(store: &PixelStore, tables: &mut Tables, p: Prepared) -> Result<(), String> {
    // SAFETY: the caller drained the back end's tiles (`apply_parts`), and nothing draws until this returns.
    unsafe { store.reset() };
    // SAFETY: as above.
    let mut texture = unsafe { store.texture().exclusive() };
    for (plane, pages) in p.planes {
        if !texture.set_pages(plane, pages) {
            return Err(format!("texture plane {plane}: refused"));
        }
    }
    for (w, words) in p.data {
        store.ensure(w);
        let a = store.array(w).filter(|a| a.len() == words.len()).ok_or("the pixel store is not the size saved")?;
        // SAFETY: the array holds `entries` words.
        words.iter().enumerate().for_each(|(i, &v)| unsafe { a.store(i, v) });
    }
    tables.load_cursor_words(p.cursor);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::back::store::{DID_PLANE, POPUP_PLANE};
    use crate::back::KonaBackend;
    use crate::back::store::texture::PAGE_WORDS;
    use crate::KonaConfig;

    fn board() -> KonaBackend {
        KonaBackend::new(KonaConfig { managed: (200, 100), ..KonaConfig::default() })
    }

    /// A board with a few arrays drawn on: colour words, the ID plane, and a zero array.
    fn drawn() -> KonaBackend {
        let b = board();
        for (w, v) in [(1usize, 0xff12_3456u32), (2, 0xff65_4321)] {
            b.store.write(7, 9, w, v);
            b.store.write(199, 99, w, v ^ 1);
        }
        b.store.write(3, 3, DID_PLANE, 13 << 2);
        b.store.ensure(POPUP_PLANE);
        b
    }

    /// Save, load into a fresh board, save again: the store reads the same, the
    /// arrays allocated are the same (an allocated zero array too), and the second save
    /// makes the same parts.
    #[test]
    fn a_saved_store_restores_into_a_fresh_board_and_saves_the_same() {
        let mut a = drawn();
        let first = a.save_parts();
        let mut b = board();
        b.load_parts(&first).unwrap();
        assert_eq!(b.store.checksum(), a.store.checksum());
        assert_eq!(b.store.allocated(), a.store.allocated());
        assert_eq!(b.store.read(7, 9, 1), 0xff12_3456);
        assert_eq!(b.save_parts(), first, "save, load, save");
    }

    /// A part of the wrong length, a missing cursor memory and an unknown name are refused, and the
    /// board is left as it was.
    #[test]
    fn a_bad_snapshot_leaves_the_board_alone() {
        let mut a = drawn();
        let list = a.save_parts();
        let mut b = board();
        b.store.write(1, 1, 1, 77);
        let before = b.store.checksum();
        let mut short = list.clone();
        short.iter_mut().find(|p| p.0 == "pixel-1").unwrap().1.pop();
        assert!(b.load_parts(&short).unwrap_err().contains("pixel-1"));
        assert!(b.load_parts(&list[..0]).unwrap_err().contains("cursor"));
        for odd in ["pixel-9999", "nonsense"] {
            assert!(b.load_parts(&[(odd.into(), vec![])]).unwrap_err().contains(odd));
        }
        assert_eq!(b.store.checksum(), before);
    }

    /// The cursor memory comes back with its registers: the glyph the host sees is the same.
    #[test]
    fn the_cursor_memory_is_restored() {
        let mut a = board();
        {
            let mut t = a.tables.lock();
            let mut glyph = vec![0u32; 260];
            glyph[0] = 0x8000_0000;
            t.load_cursor(260, &glyph);
            t.indirect(0x101, 260);
            t.indirect(0x102, 34 | 33 << 13);
            t.indirect(0x103, 2);
        }
        let list = a.save_parts();
        let mut b = board();
        {
            // The registers are the small state, saved elsewhere; set as a restore would.
            let mut t = b.tables.lock();
            t.indirect(0x101, 260);
            t.indirect(0x102, 34 | 33 << 13);
            t.indirect(0x103, 2);
        }
        b.load_parts(&list).unwrap();
        assert_eq!(b.tables.lock().snapshot().hw_cursor(0, (0, 0)), a.tables.lock().snapshot().hw_cursor(0, (0, 0)));
        assert!(b.tables.lock().snapshot().hw_cursor(0, (0, 0)).is_some());
    }

    #[test]
    fn texture_memory_is_restored_by_page() {
        let mut a = board();
        let t = a.store.texture();
        assert!(t.ex().set(2, 0, 0xff01_0203) && t.ex().set(2, 69_999, 0xff0a_0b0c) && t.ex().set(5, 17, 7));
        let list = a.save_parts();
        let pages: Vec<_> = list.iter().map(|p| &p.0[..]).filter(|n| n.starts_with("texture")).collect();
        assert_eq!(pages, ["texture-g2-0", "texture-g2-4", "texture-g5-0"], "a part to a held page");
        let mut b = board();
        b.load_parts(&list).unwrap();
        let t = b.store.texture();
        assert_eq!((t.used(), t.get(2, 0), t.get(2, 69_999), t.get(5, 17), t.resident_pages()), (vec![(2, 5), (5, 1)], 0xff01_0203, 0xff0a_0b0c, 7, 3));
        assert_eq!(b.save_parts(), list);
    }

    /// A plane or a page that is not one, a page there twice or of the wrong length, and pages past the ceiling are
    /// refused.
    #[test]
    fn texture_pages_from_a_snapshot_are_checked() {
        let mut a = board();
        assert!(a.store.texture().ex().set(1, 0, 1));
        let list = a.save_parts();
        let with = |name: &str, words: usize| -> BoardParts { list.iter().cloned().chain([(name.into(), vec![0; words])]).collect() };
        let past = format!("texture-g3-{}", a.store.texture().plane_pages());
        for (name, words) in [("texture-g1-0", PAGE_WORDS), (&format!("texture-g{PLANES}-0"), PAGE_WORDS), ("texture-g3-2", 1), (past.as_str(), PAGE_WORDS), ("texture-p3-8", PAGE_WORDS), ("texture-8", PAGE_WORDS)] {
            assert!(board().load_parts(&with(name, words)).is_err(), "{name}");
        }
        assert!(board().load_parts(&with("texture-g3-0", PAGE_WORDS)).is_ok());
    }
}
