//! What this iris can build, for a program to read: `iris --machine help --json` prints [`description`].
//!
//! It is made from the tables iris itself builds and checks machines with. [`SCHEMA`] goes up when a key goes or changes
//! meaning; a key may be added without that, so a reader must ignore the ones it does not know.

use serde::Serialize;

use crate::config::{MachineConfig, MachineProfile, MachineSection, ModuleConfig};
use crate::cpu::parts::Part;
use crate::dev::embedded_prom::EmbeddedProm;
use crate::devices::{DeviceKey, DeviceTypeSpec, KeyKind, DEVICE_TYPES};
use crate::slot_path::MachineSlotPath;
use crate::topology::{DevicePlacement, MachineSlot, MachineSlotKind};

pub const SCHEMA: u32 = 1;

#[derive(Debug, Serialize)]
pub struct Description {
    pub schema: u32,
    pub iris: &'static str,
    pub machines: Vec<Machine>,
    pub device_types: Vec<DeviceType>,
}

#[derive(Debug, Serialize)]
pub struct Machine {
    /// As `machine.profile` and `--machine` take it.
    pub name: &'static str,
    pub label: &'static str,
    pub product: &'static str,
    pub processors: Vec<Processor>,
    /// `machine.cpus` when it is not set: the processors of each node board.
    pub default_processors: u8,
    pub node_boards: NodeBoards,
    /// The types a `[[modules]]` entry takes; none for a machine that is one box.
    pub module_types: Vec<ModuleType>,
    /// For each count of node boards, the `[[modules]]` it stands for.
    pub standard_builds: Vec<StandardBuild>,
    pub memory: Memory,
    /// How many graphics boards the machine runs with at most.
    pub graphics_boards: usize,
    /// Whether it runs with none: a `none` at its graphics slot keeps a default board out.
    pub runs_without_graphics: bool,
    /// The names `machine.console` takes, the default first. `l1` is served at `machine.l1_port`.
    pub consoles: Vec<String>,
    pub slots: Vec<Slot>,
    /// The `[[devices]]` a config has when it has no `devices` key; `devices = []` is none.
    pub default_devices: Vec<serde_json::Value>,
    pub files: Vec<File>,
    pub proms: Vec<Prom>,
}

/// A processor `machine.cpu` can name.
#[derive(Debug, Serialize)]
pub struct Processor {
    pub name: String,
    pub label: String,
    pub family: String,
    pub mhz: u32,
    pub revision: String,
    /// The secondary cache; null where iris does not model one.
    pub cache_kb: Option<u32>,
    pub prid: u32,
    /// The values `machine.cpus` takes with it.
    pub counts: &'static [u8],
    pub default: bool,
}

/// The values of `machine.nodes`.
#[derive(Debug, Serialize)]
pub struct NodeBoards {
    pub counts: &'static [u8],
    pub default: u8,
}

#[derive(Debug, Serialize)]
pub struct ModuleType {
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// The letter between rack and bay in its location; null where the location is a module number.
    pub letter: Option<char>,
    /// How many the machine has at least and at most. An Onyx 3000 also has the bricks of its graphics board, as `standard_builds` shows.
    pub least: usize,
    pub most: usize,
    /// How many node boards it holds at most.
    pub node_boards: usize,
    pub ports: Vec<Port>,
}

/// A connector a `[[cables]]` entry names after the module's location, and the ports it goes to, as `TYPE/PORT`.
#[derive(Debug, Serialize)]
pub struct Port {
    pub name: &'static str,
    pub joins: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct StandardBuild {
    pub node_boards: u8,
    pub modules: Vec<ModuleConfig>,
}

/// The `banks` of each node board, in MB.
#[derive(Debug, Serialize)]
pub struct Memory {
    pub banks: usize,
    pub sizes_mb: &'static [u32],
    pub default_mb: &'static [u32],
    /// How many banks, from bank 0, must be populated.
    pub min_banks: usize,
    /// Whether an empty bank may come before a populated one.
    pub gaps: bool,
    /// No bank is larger than the one before it.
    pub largest_first: bool,
    /// Banks 0 and 1, 2 and 3, and so on are the same size where both are populated.
    pub equal_pairs: bool,
    pub min_total: Vec<MinTotal>,
    pub refused: Vec<Refused>,
}

/// The least memory in all with `processors` or more, up to the next entry.
#[derive(Debug, Serialize)]
pub struct MinTotal {
    pub processors: u8,
    pub mb: u32,
}

/// Bank sizes one processor cannot be used with.
#[derive(Debug, Serialize)]
pub struct Refused {
    pub processor: String,
    pub sizes_mb: &'static [u32],
    pub why: &'static str,
}

#[derive(Debug, Serialize)]
pub struct Slot {
    pub path: String,
    pub aliases: Vec<String>,
    /// `builtin`, `scsi_bus`, `pci_bus`, or `slot`, which takes a device.
    pub kind: &'static str,
    /// What is built in there: for the Ethernet port, the chip the guest's driver is for.
    pub part: Option<&'static str>,
    /// The device types that go here, and those of them that do only when an entry's `at` names the slot.
    pub takes: Vec<&'static str>,
    pub only_if_named: Vec<&'static str>,
    /// Those of them that go here only when the config moves the slot's `default` board, or removes it with a
    /// `none` before their entry.
    pub only_without_default: Vec<&'static str>,
    /// The `model`s of graphics board it takes, and those of them that go here only when named.
    pub boards: Vec<&'static str>,
    pub boards_only_if_named: Vec<&'static str>,
    /// The device here when the config names none, as a `[[devices]]` entry without its `at`.
    pub default: Option<serde_json::Value>,
    /// The node board the slot is on: it is there only when the machine has that many.
    pub node: u8,
    /// The processors the node board must have for the slot to be there.
    pub min_processors: u8,
}

/// A file that keeps a part's contents between runs.
#[derive(Debug, Serialize)]
pub struct File {
    pub role: &'static str,
    /// The config key that names it; null for one that is always named after another (`follows`).
    pub key: Option<&'static str>,
    /// Its size; null where the size varies.
    pub bytes: Option<usize>,
    /// Its name when the config sets none of these keys; null when nothing is then kept.
    pub default: Option<String>,
    /// Kept only when `key` is set.
    pub optional: bool,
    /// Unless `key` is set, it is named after the file of another key.
    pub follows: Option<Follows>,
    pub node: u8,
}

/// The file `key` names, with `suffix` added.
#[derive(Debug, Serialize)]
pub struct Follows {
    pub key: &'static str,
    pub suffix: &'static str,
}

/// A PROM the machine runs.
#[derive(Debug, Serialize)]
pub struct Prom {
    /// The config key that names another image.
    pub key: &'static str,
    pub board: &'static str,
    pub version: String,
    /// Whether this build has it, so that the key can be left unset.
    pub built_in: bool,
}

#[derive(Debug, Serialize)]
pub struct DeviceType {
    pub name: &'static str,
    /// The keys it takes besides `type`, `name` and `at`.
    pub keys: Vec<Key>,
    /// Whether it goes in every slot, whose `takes` then leaves it out: `none`, which empties one.
    pub any_slot: bool,
    /// The slots a device of this type brings, their paths below its own.
    pub slots: Vec<Slot>,
}

#[derive(Debug, Serialize)]
pub struct Key {
    pub name: &'static str,
    /// `text`, `bool`, `integer`, `number`, `file`, `directory`, `choice`, `backend` or `table`.
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// Whether it holds a list of them.
    pub list: bool,
    /// The values a `choice` takes, or the forms of a `backend`, where a word in capitals stands for a value.
    pub values: Vec<toml::Value>,
    /// The least and the most a `number` can be.
    pub range: Option<[u32; 2]>,
    /// The keys of a `table`.
    pub keys: Vec<Key>,
    /// Whether an entry without it is refused.
    pub required: bool,
    /// Its value when an entry leaves it out; null when it is then unset.
    pub default: Option<toml::Value>,
}

/// Every machine and device type.
pub fn description() -> Description {
    Description { schema: SCHEMA, iris: crate::VERSION, machines: MachineProfile::ALL.into_iter().map(machine).collect(), device_types: DEVICE_TYPES.iter().map(device_type).collect() }
}

pub fn machine(p: MachineProfile) -> Machine {
    let section = MachineSection { profile: p, ..Default::default() };
    let rules = p.memory_rules();
    let cfg = MachineConfig { machine: section.clone(), ..Default::default() };
    let placed = DevicePlacement::lenient(&cfg, &[]);
    let nodes = |path: &MachineSlotPath| if p.node_boards_vary() { path.xio_port().map_or(0, |(node, _)| node) } else { 0 };
    let slots = p.slots().into_iter().map(|s| {
        let default = placed.placed().find(|(_, at)| **at == s.path).map(|(d, _)| {
            let mut entry = serde_json::to_value(d).expect("a device serializes");
            entry.as_object_mut().expect("a table").remove("at");
            entry
        });
        Slot { default, node: nodes(&s.path), min_processors: p.slot_min_cpus(&s.path), ..slot(&s, s.path.to_string(), |t| !p.refuses_device(t)) }
    });
    Machine {
        name: p.name(),
        label: p.label(),
        product: p.product(),
        processors: p.cpus().iter().enumerate().map(|(i, part)| processor(p, part, i == 0)).collect(),
        default_processors: section.cpus(),
        node_boards: NodeBoards { counts: p.node_counts(), default: 1 },
        module_types: module_types(p),
        standard_builds: p.node_counts().iter().filter(|_| !p.module_types().is_empty()).map(|&n| standard_build(p, n)).collect(),
        memory: Memory {
            banks: rules.banks,
            sizes_mb: rules.sizes,
            default_mb: rules.default,
            min_banks: rules.min_banks,
            gaps: rules.gaps,
            largest_first: rules.largest_first,
            equal_pairs: rules.equal_pairs,
            min_total: rules.min_total.iter().map(|&(processors, mb)| MinTotal { processors, mb }).collect(),
            refused: rules.refused.iter().map(|&(part, sizes_mb, why)| Refused { processor: part.name(), sizes_mb, why }).collect(),
        },
        graphics_boards: p.max_graphics_boards(),
        runs_without_graphics: !matches!(p, MachineProfile::O2Ip32 | MachineProfile::Onyx3000Ip35),
        consoles: crate::dev::serial_dev::consoles(p),
        slots: slots.collect(),
        default_devices: default_devices(p),
        files: files(p),
        proms: std::iter::once(("prom", p.embedded_prom())).chain(p.takes_io_prom().then_some(("machine.io_prom", EmbeddedProm::Io6))).map(|(key, id)| prom(key, id)).collect(),
    }
}

/// The default disks the machine has a slot for.
fn default_devices(p: MachineProfile) -> Vec<serde_json::Value> {
    let cfg = MachineConfig { machine: MachineSection { profile: p, ..Default::default() }, ..Default::default() };
    let placed = DevicePlacement::lenient(&cfg, &cfg.devices);
    (0..cfg.devices.len()).filter(|&i| placed.at(i).is_some()).map(|i| serde_json::to_value(&cfg.devices[i]).expect("a device serializes")).collect()
}

fn module_types(p: MachineProfile) -> Vec<ModuleType> {
    let has = |port: &&&str| p.module_types().iter().any(|t| port.split_once('/').is_some_and(|(kind, _)| kind == t.name));
    let ports = |t: &crate::config::ModuleType| t.ports.iter().map(|c| Port { name: c.name, joins: c.joins.iter().filter(has).copied().collect() }).filter(|c| !c.joins.is_empty()).collect();
    p.module_types().iter().map(|t| ModuleType { kind: t.name, letter: t.letter, least: t.least, most: t.most, node_boards: t.nodes, ports: ports(t) }).collect()
}

fn standard_build(p: MachineProfile, node_boards: u8) -> StandardBuild {
    let mut cfg = MachineConfig { machine: MachineSection { profile: p, nodes: Some(node_boards), ..Default::default() }, ..Default::default() };
    cfg.fold_machine_keys().expect("a count the machine takes");
    StandardBuild { node_boards, modules: cfg.standard_modules() }
}

fn processor(p: MachineProfile, part: &'static Part, default: bool) -> Processor {
    Processor {
        name: part.name(),
        label: part.label(),
        family: format!("r{}", part.family as u32),
        mhz: part.mhz,
        revision: format!("{}.{}", part.rev.0, part.rev.1),
        cache_kb: Some(part.l2_kb).filter(|kb| *kb != 0),
        prid: part.prid(),
        counts: p.cpu_counts(part),
        default,
    }
}

fn slot(s: &MachineSlot, path: String, takes: impl Fn(&str) -> bool) -> Slot {
    let (kind, part) = match s.kind {
        MachineSlotKind::Fixed(part) => ("builtin", Some(part)),
        MachineSlotKind::ScsiBus { part, .. } => ("scsi_bus", Some(part)),
        MachineSlotKind::PciBus(name) => ("pci_bus", Some(name)),
        MachineSlotKind::Open(_) | MachineSlotKind::Extra { .. } => ("slot", s.chip),
    };
    let types = |named| s.device_types(named).into_iter().filter(|t| takes(t)).collect::<Vec<_>>();
    let (named, anywhere) = (types(true), types(false));
    let board = |t: &str| s.boards.iter().chain(s.named).any(|b| b.family() == t);
    let names = |boards: &[crate::config::GraphicsBoard]| boards.iter().map(|b| b.as_str()).collect::<Vec<_>>();
    let unnamed: Vec<_> = s.boards.iter().filter(|b| anywhere.contains(&b.family())).map(|b| b.as_str()).collect();
    Slot {
        path,
        aliases: s.aliases.clone(),
        kind,
        part,
        only_if_named: named.iter().copied().filter(|t| !anywhere.contains(t)).collect(),
        only_without_default: if s.default.is_some() { named.iter().copied().filter(|t| !board(t)).collect() } else { Vec::new() },
        takes: named,
        boards: names(&[s.boards, s.named].concat()),
        boards_only_if_named: names(&[s.boards, s.named].concat()).into_iter().filter(|b| !unnamed.contains(b)).collect(),
        default: None,
        node: 0,
        min_processors: 1,
    }
}

fn files(p: MachineProfile) -> Vec<File> {
    let kept = p.kept_files();
    let name = |mut f: crate::config::KeptFile| {
        let mut suffix = String::new();
        while let Some((key, s)) = f.follows {
            let Some(named) = kept.iter().find(|k| k.key == Some(key)) else { break };
            suffix.insert_str(0, s);
            f = *named;
        }
        f.default.map(|d| format!("{d}{suffix}"))
    };
    let file = |f: &crate::config::KeptFile| File {
        role: f.role,
        key: f.key,
        bytes: f.bytes,
        default: name(*f),
        optional: name(*f).is_none(),
        follows: f.follows.map(|(key, suffix)| Follows { key, suffix }),
        node: f.node,
    };
    kept.iter().map(file).collect()
}

fn prom(key: &'static str, id: EmbeddedProm) -> Prom {
    Prom { key, board: id.board(), version: id.version(), built_in: cfg!(feature = "embedded-proms") }
}

fn device_type(t: &DeviceTypeSpec) -> DeviceType {
    let defaults = t.defaults();
    let mut slots = Vec::new();
    let at: MachineSlotPath = "pci0/1".parse().expect("a slot path");
    if let Some(brings) = t.slots {
        brings(&t.sample(), &at, &mut slots);
    }
    let below = |s: &MachineSlot| s.path.to_string()[at.to_string().len() + 1..].to_string();
    DeviceType {
        name: t.name,
        keys: t.keys().iter().map(|k| Key { default: defaults.get(k.name).cloned(), ..key(k) }).collect(),
        any_slot: t.family == crate::topology::DeviceFamily::Empty,
        slots: slots.iter().map(|s| slot(s, below(s), |_| true)).collect(),
    }
}

fn key(k: &DeviceKey) -> Key {
    let plain = |kind| Key { name: k.name, kind, list: false, values: Vec::new(), range: None, keys: Vec::new(), required: k.required, default: None };
    // A choice of numbers is listed as numbers, as the file writes it.
    let value = |v: &&str| v.parse::<i64>().map_or((*v).into(), toml::Value::from);
    match k.kind {
        KeyKind::Text => plain("text"),
        KeyKind::Bool => plain("bool"),
        KeyKind::Integer => plain("integer"),
        KeyKind::Number(least, most) => Key { range: Some([least, most]), ..plain("number") },
        KeyKind::File => plain("file"),
        KeyKind::Directory => plain("directory"),
        KeyKind::Choice(values) => Key { values: values.iter().map(value).collect(), ..plain("choice") },
        KeyKind::Backend(forms) => Key { values: forms.iter().map(value).collect(), ..plain("backend") },
        KeyKind::List(of) => Key { list: true, ..key(&DeviceKey { kind: *of, ..*k }) },
        KeyKind::Tables(keys) => Key { list: true, keys: keys.iter().map(key).collect(), ..plain("table") },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::ConfiguredDevice;

    /// A config of `p` with nothing but what the description's defaults say.
    fn config(p: MachineProfile, text: &str) -> MachineConfig {
        MachineConfig::from_toml_str(&format!("devices = []\n{text}\n[machine]\nprofile = \"{}\"\n", p.name())).unwrap()
    }

    /// Each device type goes in each slot that says it takes it, and in no other: placement is asked, not the slot's own list.
    #[test]
    fn a_slot_takes_the_types_it_lists() {
        for p in MachineProfile::ALL {
            let m = machine(p);
            for s in m.slots.iter().filter(|s| s.kind == "slot") {
                assert_eq!(s.part.is_some(), s.takes.contains(&"net"), "{} {}: the chip behind it", m.name, s.path);
                for t in DEVICE_TYPES.iter().filter(|t| t.family != crate::topology::DeviceFamily::Gfx) {
                    let mut cfg = config(p, "");
                    cfg.machine.nodes = Some(s.node + 1).filter(|n| *n > 1);
                    cfg.fold_machine_keys().unwrap();
                    cfg.devices.push(ConfiguredDevice::new(&s.path, t.sample()));
                    let placed = |cfg: &MachineConfig| DevicePlacement::new(cfg).is_ok() && !p.refuses_device(t.name);
                    let (takes, waits) = (s.takes.contains(&t.name) || device_type(t).any_slot, s.only_without_default.contains(&t.name));
                    assert_eq!(placed(&cfg), takes && !waits, "{} {} {}", m.name, s.path, t.name);
                    if waits {
                        cfg.devices.insert(0, ConfiguredDevice::new(&s.path, crate::devices::DeviceModel::Empty));
                        assert!(placed(&cfg), "{} {} {} with no board", m.name, s.path, t.name);
                    }
                }
                for b in crate::config::GraphicsBoard::ALL {
                    let entry = ConfiguredDevice::from_arg(&format!("{}@{},model={b}", b.family(), s.path));
                    let entry = entry.unwrap_or_else(|_| ConfiguredDevice::from_arg(&format!("{}@{}", b.family(), s.path)).unwrap());
                    let mut cfg = config(p, "");
                    cfg.machine.nodes = Some(s.node + 1).filter(|n| *n > 1);
                    cfg.fold_machine_keys().unwrap();
                    cfg.devices.push(entry);
                    assert_eq!(DevicePlacement::new(&cfg).is_ok(), s.boards.contains(&b.as_str()), "{} {} {b}", m.name, s.path);
                }
            }
        }
    }

    /// `graphics_boards` boards are accepted at once, each in a slot of its own, and one more in any slot left is refused.
    #[test]
    fn a_machine_takes_as_many_graphics_boards_as_it_says() {
        for p in MachineProfile::ALL {
            let mut m = machine(p);
            let mut cfg = config(p, "");
            cfg.machine.cpus = m.processors[0].counts.iter().copied().max();
            // The slot with a board already comes first: an entry there replaces that board.
            m.slots.sort_by_key(|s| s.default.is_none());
            let mut fitted = 0;
            for s in m.slots.iter().filter(|s| !s.boards.is_empty()) {
                let with = |b: crate::config::GraphicsBoard| {
                    let mut cfg = cfg.clone();
                    cfg.devices.push(ConfiguredDevice::new(&s.path, crate::devices::DeviceModel::Board(crate::devices::BoardConfig::new(b))));
                    cfg.validate().is_ok().then_some(cfg)
                };
                if let Some(more) = crate::config::GraphicsBoard::ALL.into_iter().find_map(with) {
                    (cfg, fitted) = (more, fitted + 1);
                }
            }
            assert_eq!(fitted, m.graphics_boards, "{}", m.name);
        }
    }

    /// An entry with its required keys and no other is good, and without any one of them it is not.
    #[test]
    fn a_type_needs_the_keys_it_requires() {
        let dir = crate::test_temp::TempPath::dir("required-keys");
        let file = dir.join("file");
        std::fs::write(&file, []).unwrap();
        for t in DEVICE_TYPES.iter().filter(|t| cfg!(unix) || t.name != "virtio_9p") {
            let value = |k: &DeviceKey| -> toml::Value {
                match k.kind {
                    KeyKind::File => file.to_str().unwrap().into(),
                    KeyKind::Directory => dir.to_str().unwrap().into(),
                    KeyKind::Choice(c) => c[0].into(),
                    kind => panic!("{} {}: {kind:?}", t.name, k.name),
                }
            };
            let good = |leave_out: Option<&str>| {
                let options = t.keys().iter().filter(|k| k.required && Some(k.name) != leave_out).map(|k| format!("{} = {}\n", k.name, value(k)));
                MachineProfile::ALL.into_iter().any(|p| {
                    let m = machine(p);
                    let Some(s) = m.slots.iter().find(|s| s.takes.contains(&t.name) || t.name == "none" && s.kind == "slot") else { return false };
                    let text = format!("[machine]\nprofile = \"{}\"\n[[devices]]\ntype = \"{}\"\nat = \"{}\"\n{}", m.name, t.name, s.path, options.clone().collect::<String>());
                    MachineConfig::from_toml_str(&text).is_ok_and(|cfg| crate::validate_config::problems(&cfg).is_empty())
                })
            };
            assert!(good(None), "{}", t.name);
            for k in t.keys().iter().filter(|k| k.required) {
                assert!(!good(Some(k.name)), "{} without {}", t.name, k.name);
            }
        }
    }

    /// Each processor with each count it lists, and the memory it says is fitted, is a config the check passes; the counts it does
    /// not list are refused.
    #[test]
    fn the_processors_and_memory_it_lists_pass_the_check() {
        for p in MachineProfile::ALL {
            let m = machine(p);
            let default: Vec<_> = m.processors.iter().filter(|c| c.default).collect();
            assert_eq!(default.len(), 1, "{}", m.name);
            assert!(default[0].counts.contains(&m.default_processors), "{}", m.name);
            let slot = m.slots.iter().find(|s| s.aliases.iter().any(|a| a == "graphics"));
            let bare = slot.map_or("", |_| "[[devices]]\ntype = \"none\"\nat = \"graphics\"\n");
            let bare = MachineConfig::from_toml_str(&format!("{bare}[machine]\nprofile = \"{}\"\n", m.name)).unwrap().validate();
            assert_eq!(bare.is_ok(), m.runs_without_graphics, "{}: {bare:?}", m.name);
            for console in &m.consoles {
                let mut cfg = config(p, "");
                cfg.machine.console = Some(console.clone());
                cfg.validate().unwrap_or_else(|e| panic!("{} {console}: {e}", m.name));
            }
            for c in &m.processors {
                for n in 1..=8 {
                    let mut cfg = config(p, "");
                    cfg.machine.cpu = Some(c.name.clone());
                    cfg.machine.cpus = Some(n);
                    let ok = cfg.validate();
                    assert_eq!(ok.is_ok(), c.counts.contains(&n), "{} {} x{n}: {ok:?}", m.name, c.name);
                }
            }
            for build in &m.standard_builds {
                let mut cfg = config(p, "");
                cfg.modules = build.modules.clone();
                cfg.validate().unwrap_or_else(|e| panic!("{} {build:?}: {e}", m.name));
                assert_eq!(cfg.node_boards(), usize::from(build.node_boards), "{}", m.name);
            }
            for n in 1..=3 {
                let set = MachineConfig::from_toml_str(&format!("devices = []\n[machine]\nprofile = \"{}\"\nnodes = {n}\n", m.name)).map_err(|e| e.to_string());
                assert_eq!(set.and_then(|c| c.validate()).is_ok(), m.node_boards.counts.contains(&n), "{} nodes {n}", m.name);
            }
        }
    }

    /// Each file is written where the description says, with the size it says, once the machine it describes has saved its state.
    #[test]
    fn a_machine_keeps_the_files_it_lists() {
        // A machine is built on the main thread, which has more stack than a test's.
        std::thread::Builder::new().stack_size(64 << 20).spawn(check_kept_files).unwrap().join().unwrap();
    }

    fn check_kept_files() {
        for p in MachineProfile::ALL {
            let dir = std::env::temp_dir().join(format!("iris-kept-{}-{}", p.name(), std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let m = machine(p);
            let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
            let key_of = |f: &File| f.key.unwrap_or_default();
            let mut t: toml::Table = format!("devices = []\n[machine]\nprofile = \"{}\"\nnodes = {}\n", m.name, m.node_boards.counts.len()).parse().unwrap();
            for f in m.files.iter().filter(|f| f.key.is_some()) {
                match key_of(f).split_once('.') {
                    Some((_, key)) => t["machine"].as_table_mut().unwrap().insert(key.into(), at(key_of(f)).into()),
                    None => t.insert(key_of(f).into(), at(key_of(f)).into()),
                };
            }
            let mut cfg = MachineConfig::from_toml_str(&t.to_string()).unwrap();
            cfg.no_audio = true;
            cfg.ci = true;
            let machine = crate::workstation::build(cfg).unwrap_or_else(|e| panic!("{}: {e}", m.name));
            let _ = machine.save_nvram(None);
            drop(machine);
            for f in m.files.iter().filter(|f| f.role != "clock") {
                let path = match (&f.key, &f.follows) {
                    (Some(k), _) => at(k),
                    (None, Some(from)) => at(from.key) + from.suffix,
                    _ => unreachable!("a file has a key or follows one"),
                };
                assert_eq!(std::fs::metadata(&path).map(|m| m.len() as usize).ok(), f.bytes, "{}: {path}", m.name);
            }
            let known: usize = std::fs::read_dir(&dir).unwrap().filter(|e| !e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".clock")).count();
            assert_eq!(known, m.files.iter().filter(|f| f.role != "clock").count(), "{}: every file is listed", m.name);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The document is versioned, and what it holds of one machine is what a front end reads by name.
    #[test]
    fn the_document_reads_as_json() {
        let v = serde_json::to_value(description()).unwrap();
        assert_eq!((v["schema"].as_u64(), v["machines"].as_array().unwrap().len()), (Some(1), MachineProfile::ALL.len()));
        let indy = &v["machines"][0];
        assert_eq!((indy["name"].as_str(), indy["product"].as_str(), indy["proms"][0]["board"].as_str()), (Some("indy_ip24"), Some("Indy"), Some("ip24")));
        let gfx = indy["slots"].as_array().unwrap().iter().find(|s| s["path"] == "gfx").unwrap();
        assert_eq!(gfx["default"], serde_json::json!({ "type": "newport" }));
        let bridge = v["device_types"].as_array().unwrap().iter().find(|t| t["name"] == "pci_bridge").unwrap();
        assert_eq!(bridge["slots"][1]["path"], "pci0/0");
    }
}
