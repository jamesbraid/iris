//! `gfx-bench`: frames a second of each graphics engine on a fixed command stream, with no guest and no QEMU.
//! Flags, exit codes and columns: docs/graphics/README.md, "Frame-rate bench".

mod gr2;
mod harness;
mod kona;
mod mgras;
mod odyssey;

use std::collections::HashSet;
use std::process::Command;

use harness::{gpu_paths, print_json, print_table, Budget, Path, Paths, Row};

const ENGINES: [&str; 4] = ["mgras", "odyssey", "kona", "gr2"];
/// Marks the stderr line on which a worker reports its panic.
const FAULT_TAG: &str = "gfx-bench-fault: ";

/// The engine `name` asks for, `vpro` being the odyssey board's other name.
fn engine_name(name: &str) -> Option<&'static str> {
    let name = if name == "vpro" { "odyssey" } else { name };
    ENGINES.iter().copied().find(|e| *e == name)
}

fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panicked".into())
}

struct Args {
    engines: Vec<&'static str>,
    paths: Paths,
    backend: String,
    secs: f64,
    quick: bool,
    json: bool,
    target_fps: f64,
    require: bool,
    /// Set in a worker process: the one engine to run and report on stdout.
    worker: Option<&'static str>,
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut a = Args {
        engines: Vec::new(),
        paths: Paths::All,
        backend: "auto".into(),
        secs: 3.0,
        quick: false,
        json: false,
        target_fps: 60.0,
        require: false,
        worker: None,
    };
    let mut it = args.into_iter();
    while let Some(flag) = it.next() {
        let mut value = |what: &str| it.next().ok_or(format!("{flag} needs {what}"));
        let engine = |n: String| engine_name(&n).ok_or(format!("unknown engine {n}; valid: {} (vpro is odyssey)", ENGINES.join(", ")));
        match flag.as_str() {
            "--engine" => a.engines.push(engine(value("a name")?)?),
            "--worker" => a.worker = Some(engine(value("a name")?)?),
            "--paths" => {
                a.paths = match value("cpu, gpu, sw or all")?.as_str() {
                    "cpu" => Paths::Cpu,
                    "gpu" => Paths::Gpu,
                    "sw" => Paths::Software,
                    "all" => Paths::All,
                    p => return Err(format!("--paths {p}: want cpu, gpu, sw or all")),
                }
            }
            "--backend" => a.backend = value("a name")?,
            "--secs" => a.secs = value("seconds")?.parse().map_err(|_| "--secs wants a number")?,
            "--target-fps" => a.target_fps = value("a number")?.parse().map_err(|_| "--target-fps wants a number")?,
            "--quick" => a.quick = true,
            "--json" => a.json = true,
            "--require" => a.require = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(a)
}

/// The rows of engine `name` on the paths `a` asks for.
fn engine_rows(name: &str, a: &Args) -> Vec<Row> {
    // Test hook: make this engine fault, to check the table survives it.
    if std::env::var("GFX_BENCH_FAULT").as_deref() == Ok(name) {
        panic!("injected fault");
    }
    let b = Budget::new(a.secs, a.quick);
    if name == "gr2" {
        if matches!(a.paths, Paths::Cpu | Paths::All) {
            return gr2::run(b);
        }
        eprintln!("gfx-bench: gr2 has no GPU path");
        return Vec::new();
    }
    let (gpus, notes) = if a.paths == Paths::Cpu { (Vec::new(), Vec::new()) } else { gpu_paths(a.paths, &a.backend) };
    for n in &notes {
        eprintln!("gfx-bench: {n}");
    }
    let mut paths = Vec::new();
    if matches!(a.paths, Paths::Cpu | Paths::All) {
        paths.push(Path::cpu());
    }
    paths.extend(gpus);
    match name {
        "mgras" => mgras::run(b, &paths),
        "odyssey" => odyssey::run(b, &paths),
        _ => kona::run(b, &paths),
    }
}

/// Run one engine and print its rows for the parent; a panic reports itself on one stderr line first.
fn worker(name: &str, a: &Args) {
    std::panic::set_hook(Box::new(|i| {
        let at = i.location().map_or(String::new(), |l| format!(" ({}:{})", l.file(), l.line()));
        eprintln!("{FAULT_TAG}{}{at}", panic_message(i.payload()).replace('\n', " "));
    }));
    for r in engine_rows(name, a) {
        println!("{}", r.to_wire());
    }
}

struct Report {
    rows: Vec<Row>,
    /// Everything the worker printed that is not a row or its fault.
    chatter: Vec<String>,
    fault: Option<String>,
}

/// Run `name` in a child process: the release profile aborts on panic, so a fault can only be reported from outside.
fn run_worker(raw: &[String], name: &'static str) -> Report {
    let mut rep = Report { rows: Vec::new(), chatter: Vec::new(), fault: None };
    let out = std::env::current_exe().and_then(|exe| Command::new(exe).args(raw).args(["--worker", name]).output());
    let out = match out {
        Ok(o) => o,
        Err(e) => {
            rep.fault = Some(format!("cannot start the worker: {e}"));
            return rep;
        }
    };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        match Row::from_wire(name, line) {
            Some(r) => rep.rows.push(r),
            None => rep.chatter.push(line.into()),
        }
    }
    for line in String::from_utf8_lossy(&out.stderr).lines() {
        match line.strip_prefix(FAULT_TAG) {
            Some(m) => {
                rep.fault.get_or_insert(m.into());
            }
            None => rep.chatter.push(line.into()),
        }
    }
    if rep.fault.is_none() && !out.status.success() {
        rep.fault = Some(format!("the worker ended with {}", out.status));
    }
    rep
}

/// What a run asked for and measured no row of, if anything.
fn unmet_path(paths: Paths, rows: &[Row]) -> Option<&'static str> {
    let has = |kind: &str| rows.iter().any(|r| r.path.split(':').next() == Some(kind));
    match paths {
        Paths::Cpu if !has("cpu") => Some("cpu row"),
        Paths::Gpu if !has("gpu") => Some("gpu row"),
        Paths::Software if !has("sw") => Some("sw row"),
        Paths::All if rows.is_empty() => Some("row"),
        _ => None,
    }
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let a = parse(raw.clone()).unwrap_or_else(|e| {
        eprintln!("gfx-bench: {e}");
        std::process::exit(2);
    });
    if let Some(name) = a.worker {
        return worker(name, &a);
    }
    eprintln!(
        "gfx-bench: {} {}, {} cpus, {}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(1, |n| n.get()),
        if cfg!(debug_assertions) { "DEBUG build: the numbers mean nothing" } else { "release build" }
    );
    let (mut rows, mut faults, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
    for name in ENGINES.into_iter().filter(|n| a.engines.is_empty() || a.engines.contains(n)) {
        let rep = run_worker(&raw, name);
        for line in rep.chatter {
            if seen.insert(line.clone()) {
                eprintln!("{line}");
            }
        }
        rows.extend(rep.rows);
        faults.extend(rep.fault.map(|f| format!("FAULT {name}: {f}")));
    }
    if a.json {
        print_json(&rows, a.target_fps);
    } else {
        print_table(&rows, a.target_fps);
    }
    // A path the run asked for that gave nothing is a fault, as a failed GPU is: no empty table with exit 0.
    if faults.is_empty() {
        faults.extend(unmet_path(a.paths, &rows).map(|what| format!("FAULT paths: no {what} was measured")));
    }
    for f in &faults {
        eprintln!("{f}");
    }
    if !faults.is_empty() {
        std::process::exit(2);
    }
    if a.require && rows.iter().any(|r| !r.meets(a.target_fps)) {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::catch_unwind;

    fn args(s: &str) -> Result<Args, String> {
        parse(s.split_whitespace().map(String::from))
    }

    fn row(path: &str) -> Row {
        Row { engine: "t", workload: "w".into(), path: path.into(), frames: 1, fps: 1.0, p50_ms: 1.0, p99_ms: 1.0, draw_p50_ms: 1.0, compose: "-" }
    }

    #[test]
    fn engine_names_normalise_and_reject() {
        assert_eq!(engine_name("vpro"), Some("odyssey"));
        assert_eq!(engine_name("gr2"), Some("gr2"));
        assert_eq!(engine_name("gl"), None);
    }

    #[test]
    fn bad_arguments_are_errors_not_panics() {
        for bad in ["--paths bogus", "--frobnicate", "--engine", "--engine gl", "--secs x", "--paths"] {
            assert!(args(bad).is_err(), "{bad}");
        }
        let a = args("--engine vpro --paths sw --quick --require").unwrap();
        assert_eq!((a.engines, a.paths == Paths::Software, a.quick, a.require), (vec!["odyssey"], true, true, true));
    }

    #[test]
    fn a_run_wants_a_row_of_each_asked_path() {
        assert_eq!(unmet_path(Paths::Gpu, &[]), Some("gpu row"));
        assert_eq!(unmet_path(Paths::Gpu, &[row("cpu")]), Some("gpu row"));
        assert_eq!(unmet_path(Paths::Gpu, &[row("gpu:NVIDIA")]), None);
        assert_eq!(unmet_path(Paths::Software, &[row("gpu:llvmpipe")]), Some("sw row"));
        assert_eq!(unmet_path(Paths::All, &[]), Some("row"));
        assert_eq!(unmet_path(Paths::All, &[row("cpu")]), None);
    }

    #[test]
    fn panic_payloads_become_messages() {
        let s = catch_unwind(|| panic!("static")).unwrap_err();
        let f = catch_unwind(|| panic!("{}", String::from("formatted"))).unwrap_err();
        assert_eq!((panic_message(&*s).as_str(), panic_message(&*f).as_str()), ("static", "formatted"));
    }
}
