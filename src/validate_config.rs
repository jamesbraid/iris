//! `iris --validate`: look over a configuration without starting the machine.
//!
//! [`MachineConfig::validate`] answers whether the settings agree with each
//! other. This adds what only the host can say: that the files the machine
//! will open are there, that the directories it will write into exist, and
//! that two listeners are not asked for the same port. Nothing is built, bound
//! or opened, so it is safe next to a running iris and needs no display or
//! sound device.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::config::{MachineConfig, MachineProfile, Problem, ProblemCode as C, ScsiKind, DEFAULT_PROM};
use crate::dev::serial_host::End;
use crate::devices::DeviceModel;

fn missing_file(what: &str, key: &str, path: &str, problems: &mut Vec<Problem>) {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() => {}
        Ok(_) => problems.push(Problem::new(C::MissingFile, key, format!("{what} {path} is not a file"))),
        Err(e) => problems.push(Problem::new(C::MissingFile, key, format!("{what} {path}: {e}"))),
    }
}

fn missing_dir(what: &str, key: &str, path: &str, problems: &mut Vec<Problem>) {
    match std::fs::metadata(path) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => problems.push(Problem::new(C::MissingDirectory, key, format!("{what} {path} is not a directory"))),
        Err(e) => problems.push(Problem::new(C::MissingDirectory, key, format!("{what} {path}: {e}"))),
    }
}

/// A file iris will create must have a directory to go in.
fn missing_parent(what: &str, key: &str, path: &str, problems: &mut Vec<Problem>) {
    let parent = match Path::new(path).parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => return,
    };
    if !parent.is_dir() {
        problems.push(Problem::new(C::MissingDirectory, key, format!("{what} {path}: directory {} does not exist", parent.display())));
    }
}

/// What the machine would warn about and carry on: an audio card placed
/// with `no_audio` set.
pub fn warnings(cfg: &MachineConfig) -> Vec<Problem> {
    let mut warnings = Vec::new();
    if cfg.has_device("ice1724") && cfg.no_audio {
        warnings.push(Problem::new(C::NoAudio, "no_audio", crate::devices::AUDIO_WITH_NO_AUDIO));
    }
    warnings
}

/// Everything wrong with `cfg`; empty when it would run.
pub fn problems(cfg: &MachineConfig) -> Vec<Problem> {
    let mut problems = Vec::new();
    if let Err(e) = cfg.check() {
        problems.push(e);
    }
    let profile = cfg.machine.profile;

    // The PROM: one the user named must be there. Left at the default, or "(embedded)",
    // the machine runs the PROM built into iris.
    if cfg.prom != DEFAULT_PROM && !crate::dev::prom_image::is_embedded_keyword(&cfg.prom) {
        missing_file("prom", "prom", &cfg.prom, &mut problems);
    }

    let placement = crate::topology::DevicePlacement::lenient(cfg, &cfg.devices);
    for (i, d) in cfg.devices.iter().enumerate() {
        let (Some(dev), Some(at)) = (d.device.scsi(), placement.at(i)) else { continue };
        let what = format!("{} at {at}", d.device.spec().name);
        let path_key = format!("devices[{i}].path");
        match dev.kind() {
            ScsiKind::Daynaport => {}
            ScsiKind::Cdrom => {
                if !dev.path.is_empty() {
                    missing_file(&what, &path_key, &dev.path, &mut problems);
                }
                for disc in &dev.discs {
                    missing_file(&format!("{what} disc"), &format!("devices[{i}].discs"), disc, &mut problems);
                }
            }
            ScsiKind::Disk if dev.path.is_empty() => problems.push(Problem::new(C::MissingFile, path_key, format!("{what}: a disk needs a path"))),
            ScsiKind::Disk if dev.scratch => missing_parent(&format!("{what} scratch volume"), &path_key, &dev.path, &mut problems),
            ScsiKind::Disk => missing_file(&what, &path_key, &dev.path, &mut problems),
        }
        if let Some(diff) = &dev.chd_diff_path {
            missing_parent(&format!("{what} chd_diff_path"), &format!("devices[{i}].chd_diff_path"), diff, &mut problems);
        }
    }

    if profile == MachineProfile::O2Ip32 {
        if let Err((key, e)) = crate::ip32_machine::check_files(cfg) {
            problems.push(Problem::new(C::WrongSize, key, e));
        }
    }
    if let Some(path) = &cfg.load_elf {
        missing_file("load_elf", "load_elf", path, &mut problems);
    }
    if let Some(nfs) = &cfg.nfs {
        missing_dir("nfs.shared_dir", "nfs.shared_dir", &nfs.shared_dir, &mut problems);
    }
    for (what, dir) in [("network.tftp_dir", &cfg.network.tftp_dir), ("network.rsh_dir", &cfg.network.rsh_dir)] {
        if let Some(dir) = dir {
            missing_dir(what, what, dir, &mut problems);
        }
    }

    if let Some(path) = &cfg.serial_log {
        missing_parent("serial_log", "serial_log", path, &mut problems);
    }

    // TCP ports iris listens on. A port two of them share leaves the second
    // without its listener (a console or the monitor), which a run only says
    // on stderr. A serial line's Unix sockets and logs need a directory, and each socket one line.
    let same = |key: &str, port| (key.to_string(), key.to_string(), port);
    let mut ports = vec![same("monitor_port", cfg.monitor_port.unwrap_or(crate::monitor::DEFAULT_PORT))];
    if let Some(gdb) = cfg.gdb_port {
        ports.push(same("gdb_port", gdb));
    }
    let l1 = |p: Option<u16>| same("machine.l1_port", p.unwrap_or(8882));
    match cfg.machine.profile {
        MachineProfile::FuelIp34 => ports.push(l1(cfg.fuel.l1_port)),
        MachineProfile::TezroIp53 => ports.push(l1(cfg.tezro.l1_port)),
        MachineProfile::Origin3200Ip35 | MachineProfile::Onyx3000Ip35 => ports.push(l1(cfg.ip35_section().l1_port)),
        _ => {}
    }
    let mut sockets: BTreeMap<String, String> = BTreeMap::new();
    for (d, at) in placement.placed() {
        let DeviceModel::Serial(line) = &d.device else { continue };
        let what = format!("serial at {at}");
        // A default listener has no entry, so no key.
        let entry = (0..cfg.devices.len()).find(|&i| placement.at(i) == Some(at));
        let key = entry.map_or(String::new(), |i| format!("devices[{i}].backend"));
        // Under `--ci` no default end listens on its port (the console has none, the others take any free one).
        for end in crate::dev::serial_host::ends(&line.backend).unwrap_or_default() {
            match end {
                End::Tcp(port) if !(d.default && cfg.ci) => ports.push((what.clone(), key.clone(), port)),
                End::Unix(path) => {
                    missing_parent(&what, &key, &path, &mut problems);
                    if let Some(other) = sockets.insert(path.clone(), what.clone()) {
                        problems.push(Problem::new(C::Clash, &key, format!("{what} and {other} both name {path}")));
                    }
                }
                End::Log(path) => missing_parent(&what, &key, &path, &mut problems),
                End::Tcp(_) => {}
            }
        }
    }
    let virtio = cfg.devices.iter().find_map(|d| match &d.device {
        crate::devices::DeviceModel::VirtioSerial(v) => Some(v),
        _ => None,
    }).unwrap_or(&cfg.virtio_serial);
    if virtio.enabled {
        let default = [crate::dev::virtio::console::DEFAULT_TCP_PORT];
        let tcp = virtio.ports.iter().filter_map(|p| p.tcp_port);
        ports.extend(if virtio.ports.is_empty() { default.to_vec() } else { tcp.collect() }.into_iter().map(|p| ("virtio_serial tcp_port".to_string(), "devices".to_string(), p)));
    }
    ports.extend(cfg.port_forward.iter().filter(|f| f.proto == crate::config::ForwardProto::Tcp).map(|f| ("port_forward host_port".to_string(), "port_forward".to_string(), f.host_port)));
    let mut seen: BTreeMap<u16, (String, String)> = BTreeMap::new();
    for (setting, key, port) in ports {
        if port == 0 {
            continue;
        }
        if let Some((other, other_key)) = seen.insert(port, (setting.clone(), key.clone())) {
            problems.push(Problem::new(C::Clash, key, format!("{setting} and {other} both use port {port}")).or_key(&other_key));
        }
    }
    problems
}

/// What `iris --validate --json` prints. The version goes up when a key goes or changes meaning; keys and codes may be added.
#[derive(Serialize)]
struct Report<'a> {
    schema: u32,
    config: &'a str,
    /// Null when the file did not read.
    machine: Option<&'static str>,
    ok: bool,
    problems: Vec<Problem>,
    warnings: Vec<Problem>,
}

/// Report the check for `iris --validate`: `problems` and the warnings of the config at `path` (none if it did not read), or that
/// it is fine. Returns the process exit status.
pub fn report(path: &str, cfg: Option<&MachineConfig>, problems: Vec<Problem>, json: bool) -> i32 {
    let warnings = cfg.map(warnings).unwrap_or_default();
    let ok = problems.is_empty();
    if json {
        let report = Report { schema: 1, config: path, machine: cfg.map(|c| c.machine.profile.name()), ok, problems, warnings };
        println!("{}", serde_json::to_string_pretty(&report).expect("a report serializes"));
        return i32::from(!ok);
    }
    for w in warnings {
        eprintln!("Warning: {}", w.message);
    }
    for p in &problems {
        eprintln!("Configuration error: {}", p.message);
    }
    if let (true, Some(cfg)) = (ok, cfg) {
        println!("iris: {path}: ok ({})", cfg.machine.profile.label());
    }
    i32::from(!ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::banks_from4;

    /// The problems' messages.
    fn problems(cfg: &MachineConfig) -> Vec<String> {
        super::problems(cfg).into_iter().map(|p| p.message).collect()
    }

    fn report(path: &str, cfg: &MachineConfig) -> i32 {
        super::report(path, Some(cfg), super::problems(cfg), false)
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("iris-check-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn file(dir: &Path, name: &str) -> String {
        let path = dir.join(name);
        std::fs::write(&path, b"x").unwrap();
        path.to_string_lossy().into_owned()
    }

    /// An Octane whose PROM, disk and CD image are there checks clean.
    #[test]
    fn a_good_config_has_no_problems() {
        let d = dir("good");
        let text = format!(
            "prom = {:?}\nbanks = [128, 0, 0, 0]\nserial_log = {:?}\n[machine]\nprofile = \"octane_ip30\"\ncpu = \"r10000\"\ncpus = 2\n\
             [scsi.1]\npath = {:?}\n[scsi.4]\ncdrom = true\n",
            file(&d, "prom"), d.join("console.log"), file(&d, "disk"));
        let cfg_path = d.join("octane.toml");
        std::fs::write(&cfg_path, text).unwrap();
        let cfg = MachineConfig::try_load(cfg_path.to_str().unwrap()).unwrap();
        assert_eq!(problems(&cfg), Vec::<String>::new());
        assert_eq!(report("octane.toml", &cfg), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The defaults want the disk and CD image iris.toml would name, and
    /// nothing else: the Indy has its PROM built in. A config file that is
    /// not there is the defaults, as for a run.
    #[test]
    fn the_defaults_need_only_their_disk_images() {
        let d = dir("defaults");
        let cfg = MachineConfig::try_load(d.join("absent.toml").to_str().unwrap()).unwrap();
        let wanted = problems(&cfg);
        // (Both are there if the test is run beside such files.)
        assert!(wanted.iter().all(|p| p.starts_with("hdd at hpc3/c0/t1 scsi1.raw") || p.starts_with("cdrom at hpc3/c0/t4 cdrom4.iso")), "{wanted:?}");
        let mut cfg = cfg;
        cfg.devices.clear();
        assert!(problems(&cfg).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Text that is not a configuration, or has a key iris does not know, is
    /// an error that names the file.
    #[test]
    fn a_file_that_does_not_parse_is_an_error() {
        let d = dir("parse");
        let path = d.join("bad.toml");
        std::fs::write(&path, "scale = \n").unwrap();
        assert!(MachineConfig::try_load(path.to_str().unwrap()).unwrap_err().contains("failed to parse"));
        std::fs::write(&path, "no_such_key = 1\n").unwrap();
        assert!(MachineConfig::try_load(path.to_str().unwrap()).unwrap_err().contains("no_such_key"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Settings that disagree, files that are not there and ports used twice
    /// are each reported, together.
    #[test]
    fn a_bad_config_lists_every_problem() {
        let d = dir("bad");
        let mut cfg = MachineConfig::default();
        cfg.machine.profile = MachineProfile::OctaneIp30;
        cfg.machine.cpu = Some("r4400".into());
        cfg.banks = banks_from4([128, 0, 0, 0]);
        cfg.prom = d.join("no-prom").to_string_lossy().into_owned();
        cfg.devices.clear();
        cfg.set_disk(1, toml::from_str(&format!("path = {:?}", d.join("no-disk").to_str().unwrap())).unwrap());
        cfg.set_disk(2, toml::from_str("path = \"\"").unwrap());
        cfg.serial_log = Some(d.join("nowhere").join("log").to_string_lossy().into_owned());
        cfg.monitor_port = Some(8880);
        let all = problems(&cfg).join("\n");
        for want in [
            "SGI Octane (IP30) takes [machine] cpu = ",
            "prom ",
            "hdd at xio15/pci0/0/t1 ",
            "hdd at xio15/pci0/0/t2: a disk needs a path",
            "serial_log ",
            "directory ",
            "serial at serial1 and monitor_port both use port 8880",
        ] {
            assert!(all.contains(want), "no {want:?} in:\n{all}");
        }
        assert_eq!(report("bad.toml", &cfg), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A serial entry's TCP port, even a default one, joins the clash check, and each Unix socket has one line.
    #[test]
    fn the_serial_ports_join_the_clash_check() {
        let load = |text: &str| MachineConfig::from_toml_str(&format!("[machine]\nprofile = \"tezro_ip53\"\nl1_port = 8880\n{text}")).unwrap();
        let mut cfg = load("");
        assert!(problems(&cfg).iter().any(|p| p == "serial at serial1 and machine.l1_port both use port 8880"), "{:?}", problems(&cfg));
        cfg.tezro.l1_port = None;
        assert!(!problems(&cfg).iter().any(|p| p.contains("both use port")), "{:?}", problems(&cfg));
        cfg.ci = true;
        cfg.monitor_port = Some(8881);
        assert!(!problems(&cfg).iter().any(|p| p.contains("both use port")), "under --ci no default end listens: {:?}", problems(&cfg));
        cfg.ci = false;
        cfg.monitor_port = None;
        cfg.virtio_serial.enabled = true;
        cfg.devices.push(crate::devices::ConfiguredDevice::from_arg("serial@serial1,backend=tcp:8890").unwrap());
        assert!(problems(&cfg).iter().any(|p| p.starts_with("virtio_serial tcp_port and serial at")), "{:?}", problems(&cfg));
        cfg.devices = ["serial@serial1", "serial@serial2"].map(|d| crate::devices::ConfiguredDevice::from_arg(&format!("{d},backend=unix:/nowhere/x.sock")).unwrap()).into();
        let all = problems(&cfg).join("\n");
        assert!(all.contains("both name /nowhere/x.sock") && all.contains("directory /nowhere does not exist"), "{all}");
    }

    /// A `prom` the user names must be there, on every machine; "(embedded)" and the
    /// default ask for the built-in PROM.
    #[test]
    fn a_named_prom_must_exist() {
        let mut cfg = MachineConfig::default();
        cfg.devices.clear();
        cfg.prom = "no-such-prom.bin".into();
        assert!(problems(&cfg).iter().any(|p| p.starts_with("prom ")), "{:?}", problems(&cfg));
        assert_eq!(report("indy.toml", &cfg), 1);
        cfg.machine.profile = MachineProfile::OctaneIp30;
        cfg.machine.cpu = Some("r10000".into());
        cfg.banks = banks_from4([128, 0, 0, 0]);
        assert!(problems(&cfg).iter().any(|p| p.starts_with("prom ")));
        cfg.prom = "(embedded)".into();
        assert!(problems(&cfg).is_empty(), "{:?}", problems(&cfg));
    }

    /// The audio card with `no_audio` set is present and silent; that
    /// is worth saying, and not an error.
    #[test]
    fn the_tezro_audio_card_with_no_audio_is_a_warning() {
        let mut cfg = MachineConfig::default();
        cfg.machine.profile = MachineProfile::TezroIp53;
        cfg.set_device("ice1724", true);
        assert!(warnings(&cfg).is_empty());
        cfg.no_audio = true;
        assert!(warnings(&cfg).iter().any(|w| w.message.contains("plays to nowhere")), "{:?}", warnings(&cfg));
        cfg.set_device("ice1724", false);
        assert!(warnings(&cfg).is_empty());
    }

    /// A scratch volume only needs its directory and an empty CD-ROM tray is
    /// fine; a PROM that is named and missing is a problem on an Octane.
    #[test]
    fn scratch_volumes_and_empty_trays_are_accepted() {
        let d = dir("lenient");
        let mut cfg = MachineConfig::default();
        cfg.machine.profile = MachineProfile::OctaneIp30;
        cfg.machine.cpu = Some("r10000".into());
        cfg.banks = banks_from4([128, 0, 0, 0]);
        cfg.prom = d.join("absent-prom").to_string_lossy().into_owned();
        assert!(problems(&cfg).iter().any(|p| p.starts_with("prom ")), "{:?}", problems(&cfg));
        cfg.devices.clear();
        cfg.set_disk(1, toml::from_str(&format!("scratch = true\npath = {:?}", d.join("scratch.img").to_str().unwrap())).unwrap());
        cfg.set_disk(4, toml::from_str("cdrom = true").unwrap());
        cfg.prom = file(&d, "prom");
        assert_eq!(problems(&cfg), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Each problem has a code and names the key at fault, whether the settings, the host's files or two listeners are wrong.
    #[test]
    fn each_problem_has_a_code_and_its_key() {
        let of = |text: &str| -> Vec<(C, String)> {
            let mut cfg = MachineConfig::from_toml_str(text).unwrap();
            let _ = cfg.resolve_slots();
            super::problems(&cfg).into_iter().map(|p| (p.code, p.key)).collect()
        };
        let octane = "devices = []\n[machine]\nprofile = \"octane_ip30\"\n";
        for (text, code, key) in [
            (format!("prom = \"/no/prom\"\n{octane}"), C::MissingFile, "prom"),
            (format!("banks = [128, 0, 128]\n{octane}"), C::Memory, "banks[1]"),
            (format!("{octane}cpus = 3\n"), C::InvalidValue, "machine.cpus"),
            (format!("{octane}cpu = \"r4400\"\n"), C::InvalidValue, "machine.cpu"),
            (format!("{octane}emu_id = 1\n"), C::NotOnMachine, "machine.emu_id"),
            (format!("monitor_port = 8881\n{octane}"), C::Clash, "monitor_port"),
            ("[machine]\nprofile = \"octane_ip30\"\n[[devices]]\ntype = \"none\"\nat = \"graphics\"\n[[devices]]\ntype = \"camera\"\n".into(), C::NoSlot, "devices[1]"),
            ("[machine]\nprofile = \"onyx3000_ip35\"\n[[devices]]\ntype = \"vpro\"\nmodel = \"v12\"\nat = \"xio11\"\n".into(), C::NoSlot, "devices[0]"),
            (format!("{}[[devices]]\ntype = \"qla2200\"\nname = \"scsi1\"\n", octane.replace("devices = []\n", "")), C::InvalidValue, "devices[0].name"),
            ("[machine]\nprofile = \"o2_ip32\"\n[[devices]]\ntype = \"hdd\"\npath = \"/no/disk\"\n".into(), C::MissingFile, "devices[0].path"),
            ("[machine]\nprofile = \"o2_ip32\"\n[[devices]]\ntype = \"hdd\"\nscratch = true\n".into(), C::MissingFile, "devices[0].path"),
            ("[machine]\nprofile = \"o2_ip32\"\n[[devices]]\ntype = \"hdd\"\npath = \"Cargo.toml\"\nchd_diff_path = \"d\"\n".into(), C::Conflict, "devices[0].chd_diff_path"),
            ("[machine]\nprofile = \"tezro_ip53\"\n[[devices]]\ntype = \"nvme\"\npath = \"x\"\nat = \"xio15/pci1/1\"\n".into(), C::NotOnMachine, "devices[0]"),
        ] {
            assert_eq!(of(&text), [(code, key.to_string())], "{text}");
        }
    }

    #[test]
    fn a_diff_needs_a_directory_to_go_in() {
        let cfg = MachineConfig::from_toml_str("[machine]\nprofile = \"o2_ip32\"\n[[devices]]\ntype = \"hdd\"\npath = \"a.chd\"\noverlay = true\nchd_diff_path = \"/no/such/d.chd\"\n").unwrap();
        let found: Vec<_> = super::problems(&cfg).into_iter().map(|p| (p.code, p.key)).collect();
        assert!(found.contains(&(C::MissingDirectory, "devices[0].chd_diff_path".into())), "{found:?}");
    }

    /// A file that does not read, an older key or an option at fault has its code and key too.
    #[test]
    fn a_file_that_does_not_read_names_the_key() {
        use crate::config::Cli;
        use clap::Parser;
        let d = dir("read");
        let path = d.join("c.toml");
        let of = |text: &str| {
            std::fs::write(&path, text).unwrap();
            let p = MachineConfig::read(path.to_str().unwrap()).and_then(|c| Cli::parse_from(["iris"]).try_apply(c)).unwrap_err();
            (p.code, p.key)
        };
        let device = |keys: &str| format!("[[devices]]\ntype = \"hdd\"\npath = \"a\"\n[[devices]]\n{keys}\n");
        for (text, code, key) in [
            ("scale = \n".into(), C::Unreadable, ""),
            ("schema = 99\n".into(), C::Unreadable, "schema"),
            ("no_such_key = 1\n".into(), C::UnknownKey, "no_such_key"),
            ("[network]\nno_such_key = 1\n".into(), C::UnknownKey, "network.no_such_key"),
            ("[[nvme]]\npath = \"a\"\n".into(), C::UnknownKey, "nvme[0]"),
            ("scale = \"big\"\n".into(), C::InvalidValue, "scale"),
            ("[machine]\nprofile = \"pdp11\"\n".into(), C::InvalidValue, "machine.profile"),
            ("[machine]\nflash = \"f\"\n".into(), C::NotOnMachine, "machine.flash"),
            ("[machine]\nprofile = \"octane_ip30\"\nnodes = 2\n".into(), C::NotOnMachine, "machine.nodes"),
            ("[machine]\nprofile = \"octane_ip30\"\nrtc = \"r\"\n".into(), C::NotOnMachine, "machine.rtc"),
            ("[graphics]\nboard = \"bogus\"\n".into(), C::InvalidValue, "graphics.board"),
            ("[scsi.1]\npath = 5\n".into(), C::InvalidValue, "scsi.1"),
            ("[vino]\nsource = \"black\"\n[[devices]]\ntype = \"camera\"\nat = \"video\"\n".into(), C::Conflict, "vino"),
            (device("path = \"b\""), C::InvalidValue, "devices[1].type"),
            (device("type = \"floppy\""), C::InvalidValue, "devices[1].type"),
            (device("type = \"hdd\"\nmodel = \"x\""), C::UnknownKey, "devices[1].model"),
            (device("type = \"hdd\"\noverlay = 3"), C::InvalidValue, "devices[1].overlay"),
            (device("type = \"vpro\"\nmodel = \"ir3\""), C::InvalidValue, "devices[1].model"),
            (device("type = \"camera\"\nbackend = \"webcam:x\""), C::InvalidValue, "devices[1].backend"),
            (device("type = \"nvme\""), C::InvalidValue, "devices[1].path"),
            (device("type = \"net\"\nmac = \"nonsense\""), C::InvalidValue, "devices[1].mac"),
            (device("type = \"net\"\nbackend = \"token_ring\""), C::InvalidValue, "devices[1].backend"),
        ] {
            assert_eq!(of(&text), (code, key.to_string()), "{text}");
        }
        let p = MachineConfig::from_text("scale = \"big\"\n").unwrap_err();
        assert_eq!((p.code, p.key.as_str()), (C::InvalidValue, "scale"));
        for (option, value) in [("--device", "hdd,mac"), ("--device", "floppy"), ("--machine", "pdp11"), ("--graphics", "bogus")] {
            let p = Cli::parse_from(["iris", option, value]).try_apply(MachineConfig::default()).unwrap_err();
            assert_eq!((p.code, p.key.as_str()), (C::InvalidValue, option), "{value}");
        }
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(serde_json::to_value(C::NotOnMachine).unwrap(), "not_on_machine");
    }
}
