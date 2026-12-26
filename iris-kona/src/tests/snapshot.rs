//! A snapshot taken at any store of a command stream resumes as if it had never been taken.
use super::*;
use crate::defs::*;
use crate::traits::SaveableBoard;

/// One store of a stream: the register and the word.
type Stores = Vec<(u32, u32)>;

fn plain(words: &[u32]) -> Stores {
    words.iter().map(|&w| (COMMAND_PAGE, w)).collect()
}

/// A kernel command: its token by a slot store with the first word, then the rest.
fn token(token: u32, words: &[u32]) -> Stores {
    let mut s = vec![(COMMAND_PAGE + (token << COMMAND_SLOT_SHIFT) + COMMAND_DATA_SLOT, words[0])];
    s.extend(plain(&words[1..]));
    s
}

/// A board that is never started, so nothing moves but what the test runs.
fn board() -> Arc<Kona> {
    let host = TestHost::new();
    Kona::new(test_cfg(), host.clone(), host, test_status(), None).unwrap()
}

fn feed(k: &Kona, stores: &[(u32, u32)]) {
    for &(off, val) in stores {
        assert_eq!(k.bus_write(u64::from(off), 4, u64::from(val)), BUS_OK);
        k.run_stores();
    }
}

/// A board saved after every prefix of `stream` and loaded into a new one ends, given the rest, with
/// the state of a board that was never saved.
fn cut_everywhere(stream: &[(u32, u32)]) {
    cut_at(stream, 0..=stream.len());
}

/// The same after the prefixes `cuts` long. The board that was never saved.
fn cut_at(stream: &[(u32, u32)], cuts: impl IntoIterator<Item = usize>) -> Arc<Kona> {
    cut_with(stream, cuts, board)
}

/// The same with `new` making the board each stream starts on.
fn cut_with(stream: &[(u32, u32)], cuts: impl IntoIterator<Item = usize>, new: impl Fn() -> Arc<Kona>) -> Arc<Kona> {
    let whole = new();
    feed(&whole, stream);
    let want = whole.snapshot_parts().unwrap();
    for k in cuts {
        let a = new();
        feed(&a, &stream[..k]);
        let (metadata, parts) = a.snapshot_parts().unwrap();
        let b = board();
        b.restore_snapshot_parts(&metadata, &parts).unwrap_or_else(|e| panic!("cut at {k}: {e}"));
        feed(&b, &stream[k..]);
        assert!(b.snapshot_parts().unwrap() == want, "cut at {k}: the state differs");
    }
    whole
}

#[test]
fn a_snapshot_mid_command_resumes_the_textport_commands() {
    // Colour 9 and a box, then a bitmap blit: its header, then its two payload words.
    let mut s = plain(&[1, 2, 9, 1, 5, 2, 3, 20, 21]);
    s.extend(plain(&[1, BITMAP_SELECTOR, 32, 2, 0, 0, 0, 0, 0xffff_0000, 0x0f0f_0f0f]));
    cut_everywhere(&s);
}

#[test]
fn a_snapshot_mid_command_resumes_a_kernel_command_and_the_words_behind_it() {
    // A colour map load takes its entries as a data run; a video request its data and a checksum.
    let mut s = token(LOAD_COLOUR_MAP_ENTRIES, &[0, 3, 0x111, 0x222, 0x333]);
    s.extend(token(DISPLAY_GENERATOR_REQUEST_CARRIER, &[VIDEO_TEMP_BLANK, 1, VIDEO_TEMP_BLANK + 1]));
    cut_everywhere(&s);
}

#[test]
fn a_snapshot_keeps_a_command_cut_by_a_context_switch() {
    // Context 0 is switched out five words into a GC load's thirteen, context 1 loads a clip, and context 0 sends the rest.
    let kick = |v| vec![(KICK as u32, v)];
    let packet = |token: u32, args: &[u32]| [kick(0x30000), plain(&[token]), kick(0x10000), plain(args), kick(0)].concat();
    let area = |n: u32| 0x1000_0500 + 0x10 * n;
    let stream = [
        plain(&[CONTEXT_INITIALISE, area(1), 0, 0x10000]),
        plain(&[CONTEXT_INITIALISE, area(0), 0, 0x10000]),
        plain(&[WINDOW_SYSTEM_GRAPHICS_CONTEXT_LOAD, 1, 2, 3, 4, 5]),
        packet(CONTEXT_DEACTIVATE, &[1]),
        packet(CONTEXT_IMAGE_LOAD, &[SAVE_AREA_MARKER, area(1), 0, 0xeded_eded]),
        plain(&[WINDOW_SYSTEM_CLIP_LOAD, 1, 0, 0, 0x500, 0x400]),
        packet(CONTEXT_DEACTIVATE, &[0]),
        packet(CONTEXT_IMAGE_LOAD, &[SAVE_AREA_MARKER, area(0), 0, 0xeded_eded]),
        plain(&[6, 7, 8, 9, 10, 11, 12, 13]),
    ]
    .concat();
    cut_everywhere(&stream);
}

#[test]
fn a_snapshot_mid_command_resumes_a_flash_write_and_a_swap_in() {
    // Flash operation 1, type 2 (the header), two words; then two swap-ins, each six words, a mode and a
    // reason: one of nothing, and one with its two words behind the mode.
    let mut s = token(EEPROM_OPERATION, &[1, 2, 2, 0xaaaa_5555, 0x5555_aaaa]);
    s.extend(token(PIPE_MEMORY_SWAP_IN, &[0, 0, 0, 1, 1, 0]));
    s.extend(plain(&[DMA_ADDR_TAG, REASON_SWAP]));
    s.extend(token(PIPE_MEMORY_SWAP_IN, &[0, 0, 2, 4, 1, 0]));
    s.extend(plain(&[u32::MAX, 0x1111, 0x2222, REASON_SWAP]));
    cut_everywhere(&s);
}

#[test]
fn a_snapshot_mid_command_resumes_an_open_primitive() {
    // A triangle: begin, a colour, three vertices.
    let mut s = Stores::new();
    let f = |v: f32| v.to_bits();
    s.extend(plain(&[BEGIN_PRIMITIVE_INDEPENDENT_TRIANGLES, SET_CURRENT_COLOUR_3_COMPONENTS_SINGLE_FLOAT, f(1.0), f(0.0), f(0.0)]));
    for (x, y) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0)] {
        s.extend(plain(&[SUBMIT_VERTEX_2_COMPONENTS_SINGLE_FLOAT, f(x), f(y)]));
    }
    s.extend(plain(&[END_OPEN_PRIMITIVE]));
    cut_everywhere(&s);
}

#[test]
fn a_snapshot_mid_command_resumes_a_list_call() {
    // The list, called as two ranges, sets the textport's colour to 9.
    let list = [1u32, 2, 9];
    let s = plain(&[EXECUTE_LIST_BY_LIST_DMA_REPEATED, 2, 0x2000, 1, 0x2004, 2]);
    let whole = cut_with(&s, 0..=s.len(), || {
        let k = board();
        let mut pipe = k.shared.pipe.lock();
        for (i, w) in list.iter().enumerate() {
            pipe.core.dma.list[0x2000 + 4 * i..][..4].copy_from_slice(&w.to_be_bytes());
        }
        drop(pipe);
        k
    });
    let mut text = Vec::new();
    whole.with_backend(|b| b.monitor(&["status"], &mut text)).unwrap();
    assert!(String::from_utf8(text).unwrap().contains("textport          colour 9 "), "the list ran");
}

/// A video command of a known length may be longer than the search for an unknown one's checksum goes.
#[test]
fn a_snapshot_deep_in_a_long_video_command_resumes_it() {
    // DiagCursorFromImage: 4107 words of data and their sum with the number.
    let mut words = vec![6u32];
    words.extend(1..=4107);
    words.push(words.iter().sum());
    cut_at(&token(DISPLAY_GENERATOR_REQUEST_CARRIER, &words), [1100, 4108]);
}

/// A reset during a swap-in leaves its count of words to come, which no later swap-in reads: it is no reason to
/// refuse the next snapshot.
#[test]
fn a_snapshot_after_a_reset_during_a_swap_in_loads() {
    let k = board();
    let mut s = token(PIPE_MEMORY_SWAP_IN, &[0, 0, 2, 4, 1, 0]);
    s.extend(plain(&[u32::MAX, 0x1111]));
    feed(&k, &s);
    crate::traits::Resettable::power_on(&*k);
    let (metadata, parts) = k.snapshot_parts().unwrap();
    board().restore_snapshot_parts(&metadata, &parts).unwrap();
}

/// A store that reaches a stopped board runs at the next stop, so the snapshot after it has it.
#[test]
fn a_store_to_a_stopped_board_is_in_the_snapshot() {
    let k = board();
    let before = k.snapshot_parts().unwrap();
    assert_eq!(k.bus_write(0x5c, 4, 0x3e_2210), BUS_OK);
    k.stop();
    let after = k.snapshot_parts().unwrap();
    assert!(after != before);
    let b = board();
    b.restore_snapshot_parts(&after.0, &after.1).unwrap();
    assert!(b.snapshot_parts().unwrap() == after);
}

/// The driver's watchdog reads the activity latch: a load puts it back as it was, set or clear.
#[test]
fn a_snapshot_keeps_the_activity_latch() {
    let latch = |k: &Kona| k.bus_read(u64::from(ACTIVITY), 4).1 as u32;
    let (idle, busy) = (board(), board());
    feed(&busy, &plain(&[1, TEXTPORT_SET_COLOUR, 9]));
    assert_eq!((latch(&idle), latch(&busy)), (0, ACTIVITY_BUS));
    let (was_idle, was_busy) = (idle.snapshot_parts().unwrap(), busy.snapshot_parts().unwrap());
    busy.restore_snapshot_parts(&was_idle.0, &was_idle.1).unwrap();
    idle.restore_snapshot_parts(&was_busy.0, &was_busy.1).unwrap();
    assert_eq!((latch(&idle), latch(&busy)), (ACTIVITY_BUS, 0));
}

/// The driver's cause access asks the pipe to post a waiting reason. A stop may come before it does, so the
/// restored board looks by itself once it runs.
#[test]
fn a_reason_waiting_in_a_snapshot_is_posted_after_the_load() {
    const REASON_PAGE: u64 = 0x30_0000;
    let f = Fixture::new();
    f.reason_page(REASON_PAGE);
    f.cmd(&[0x1f8, 0x103]);
    f.cmd(&[0x1dd, 0x777]);
    f.kona.stop();
    // The driver has read the first reason.
    f.host.put(REASON_PAGE, &(0x103u32 | 0xbad0_0000).to_be_bytes());
    let (metadata, parts) = f.kona.snapshot_parts().unwrap();
    let k = Kona::new(test_cfg(), f.host.clone(), f.host.clone(), test_status(), None).unwrap();
    k.restore_snapshot_parts(&metadata, &parts).unwrap();
    k.start();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while f.host.word(REASON_PAGE) != 0x777 {
        assert!(std::time::Instant::now() < end, "the reason still waits");
        std::thread::yield_now();
    }
    k.stop();
}

/// A context number past the table would index past it on the next command: the state is refused.
#[test]
fn a_saved_context_outside_the_table_is_refused() {
    let (a, b) = (board(), board());
    a.shared.pipe.lock().core.set_current(Some(9999));
    let (metadata, parts) = a.snapshot_parts().unwrap();
    assert!(b.restore_snapshot_parts(&metadata, &parts).unwrap_err().contains("outside the context table"));
}

/// The video state and the identity words are the display board's: another board refuses them by name, before
/// anything on it changes.
#[test]
fn a_snapshot_of_another_display_board_is_refused() {
    use crate::ident::DisplayBoard::{Dg5_2, Dg5_2Gvo, Dg5_8};
    let fitted = |display| {
        let host = TestHost::new();
        Kona::new(crate::KonaConfig::default().with_display(Some(display)), host.clone(), host, test_status(), None).unwrap()
    };
    for (from, into) in [(Dg5_2, Dg5_8), (Dg5_8, Dg5_2), (Dg5_2, Dg5_2Gvo)] {
        let a = fitted(from);
        feed(&a, &plain(&[1, TEXTPORT_SET_COLOUR, 9]));
        let (metadata, parts) = a.snapshot_parts().unwrap();
        let b = fitted(into);
        let before = b.snapshot_parts().unwrap();
        let error = b.restore_snapshot_parts(&metadata, &parts).unwrap_err();
        assert!([from, into].iter().all(|d| error.contains(&format!("{d:?}\\\""))), "{error}");
        assert!(b.snapshot_parts().unwrap() == before, "a refused load changed the board");
        fitted(from).restore_snapshot_parts(&metadata, &parts).unwrap();
    }
}

/// A state of another version is refused by name, and the board stays as it was.
#[test]
fn a_snapshot_of_another_state_version_is_refused() {
    let (a, b) = (board(), board());
    feed(&a, &plain(&[1, TEXTPORT_SET_COLOUR, 9]));
    let (metadata, parts) = a.snapshot_parts().unwrap();
    let before = b.snapshot_parts().unwrap();
    let own = format!("version = {}", crate::STATE_VERSION);
    for other in [crate::STATE_VERSION - 1, crate::STATE_VERSION + 1] {
        let found = format!("version = {other}");
        let error = b.restore_snapshot_parts(&metadata.replace(&own, &found), &parts).unwrap_err();
        assert!(error.contains(&found) && error.contains(&own), "{error}");
        assert!(b.snapshot_parts().unwrap() == before, "version {other} changed the board");
    }
    b.restore_snapshot_parts(&metadata, &parts).unwrap();
    assert!(b.snapshot_parts().unwrap() != before, "the parts it refused would have changed it");
}
