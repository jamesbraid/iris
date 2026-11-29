//! Timing, GPU selection and the result table shared by the engine workloads.

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sgi_engine::BoardEngine;
use sgi_gpu_core::{Gpu, GpuOptions};

/// How long a workload runs: it stops at `secs` of timed frames, but not before `min_frames`.
#[derive(Clone, Copy)]
pub struct Budget {
    pub secs: f64,
    pub warmup: usize,
    pub min_frames: usize,
    pub max_frames: usize,
}

impl Budget {
    pub fn new(secs: f64, quick: bool) -> Budget {
        if quick {
            Budget { secs: 0.0, warmup: 1, min_frames: 2, max_frames: 2 }
        } else {
            Budget { secs, warmup: 3, min_frames: 10, max_frames: 100_000 }
        }
    }
}

/// Which paths to measure.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Paths {
    Cpu,
    Gpu,
    Software,
    All,
}

/// One drawing path of an engine: the CPU or a GPU, named by its adapter.
#[derive(Clone)]
pub struct Path {
    pub label: String,
    pub gpu: Option<Arc<Gpu>>,
}

impl Path {
    pub fn cpu() -> Path {
        Path { label: "cpu".into(), gpu: None }
    }
}

/// The GPU paths `which` asks for that open on this host, through wgpu backend `backend` (`auto`, `vulkan`, `metal`, `dx12`). A host with no hardware adapter reports the
/// software one alone; a failure is a note, not a missing row.
pub fn gpu_paths(which: Paths, backend: &str) -> (Vec<Path>, Vec<String>) {
    let mut paths = Vec::new();
    let mut notes = Vec::new();
    for (want, software, tag) in [(matches!(which, Paths::Gpu | Paths::All), false, "gpu"), (matches!(which, Paths::Software | Paths::All), true, "sw")] {
        if !want {
            continue;
        }
        let opts = GpuOptions { software, backend: backend.into(), ..GpuOptions::default() };
        match Gpu::standalone(&opts) {
            Ok(g) => {
                // `software` only prefers a software adapter; the device type says whether it got one.
                let cpu = format!("{:?}", g.caps.device_type) == "Cpu";
                if !software && cpu {
                    notes.push(format!("no hardware adapter: the default adapter is {}", g.caps.adapter));
                    continue;
                }
                if software && !cpu {
                    notes.push(format!("{tag}: no software adapter (the software preference opened {})", g.caps.adapter));
                    continue;
                }
                let label = format!("{tag}:{}", g.caps.adapter.split(['(', ' ']).next().filter(|s| !s.is_empty()).unwrap_or("?"));
                notes.push(format!("{label} = {:?} {} ({:?}, {})", g.caps.backend, g.caps.adapter, g.caps.device_type, g.caps.driver));
                paths.push(Path { label, gpu: Some(g) });
            }
            Err(e) => notes.push(format!("{tag}: {}", e.chars().take(160).collect::<String>())),
        }
    }
    (paths, notes)
}

#[derive(Clone)]
pub struct Row {
    pub engine: &'static str,
    pub workload: String,
    pub path: String,
    pub frames: usize,
    pub fps: f64,
    pub p50_ms: f64,
    pub p99_ms: f64,
    /// The median time to draw and settle, before the picture is composed.
    pub draw_p50_ms: f64,
    /// How the frames were composed: `lent`, `copied`, or `-` if the workload never said.
    pub compose: &'static str,
}

impl Row {
    pub fn meets(&self, target_fps: f64) -> bool {
        self.fps >= target_fps
    }
}

/// How `show` got the picture out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Compose {
    Lent,
    Copied,
}

thread_local! {
    static COMPOSE: Cell<Option<Compose>> = const { Cell::new(None) };
}

/// Record how this thread's last frame was composed; `measure` reports it on the row.
pub fn note_compose(c: Compose) {
    COMPOSE.with(|n| n.set(Some(c)));
}

/// Compose head 0's picture the way the shell shows it: lent on the GPU engine and waited for, copied to the host
/// otherwise. A frame is not done until this returns. A GPU fault, or a compose of nothing, panics: it must never
/// count as a fast frame.
pub fn show<E: BoardEngine>(e: &mut E, gpu: Option<&Arc<Gpu>>, buf: &mut Vec<u32>) {
    if let Some(g) = gpu {
        match e.lend_frame(0) {
            Err(f) => panic!("lend_frame faulted: {}", f.0),
            Ok(Some(_lent)) => {
                g.wait(None).unwrap_or_else(|e| panic!("the GPU did not finish the frame: {e}"));
                note_compose(Compose::Lent);
                return;
            }
            Ok(None) => {}
        }
    }
    match e.scanout(0, buf) {
        Err(f) => panic!("scanout faulted: {}", f.0),
        Ok(None) => panic!("the display has no mode: nothing was composed"),
        Ok(Some(_)) => note_compose(Compose::Copied),
    }
}

/// The `p` quantile of an ascending series, in ms; 0 for an empty one.
pub fn percentile(sorted: &[Duration], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize].as_secs_f64() * 1e3
}

/// Run `frame` and report frames a second and the frame time's median and 99th percentile. `frame` does one
/// whole frame, composed, and returns the time its drawing took before the compose.
pub fn measure(engine: &'static str, workload: &str, path: &str, b: Budget, mut frame: impl FnMut() -> Duration) -> Row {
    COMPOSE.with(|n| n.set(None));
    for _ in 0..b.warmup {
        frame();
    }
    let (mut times, mut draws) = (Vec::new(), Vec::new());
    let start = Instant::now();
    while times.len() < b.max_frames && (times.len() < b.min_frames || start.elapsed().as_secs_f64() < b.secs) {
        let t = Instant::now();
        draws.push(frame());
        times.push(t.elapsed());
    }
    let compose = COMPOSE.with(|n| n.take()).map_or("-", |c| match c {
        Compose::Lent => "lent",
        Compose::Copied => "copied",
    });
    let total: Duration = times.iter().sum();
    let fps = if times.is_empty() || total.is_zero() { 0.0 } else { times.len() as f64 / total.as_secs_f64() };
    times.sort_unstable();
    draws.sort_unstable();
    Row {
        engine,
        workload: workload.into(),
        path: path.into(),
        frames: times.len(),
        fps,
        p50_ms: percentile(&times, 0.5),
        p99_ms: percentile(&times, 0.99),
        draw_p50_ms: percentile(&draws, 0.5),
        compose,
    }
}

pub fn print_table(rows: &[Row], target_fps: f64) {
    println!(
        "{:<8} {:<34} {:<14} {:<7} {:>7} {:>10} {:>10} {:>10} {:>10} {:<4}",
        "engine", "workload", "path", "compose", "frames", "fps", "p50 ms", "p99 ms", "draw p50", "ok"
    );
    for r in rows {
        println!(
            "{:<8} {:<34} {:<14} {:<7} {:>7} {:>10.1} {:>10.2} {:>10.2} {:>10.2} {:<4}",
            r.engine, r.workload, r.path, r.compose, r.frames, r.fps, r.p50_ms, r.p99_ms, r.draw_p50_ms,
            if r.meets(target_fps) { "ok" } else { "SLOW" }
        );
    }
}

fn json_line(r: &Row, target_fps: f64) -> String {
    format!(
        "{{\"engine\":\"{}\",\"workload\":\"{}\",\"path\":\"{}\",\"compose\":\"{}\",\"frames\":{},\"fps\":{:.2},\"p50_ms\":{:.3},\"p99_ms\":{:.3},\"draw_p50_ms\":{:.3},\"target_fps\":{},\"meets\":{}}}",
        r.engine, r.workload, r.path, r.compose, r.frames, r.fps, r.p50_ms, r.p99_ms, r.draw_p50_ms, target_fps, r.meets(target_fps)
    )
}

pub fn print_json(rows: &[Row], target_fps: f64) {
    for r in rows {
        println!("{}", json_line(r, target_fps));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIVE_FRAMES: Budget = Budget { secs: 0.0, warmup: 0, min_frames: 5, max_frames: 5 };

    #[test]
    fn percentile_uses_the_rounded_index() {
        let v: Vec<Duration> = (1..=100).map(Duration::from_millis).collect();
        assert_eq!(percentile(&v, 0.5), 51.0);
        assert_eq!(percentile(&v, 0.99), 99.0);
        assert_eq!(percentile(&[], 0.5), 0.0);
    }

    #[test]
    fn quick_budget_runs_two_frames() {
        let b = Budget::new(3.0, true);
        assert_eq!((b.warmup, b.min_frames, b.max_frames), (1, 2, 2));
    }

    #[test]
    fn measure_reports_how_the_frame_was_composed() {
        let r = measure("t", "w", "p", FIVE_FRAMES, || Duration::ZERO);
        assert_eq!((r.frames, r.compose), (5, "-"));
        let r = measure("t", "w", "p", FIVE_FRAMES, || {
            note_compose(Compose::Lent);
            Duration::ZERO
        });
        assert_eq!(r.compose, "lent");
        // The note does not leak into the next measurement.
        assert_eq!(measure("t", "w", "p", FIVE_FRAMES, || Duration::ZERO).compose, "-");
    }

    #[test]
    fn meets_is_inclusive_of_the_target() {
        let mut r = measure("t", "w", "p", FIVE_FRAMES, || Duration::ZERO);
        r.fps = 60.0;
        assert!(r.meets(60.0));
        assert!(!r.meets(60.1));
    }

    #[test]
    fn json_carries_compose_and_the_verdict() {
        let mut r = measure("t", "w", "p", FIVE_FRAMES, || {
            note_compose(Compose::Lent);
            Duration::ZERO
        });
        r.fps = 30.0;
        let j = json_line(&r, 60.0);
        assert!(j.contains("\"compose\":\"lent\""), "{j}");
        assert!(j.contains("\"target_fps\":60,\"meets\":false"), "{j}");
    }
}
