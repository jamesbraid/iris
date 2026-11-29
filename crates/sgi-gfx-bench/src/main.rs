//! `gfx-bench`: frames a second of each graphics engine on a fixed command stream, with no guest and no QEMU.
//!
//!     cargo run --release -p sgi-gfx-bench -- [--engine mgras|odyssey|kona|gr2]... [--paths cpu|gpu|sw|all]
//!         [--backend auto|vulkan|metal|dx12] [--secs N] [--quick] [--json] [--target-fps N] [--require]
//!
//! Exit 2 if an engine faulted (its message follows the table), else 1 if `--require` and a row missed the target.

mod gr2;
mod harness;
mod kona;
mod mgras;
mod odyssey;

use std::panic::{catch_unwind, AssertUnwindSafe};

use harness::{gpu_paths, print_json, print_table, Budget, Path, Paths, Row};

const ENGINES: [&str; 4] = ["mgras", "odyssey", "kona", "gr2"];

/// The engine `name` asks for, `vpro` being the odyssey board's other name.
fn engine_name(name: &str) -> Option<&'static str> {
    let name = if name == "vpro" { "odyssey" } else { name };
    ENGINES.iter().copied().find(|e| *e == name)
}

fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panicked".into())
}

fn main() {
    let (mut engines, mut paths, mut secs, mut quick, mut json, mut backend) = (Vec::new(), Paths::All, 3.0, false, false, String::from("auto"));
    let (mut target_fps, mut require) = (60.0_f64, false);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--engine" => {
                let n = args.next().expect("--engine NAME");
                match engine_name(&n) {
                    Some(e) => engines.push(e),
                    None => {
                        eprintln!("gfx-bench: unknown engine {n}; valid: {} (vpro is odyssey)", ENGINES.join(", "));
                        std::process::exit(2);
                    }
                }
            }
            "--paths" => {
                paths = match args.next().expect("--paths cpu|gpu|sw|all").as_str() {
                    "cpu" => Paths::Cpu,
                    "gpu" => Paths::Gpu,
                    "sw" => Paths::Software,
                    "all" => Paths::All,
                    p => panic!("--paths {p}"),
                }
            }
            "--backend" => backend = args.next().expect("--backend NAME"),
            "--secs" => secs = args.next().and_then(|s| s.parse().ok()).expect("--secs N"),
            "--quick" => quick = true,
            "--json" => json = true,
            "--target-fps" => target_fps = args.next().and_then(|s| s.parse().ok()).expect("--target-fps N"),
            "--require" => require = true,
            other => panic!("unknown argument {other}"),
        }
    }
    eprintln!(
        "gfx-bench: {} {}, {} cpus, {}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(1, |n| n.get()),
        if cfg!(debug_assertions) { "DEBUG build: the numbers mean nothing" } else { "release build" }
    );
    let b = Budget::new(secs, quick);
    let want = |n: &str| engines.is_empty() || engines.contains(&n);
    let (mut all, notes) = if paths == Paths::Cpu { (Vec::new(), Vec::new()) } else { gpu_paths(paths, &backend) };
    for n in &notes {
        eprintln!("gfx-bench: {n}");
    }
    let mut with_cpu = Vec::new();
    if matches!(paths, Paths::Cpu | Paths::All) {
        with_cpu.push(Path::cpu());
    }
    with_cpu.append(&mut all);

    let (mut rows, mut faults) = (Vec::new(), Vec::new());
    for name in ENGINES {
        if !want(name) {
            continue;
        }
        let run = catch_unwind(AssertUnwindSafe(|| -> Vec<Row> {
            match name {
                "mgras" => mgras::run(b, &with_cpu),
                "odyssey" => odyssey::run(b, &with_cpu),
                "kona" => kona::run(b, &with_cpu),
                _ => gr2::run(b),
            }
        }));
        match run {
            Ok(r) => rows.extend(r),
            Err(p) => faults.push(format!("FAULT {name}: {}", panic_message(&*p))),
        }
    }
    if json {
        print_json(&rows, target_fps);
    } else {
        print_table(&rows, target_fps);
    }
    for f in &faults {
        eprintln!("{f}");
    }
    if !faults.is_empty() {
        std::process::exit(2);
    }
    if require && rows.iter().any(|r| !r.meets(target_fps)) {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_names_normalise_and_reject() {
        assert_eq!(engine_name("vpro"), Some("odyssey"));
        assert_eq!(engine_name("gr2"), Some("gr2"));
        assert_eq!(engine_name("gl"), None);
    }

    #[test]
    fn panic_payloads_become_messages() {
        let s = catch_unwind(|| panic!("static")).unwrap_err();
        let f = catch_unwind(|| panic!("{}", String::from("formatted"))).unwrap_err();
        assert_eq!((panic_message(&*s).as_str(), panic_message(&*f).as_str()), ("static", "formatted"));
    }
}
