//! Cost of the HQ2 thread's wait for work: `PARK_PATTERN=xterm|mid|sparse|read|pixread PARK_SECS=3
//! cargo test --release -p sgi-gr2 --test park_bench -- --ignored --nocapture`. Prints one JSON line.

use crate::engine::support;

use sgi_engine::{BoardEngine, Idle, Write};
use crate::hq2;
use crate::variant::Gr2Variant;
use std::time::{Duration, Instant};
use crate::engine::support::*;

/// The consumer thread's on-CPU nanoseconds and voluntary switches: `/proc` schedstat and status.
fn hq2_thread() -> (u64, u64) {
    for ent in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        let p = ent.path();
        if std::fs::read_to_string(p.join("comm")).map_or(false, |c| c.trim() == "GR2-HQ2") {
            let cpu = std::fs::read_to_string(p.join("schedstat")).unwrap();
            let cpu: u64 = cpu.split_whitespace().next().unwrap().parse().unwrap();
            let st = std::fs::read_to_string(p.join("status")).unwrap();
            let vol = st.lines().find_map(|l| l.strip_prefix("voluntary_ctxt_switches:")).unwrap().trim().parse().unwrap();
            return (cpu, vol);
        }
    }
    panic!("no GR2-HQ2 thread");
}

fn spin_until(t: Instant) {
    while Instant::now() < t {
        std::hint::spin_loop();
    }
}

fn pct(v: &mut Vec<u64>, p: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[((v.len() - 1) as f64 * p) as usize]
}

#[test]
#[ignore]
fn park_bench() {
    let pat = std::env::var("PARK_PATTERN").unwrap_or_else(|_| "xterm".into());
    let secs: f64 = std::env::var("PARK_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(3.0);
    // (words per burst, ns between words, ns idle after a burst)
    let (burst, gap, idle) = match pat.as_str() {
        "xterm" => (1500u32, 3_000u64, 2_000_000u64),
        "mid" => (8, 3_000, 60_000),
        "sparse" => (1, 0, 200_000),
        "read" => (4, 3_000, 300_000),
        "pixread" => (1, 0, 300_000),
        p => panic!("pattern {p}"),
    };
    let mut rig = Rig::new(Gr2Variant::Xz);
    if pat == "pixread" {
        rig.cmd(hq2::X2D_SESSION_START, 0);
        rig.cmd(hq2::X2D_PLANE_SELECT, 0x1009);
        rig.cmd(hq2::X2D_FG_ALU, 0);
        for v in [0xff, 3, 0] {
            rig.data(v);
        }
        rig.idle();
    }
    std::thread::sleep(Duration::from_millis(50));
    let (cpu0, vol0) = hq2_thread();
    let (mut store, mut tail, mut waitl) = (Vec::new(), Vec::new(), Vec::new());
    let mut words = 0u64;
    let start = Instant::now();
    let end = start + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        if pat == "pixread" {
            // The kernel's pixel read: request through the FIFO, then wait for FIN2 on the version register.
            rig.w32(0x6a04c, 0);
            rig.cmd(hq2::PIXDMA_FROM_SCREEN, 100);
            for v in [50, 6, 2, 2, 0] {
                rig.cmd(0, v);
            }
            let last = Instant::now();
            rig.cmd(0, 0);
            words += 7;
            while rig.r32(0x6a040) & 2 == 0 {}
            waitl.push(last.elapsed().as_nanos() as u64);
            let mut buf = [0u32; 8];
            while rig.e.pull_words(0x6a068, &mut buf) != 0 {}
            spin_until(Instant::now() + Duration::from_nanos(idle));
            continue;
        }
        let mut next = Instant::now();
        for _ in 0..burst {
            let t0 = Instant::now();
            while rig.e.try_store(0x40000 + 4 * hq2::PUC_COLOR, 32, 1) != Write::Done {
                std::hint::spin_loop();
            }
            let t1 = Instant::now();
            store.push((t1 - t0).as_nanos() as u64);
            words += 1;
            next += Duration::from_nanos(gap);
            spin_until(next);
        }
        let last = Instant::now();
        if pat == "read" {
            // The shell's wait for a result: what a held read does.
            while rig.e.wait_idle(rig.now, 1_000_000) == Idle::Working {}
            waitl.push(last.elapsed().as_nanos() as u64);
        } else {
            while !rig.e.board().idle() {
                std::hint::spin_loop();
            }
            tail.push(last.elapsed().as_nanos() as u64);
        }
        spin_until(Instant::now() + Duration::from_nanos(idle));
    }
    let wall = start.elapsed().as_secs_f64();
    let (cpu1, vol1) = hq2_thread();
    let cpu = (cpu1 - cpu0) as f64;
    let mean = store.iter().sum::<u64>() as f64 / store.len().max(1) as f64;
    println!(
        "{{\"pattern\":\"{pat}\",\"words\":{words},\"wall_s\":{wall:.2},\"hq2_cpu_pct\":{:.1},\"hq2_ns_per_word\":{:.0},\"switches\":{},\"store_mean_ns\":{mean:.0},\"store_p99_ns\":{},\"store_p999_ns\":{},\"store_max_ns\":{},\"tail_p50_us\":{:.1},\"tail_p99_us\":{:.1},\"wait_p50_us\":{:.1},\"wait_p99_us\":{:.1}}}",
        100.0 * cpu / (wall * 1e9),
        cpu / words as f64,
        vol1 - vol0,
        pct(&mut store.clone(), 0.99),
        pct(&mut store.clone(), 0.999),
        store.iter().max().copied().unwrap_or(0),
        pct(&mut tail, 0.5) as f64 / 1e3,
        pct(&mut tail, 0.99) as f64 / 1e3,
        pct(&mut waitl, 0.5) as f64 / 1e3,
        pct(&mut waitl, 0.99) as f64 / 1e3,
    );
}
