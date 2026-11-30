//! Run the engine on an idle-trace capture: at every block start where interrupts are on, ask
//! for a proof from the registers and memory the trace recorded, under each set of rules.
//!
//!     cargo run --release -p idle-detect --example replay_trace -- TRACE [SKIP_BLOCKS] [PLANT...]
//!
//! The format and what the anchor's memory holds are described in `tests/common/trace.rs`.
//! A `PLANT` is `PA:SIZE:VALUE` (hex, big-endian value): written over the anchor's memory
//! before each proof, to show the answer follows the memory. `SKIP_BLOCKS` (default 400)
//! skips the first passes, whose stores hit bytes the capture has not shown yet.

#[path = "../tests/common/trace.rs"]
mod trace;

fn hex(s: &str) -> u64 {
    u64::from_str_radix(s.trim_start_matches("0x"), 16).unwrap()
}

fn main() {
    let mut a = std::env::args().skip(1);
    let path = a.next().expect("trace path");
    let skip: usize = a.next().map_or(400, |s| s.parse().unwrap());
    let plants: Vec<trace::Plant> = a
        .map(|p| {
            let f: Vec<&str> = p.split(':').collect();
            (hex(f[0]), f[1].parse().unwrap(), hex(f[2]))
        })
        .collect();
    let text = std::fs::read_to_string(&path).expect("read trace");
    let sum = trace::replay(&text, skip, &plants);
    println!(
        "anchors judged: {} (blocks seen {}, first {skip} skipped)",
        sum.anchors, sum.blocks
    );
    for ((rules, out), n) in &sum.outcomes {
        println!("{rules:<10} {n:>6}  {out}");
    }
    for ((rules, pc), n) in &sum.parked_pcs {
        println!("parked {rules:<10} anchor {pc:#x} x{n}");
    }
    if let Some((lo, hi)) = sum.inputs {
        println!("park inputs under both rules: {lo} to {hi} words");
    }
}
