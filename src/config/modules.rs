//! The modules, node boards and cables of the machines built from several: `[[modules]]` and `[[cables]]`, or the standard build
//! `machine.nodes` stands for. Both become one [`Composition`], which the machine builders read.

use super::{GraphicsBoard, MachineConfig, MachineProfile, Problem, ProblemCode as C};
use crate::cpu::parts::Part;
use crate::topology::DevicePlacement;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// A `[[modules]]` entry.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleConfig {
    /// Its location as the L1 and IRIX print it, `001c04` (rack 1, a C-brick, bay 4), or a deskside's module number.
    pub at: String,
    #[serde(rename = "type")]
    pub kind: String,
    /// Its node boards, from the first slot; one with the machine's own settings when left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<NodeConfig>,
}

/// What a node board has of its own; a key left out is the machine's.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banks: Option<Vec<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash: Option<String>,
}

/// A `[[cables]]` entry: the ports it joins, each as `LOCATION/PORT`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CableConfig {
    pub ends: [String; 2],
}

/// A type of module iris builds.
#[derive(Debug, PartialEq)]
pub struct ModuleType {
    pub name: &'static str,
    /// The letter in its location; none for a deskside, which has a number alone.
    pub letter: Option<char>,
    /// How many a machine has at least and at most.
    pub least: usize,
    pub most: usize,
    /// How many node boards it holds.
    pub nodes: usize,
    pub ports: &'static [Port],
}

/// A connector, and those it is cabled to as `TYPE/PORT`.
#[derive(Debug, PartialEq)]
pub struct Port {
    pub name: &'static str,
    pub joins: &'static [&'static str],
}

const fn port(name: &'static str, joins: &'static [&'static str]) -> Port {
    Port { name, joins }
}

const C_BRICK: ModuleType = ModuleType {
    name: "c-brick",
    letter: Some('c'),
    least: 1,
    most: 2,
    nodes: 1,
    ports: &[port("link", &["c-brick/link"]), port("xio", &["i-brick/a", "x-brick/a", "v-brick/a"])],
};
const I_BRICK: ModuleType = ModuleType { name: "i-brick", letter: Some('i'), least: 1, most: 1, nodes: 0, ports: &[port("a", &["c-brick/xio"]), port("b", &["g-brick/pipe0"])] };
/// An XBridge for a pipe on the C-brick without the I-brick.
const X_BRICK: ModuleType = ModuleType { name: "x-brick", letter: Some('x'), least: 0, ..I_BRICK };
/// The same with a V12 in it. Approximation: its location has the X-brick's letter, whose L1 personality it runs.
const V_BRICK: ModuleType = ModuleType { name: "v-brick", ports: &[port("a", &["c-brick/xio"])], ..X_BRICK };
/// It has a connector for each pipe; iris has one pipe.
const G_BRICK: ModuleType = ModuleType { name: "g-brick", letter: Some('g'), least: 0, most: 1, nodes: 0, ports: &[port("pipe0", &["i-brick/b", "x-brick/b"])] };
const ORIGIN_2000: ModuleType = ModuleType { name: "origin2000", letter: None, least: 1, most: 1, nodes: 2, ports: &[] };
const ONYX2: ModuleType = ModuleType { name: "onyx2", ..ORIGIN_2000 };

/// Where a module is: a rack and bay, or a deskside's module number and 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Location {
    pub rack: u32,
    pub bay: u32,
}

/// A brick on a C-brick's XIO connector.
#[derive(Debug, Clone, PartialEq)]
pub struct IoBrick {
    pub kind: &'static ModuleType,
    pub at: Location,
    /// The bay of the G-brick on its port B.
    pub graphics: Option<u32>,
}

/// A node board with every setting it has.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeBoard {
    pub module: Location,
    /// Its name in messages: `001c04`, or `1/n2` in a deskside.
    pub name: String,
    pub cpu: &'static Part,
    pub cpus: u8,
    pub banks: Vec<u32>,
    pub flash: Option<PathBuf>,
    pub io: Option<IoBrick>,
}

/// A machine's node boards, the one with the base I/O first.
#[derive(Debug, Clone, PartialEq)]
pub struct Composition {
    pub nodes: Vec<NodeBoard>,
}

impl MachineProfile {
    /// The modules iris builds this machine from; empty for a machine that is one box.
    pub fn module_types(self) -> &'static [&'static ModuleType] {
        match self {
            Self::Origin2000Ip27 => &[&ORIGIN_2000],
            Self::Onyx2Ip27 => &[&ONYX2],
            Self::Origin3200Ip35 => &[&C_BRICK, &I_BRICK],
            Self::Onyx3000Ip35 => &[&C_BRICK, &I_BRICK, &X_BRICK, &V_BRICK, &G_BRICK],
            _ => &[],
        }
    }
}

fn location(at: &str, kind: &ModuleType) -> Result<Location, String> {
    // `parse` alone takes a sign.
    let number = |s: &str, most: u32| s.parse().ok().filter(|n| (1..=most).contains(n) && s.bytes().all(|b| b.is_ascii_digit()));
    let Some(letter) = kind.letter else {
        return number(at, 127).map(|rack| Location { rack, bay: 0 }).ok_or("a module number is 1 to 127".into());
    };
    let parts = at.split_once(letter).filter(|(rack, bay)| rack.len() == 3 && bay.len() == 2);
    parts
        .and_then(|(rack, bay)| Some(Location { rack: number(rack, 999)?, bay: number(bay, 63)? }))
        .ok_or_else(|| format!("the location of type {} is its rack, `{letter}` and its bay, as 001{letter}04", kind.name))
}

fn module(at: &str, kind: &ModuleType) -> ModuleConfig {
    ModuleConfig { at: at.into(), kind: kind.name.into(), nodes: Vec::new() }
}

/// The bricks the graphics board needs on each C-brick's XIO connector besides the I-brick.
fn graphics_bricks(cfg: &MachineConfig) -> [Vec<&'static ModuleType>; 2] {
    let placement = DevicePlacement::lenient(cfg, &cfg.devices);
    let board = placement.boards(false).next().map(|(b, at)| (b.model, at.xio_port()));
    match board {
        Some((GraphicsBoard::V12, Some((1, _)))) => [vec![], vec![&V_BRICK]],
        Some((_, Some((1, _)))) => [vec![], vec![&X_BRICK, &G_BRICK]],
        Some(_) => [vec![&G_BRICK], vec![]],
        None => [vec![], vec![]],
    }
}

impl MachineConfig {
    /// How many C-bricks the config says there are; `None` leaves it to where the graphics board goes.
    pub fn c_bricks_set(&self) -> Option<u8> {
        if self.modules.is_empty() {
            return self.ip35_section().c_bricks;
        }
        Some(self.modules.iter().filter(|m| m.kind == C_BRICK.name).count() as u8)
    }

    /// The `[[modules]]` that `machine.nodes` and the graphics board stand for: SGI's standard build, in the bays iris gives it.
    pub fn standard_modules(&self) -> Vec<ModuleConfig> {
        match self.machine.profile.module_types() {
            [] => Vec::new(),
            [deskside] => {
                let nodes = self.ip27_section().map_or(1, |s| usize::from(s.nodes));
                vec![ModuleConfig { nodes: vec![NodeConfig::default(); nodes], ..module("1", deskside) }]
            }
            _ => {
                let graphics = graphics_bricks(self);
                let nodes = self.c_bricks_set().map_or(if graphics[1].is_empty() { 1 } else { 2 }, usize::from);
                let mut modules: Vec<_> = ["001c04", "001c07"].into_iter().take(nodes).map(|at| module(at, &C_BRICK)).collect();
                modules.push(module("001i14", &I_BRICK));
                // Approximation: no inventory places a graphics brick; these bays are a choice.
                modules.extend(graphics.concat().into_iter().map(|kind| module(if *kind == G_BRICK { "001g24" } else { "001x11" }, kind)));
                modules
            }
        }
    }

    /// Each node board the config has, as it says, whether or not it could be built.
    pub(super) fn node_configs(&self) -> Vec<NodeConfig> {
        let types = self.machine.profile.module_types();
        let modules = if self.modules.is_empty() { self.standard_modules() } else { self.modules.clone() };
        let boards = |m: ModuleConfig| match types.iter().any(|t| t.name == m.kind && t.nodes > 0) {
            true if m.nodes.is_empty() => vec![NodeConfig::default()],
            true => m.nodes,
            false => Vec::new(),
        };
        if types.is_empty() { vec![NodeConfig::default()] } else { modules.into_iter().flat_map(boards).collect() }
    }

    /// The node boards the machine has: C-bricks, or the nodes of an Origin 2000 or Onyx2; one elsewhere.
    pub fn node_boards(&self) -> usize {
        self.node_configs().len()
    }

    /// The processors the machine runs, on all its node boards.
    pub fn total_cpus(&self) -> usize {
        self.node_configs().iter().map(|n| usize::from(n.cpus.unwrap_or(self.machine.cpus()))).sum()
    }

    pub(super) fn modules_and_nodes(&self) -> Problem {
        Problem::new(C::Conflict, "machine.nodes", "machine.nodes: the [[modules]] listed say how many node boards there are")
    }

    /// The machine's node boards as `[[modules]]` and `[[cables]]` list them, or as the standard build has them.
    pub fn composition(&self) -> Result<Composition, Problem> {
        let profile = self.machine.profile;
        let types = profile.module_types();
        let own = match profile.module_types() {
            [] if !self.modules.is_empty() => return Err(Problem::new(C::NotOnMachine, "modules", format!("[[modules]]: the {} is one module", profile.label()))),
            _ if self.modules.is_empty() && !self.cables.is_empty() => return Err(Problem::new(C::Conflict, "cables", "[[cables]] join [[modules]], and none is listed")),
            _ if self.modules.is_empty() => self.standard_modules(),
            _ => self.modules.clone(),
        };
        let mut modules: Vec<(&'static ModuleType, Location)> = Vec::new();
        for (i, m) in own.iter().enumerate() {
            let bad = |code, key: &str, e: String| Problem::new(code, format!("modules[{i}].{key}"), format!("module {}: {e}", m.at));
            let Some(kind) = types.iter().find(|t| t.name == m.kind) else {
                let names: Vec<_> = types.iter().map(|t| t.name).collect();
                return Err(bad(C::NotOnMachine, "type", format!("iris has no {} for the {} (types: {})", m.kind, profile.label(), names.join(", "))));
            };
            let at = location(&m.at, kind).map_err(|e| bad(C::InvalidValue, "at", e))?;
            // The L1 addresses a brick by rack and bay alone.
            if let Some(j) = modules.iter().position(|(_, l)| *l == at) {
                return Err(bad(C::Conflict, "at", format!("two modules are at this rack and bay (the other is {})", own[j].at)));
            }
            if modules.iter().filter(|(k, _)| k == kind).count() == kind.most {
                return Err(bad(C::NotOnMachine, "type", format!("iris builds the {} with at most {} of type {}", profile.label(), kind.most, kind.name)));
            }
            if m.nodes.len() > kind.nodes {
                let most = match kind.nodes { 0 => "no node board".into(), 1 => "one node board".into(), n => format!("at most {n} node boards") };
                return Err(bad(C::NotOnMachine, "nodes", format!("type {} holds {most}", kind.name)));
            }
            modules.push((*kind, at));
        }
        if let Some(kind) = types.iter().find(|t| modules.iter().filter(|(k, _)| k == *t).count() < t.least) {
            return Err(Problem::new(C::Conflict, "modules", format!("modules: the {} needs a module of type {}", profile.label(), kind.name)));
        }
        let cabled = self.cabling(&own, &modules)?;
        let far = |i: usize, port: &'static str| cabled.get(&(i, port)).copied();

        let mut order: Vec<usize> = (0..modules.len()).filter(|&i| modules[i].0.nodes > 0).collect();
        if profile.is_ip35_bricks() {
            let on_i_brick = |&i: &usize| far(i, "xio").is_some_and(|io| *modules[io].0 == I_BRICK);
            if !order.iter().any(on_i_brick) {
                return Err(Problem::new(C::Conflict, "modules", format!("modules: the {} needs an i-brick on a c-brick", profile.label())));
            }
            order.sort_by_key(|i| (!on_i_brick(i), modules[*i].1));
            if let [a, b] = order[..] {
                if far(a, "link") != Some(b) {
                    return Err(Problem::new(C::Conflict, "cables", format!("{}/link: iris joins two c-bricks only by a cable between their links", own[b].at)));
                }
            }
        }
        let mut nodes: Vec<NodeBoard> = Vec::new();
        let mut flash_keys = Vec::new();
        for i in order {
            let boards = if own[i].nodes.is_empty() { vec![NodeConfig::default()] } else { own[i].nodes.clone() };
            for (n, board) in boards.iter().enumerate() {
                let name = if modules[i].0.letter.is_some() { own[i].at.clone() } else { format!("{}/n{}", own[i].at, n + 1) };
                let io = far(i, "xio").map(|io| IoBrick { kind: modules[io].0, at: modules[io].1, graphics: far(io, "b").map(|g| modules[g].1.bay) });
                let node = self.node_board(board, nodes.len(), &format!("modules[{i}].nodes[{n}]")).map_err(|p| Problem { message: format!("node board {name}: {}", p.message), ..p })?;
                // Two node boards writing one file would each lose what the other keeps; one of the two names it.
                let named = board.flash.is_some().then(|| format!("modules[{i}].nodes[{n}].flash"));
                if let Some(j) = nodes.iter().position(|o| node.flash.is_some() && o.flash == node.flash) {
                    let key = named.or(flash_keys.swap_remove(j)).unwrap_or_default();
                    return Err(Problem::new(C::Conflict, key, format!("node boards {} and {name}: both keep their flash in {}", nodes[j].name, node.flash.unwrap_or_default().display())));
                }
                flash_keys.push(named);
                nodes.push(NodeBoard { module: modules[i].1, name, io, ..node });
            }
        }
        if profile == MachineProfile::Onyx3000Ip35 {
            for (node, needs) in nodes.iter().zip(graphics_bricks(self)) {
                let has: Vec<_> = node.io.iter().flat_map(|io| (io.kind != &I_BRICK).then_some(io.kind.name).into_iter().chain(io.graphics.map(|_| G_BRICK.name))).collect();
                let needs: Vec<_> = needs.iter().map(|t| t.name).collect();
                if has != needs {
                    let list = |l: &[&str]| if l.is_empty() { "no graphics brick".into() } else { l.join(" and ") };
                    return Err(Problem::new(C::Conflict, "modules", format!("modules: {} has {}, and the graphics board's slot needs {} there", node.name, list(&has), list(&needs))));
                }
            }
        }
        Ok(Composition { nodes })
    }

    /// Board `own`, the machine's node `index` with its settings at `key`, with what it leaves out from the machine's own settings.
    fn node_board(&self, own: &NodeConfig, index: usize, key: &str) -> Result<NodeBoard, Problem> {
        let bad = |code, setting: &str, e: String| Problem::new(code, format!("{key}.{setting}"), e);
        let profile = self.machine.profile;
        let cpu = match &own.cpu {
            Some(name) => profile.part(Some(name)).map_err(|e| bad(C::InvalidValue, "cpu", e))?,
            None => self.cpu(),
        };
        let cpus = own.cpus.unwrap_or(self.machine.cpus());
        profile.accepts_cpus(cpus).map_err(|e| bad(C::InvalidValue, "cpus", e))?;
        let mut banks = own.banks.clone().unwrap_or_else(|| self.memory());
        banks.truncate(banks.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1));
        profile.memory_rules().check(profile, &banks, cpu, cpus).map_err(|(bank, e)| match (&own.banks, bank) {
            (Some(_), _) => bad(C::Memory, "banks", e),
            (None, Some(i)) => Problem::new(C::Memory, format!("banks[{i}]"), e),
            (None, None) => Problem::new(C::Memory, "banks", e),
        })?;
        let shared = self.ip27_section().map_or(&self.ip35_section().flash, |s| &s.flash);
        let flash = match (&own.flash, shared) {
            (Some(own), _) => Some(own.into()),
            (None, Some(first)) => Some(if index == 0 { first.into() } else { format!("{first}.{index}").into() }),
            (None, None) => None,
        };
        Ok(NodeBoard { module: Location { rack: 0, bay: 0 }, name: String::new(), cpu, cpus, banks, flash, io: None })
    }

    /// Which module each port reaches: the `[[cables]]`, or with none listed the standard ones.
    fn cabling(&self, own: &[ModuleConfig], modules: &[(&'static ModuleType, Location)]) -> Result<HashMap<(usize, &'static str), usize>, Problem> {
        let mut cabled = HashMap::new();
        let find = |text: &str| -> Result<(usize, &'static Port), String> {
            let (at, name) = text.split_once('/').ok_or_else(|| format!("{text} is not LOCATION/PORT"))?;
            let i = own.iter().position(|m| m.at == at).ok_or_else(|| format!("{text}: no module is at {at}"))?;
            let kind = modules[i].0;
            let ports: Vec<_> = kind.ports.iter().map(|p| p.name).collect();
            kind.ports.iter().find(|p| p.name == name).map(|p| (i, p)).ok_or_else(|| format!("{text}: type {} has no such port (ports: {})", kind.name, ports.join(", ")))
        };
        let fits = |a: (usize, &Port), b: (usize, &Port)| a.0 != b.0 && a.1.joins.contains(&format!("{}/{}", modules[b.0].0.name, b.1.name).as_str());
        for (i, cable) in self.cables.iter().enumerate() {
            let bad = |e: String| Problem::new(C::Conflict, format!("cables[{i}]"), format!("cable {}", e));
            let [a, b] = [find(&cable.ends[0]).map_err(bad)?, find(&cable.ends[1]).map_err(bad)?];
            if !fits(a, b) {
                return Err(bad(format!("{} to {}: iris joins {} only to {}", cable.ends[0], cable.ends[1], cable.ends[0], a.1.joins.join(", "))));
            }
            for ((from, port), to, end) in [(a, b, &cable.ends[0]), (b, a, &cable.ends[1])] {
                if cabled.insert((from, port.name), to.0).is_some() {
                    return Err(bad(format!("{end}: another cable is on this port")));
                }
            }
        }
        // By type, then location, so the order of the list says nothing.
        let types = self.machine.profile.module_types();
        let mut order: Vec<usize> = (0..modules.len()).filter(|&i| !modules[i].0.ports.is_empty()).collect();
        order.sort_by_key(|&i| (types.iter().position(|t| *t == modules[i].0), modules[i].1));
        for i in order {
            let (kind, at) = &modules[i];
            // A brick other than a C-brick hangs off its first port; a C-brick's link goes to the other one.
            let up = &kind.ports[0];
            if self.cables.is_empty() && !cabled.contains_key(&(i, up.name)) {
                let ends = (0..modules.len()).flat_map(|m| modules[m].0.ports.iter().map(move |p| (m, p)));
                // The free one in its own rack first, and the I-brick's port B only when no X-brick waits for the G-brick.
                let mut free: Vec<_> = ends.filter(|e| fits((i, up), *e) && !cabled.contains_key(&(e.0, e.1.name))).collect();
                free.sort_by_key(|e| (modules[e.0].1.rack != at.rack, *modules[e.0].0 != X_BRICK, modules[e.0].1));
                if let Some(&(to, port)) = free.first() {
                    cabled.insert((i, up.name), to);
                    cabled.insert((to, port.name), i);
                }
            }
            match cabled.get(&(i, up.name)) {
                None if **kind != C_BRICK => {
                    return Err(Problem::new(C::Conflict, format!("modules[{i}]"), format!("{}/{} is on no cable: it goes to a free {}", own[i].at, up.name, up.joins.join(" or "))));
                }
                // The C-brick's L1 names the bricks behind it in its own rack.
                Some(&to) if **kind != C_BRICK && modules[to].1.rack != at.rack => {
                    return Err(Problem::new(C::NotOnMachine, format!("modules[{i}].at"), format!("module {}: iris has a brick only in the rack of the one it is cabled to, {}", own[i].at, own[to].at)));
                }
                _ => {}
            }
        }
        Ok(cabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Dump;

    fn config(text: &str) -> MachineConfig {
        MachineConfig::from_toml_str(text).unwrap()
    }

    const ORIGIN: &str = "[machine]\nprofile = \"origin3200_ip35\"\nflash = \"f\"\n";

    /// `machine.nodes` and the modules it stands for are one machine, wherever the graphics board goes, and the written-out form
    /// survives being saved.
    #[test]
    fn the_short_form_is_its_modules_written_out() {
        let board = |ty: &str, rest: &str| format!("[[devices]]\ntype = \"{ty}\"\n{rest}\n");
        for (profile, nodes, device, count, bricks) in [
            ("origin2000_ip27", "", "".to_string(), 1, "1"),
            ("origin2000_ip27", "nodes = 2", "".into(), 2, "1"),
            ("onyx2_ip27", "nodes = 2", "".into(), 2, "1"),
            ("origin3200_ip35", "", "".into(), 1, "001c04 001i14"),
            ("origin3200_ip35", "nodes = 2", "".into(), 2, "001c04 001c07 001i14"),
            ("onyx3000_ip35", "", "".into(), 1, "001c04 001i14 001g24"),
            ("onyx3000_ip35", "", board("vpro", "model = \"v12\""), 2, "001c04 001c07 001i14 001x11"),
            ("onyx3000_ip35", "", board("none", "at = \"graphics\"") + &board("kona", "model = \"ir3\"\nat = \"node1/xio11\""), 2, "001c04 001c07 001i14 001x11 001g24"),
        ] {
            let short = config(&format!("[machine]\nprofile = \"{profile}\"\ncpus = 2\nflash = \"f\"\n{nodes}\n{device}"));
            let modules = short.standard_modules();
            assert_eq!(modules.iter().map(|m| m.at.as_str()).collect::<Vec<_>>().join(" "), bricks, "{profile} {nodes} {device}");
            let mut long = config(&format!("[machine]\nprofile = \"{profile}\"\ncpus = 2\nflash = \"f\"\n{device}"));
            long.modules = modules;
            let back = config(&long.to_toml(Dump::Minimal).unwrap());
            let built = short.composition().unwrap();
            assert_eq!((built.nodes.len(), short.total_cpus()), (count, 2 * count));
            assert_eq!(built.nodes.last().unwrap().flash, Some(if count == 2 { "f.1" } else { "f" }.into()));
            for c in [&long, &back] {
                c.validate().unwrap();
                assert_eq!(c.composition().unwrap(), built, "{profile} {nodes} {device}");
            }
        }
    }

    /// A node board has its own processors, memory and flash where it says so, a brick is where its location puts it, and the
    /// C-brick cabled to the I-brick is the first node.
    #[test]
    fn a_node_board_differs_where_it_says_so() {
        let cfg = config(&format!("{ORIGIN}cpus = 2\n[[modules]]\nat = \"001c04\"\ntype = \"c-brick\"\nnodes = [{{ cpus = 4, banks = [512, 512, 0, 0], flash = \"own\" }}]\n\
            [[modules]]\nat = \"001c10\"\ntype = \"c-brick\"\n[[modules]]\nat = \"001i14\"\ntype = \"i-brick\"\n\
            [[cables]]\nends = [\"001i14/a\", \"001c10/xio\"]\n[[cables]]\nends = [\"001c04/link\", \"001c10/link\"]\n"));
        cfg.validate().unwrap();
        let nodes = cfg.composition().unwrap().nodes;
        let of = |n: &NodeBoard| (n.name.clone(), n.cpus, n.banks.clone(), n.flash.clone().unwrap(), n.io.is_some());
        assert_eq!(of(&nodes[0]), ("001c10".into(), 2, vec![256, 256], "f".into(), true));
        assert_eq!(of(&nodes[1]), ("001c04".into(), 4, vec![512, 512], "own".into(), false));
        assert_eq!(cfg.total_cpus(), 6);
        let deskside = config("[machine]\nprofile = \"origin2000_ip27\"\n[[modules]]\nat = \"5\"\ntype = \"origin2000\"\nnodes = [{}, { cpu = \"r12000\", banks = [256] }]\n");
        deskside.validate().unwrap();
        let nodes = deskside.composition().unwrap().nodes;
        assert_eq!((nodes[1].name.as_str(), nodes[1].module.rack, nodes[1].cpu.name(), nodes[0].cpu.name()), ("5/n2", 5, "r12000_270".into(), deskside.cpu().name()));
    }

    /// The order of the list changes nothing: the modules are cabled and numbered by where they are.
    #[test]
    fn the_order_of_the_list_says_nothing() {
        let v12 = "[[devices]]\ntype = \"vpro\"\nmodel = \"v12\"\n";
        for text in ["[machine]\nprofile = \"origin3200_ip35\"\nnodes = 2\n".to_string(), format!("[machine]\nprofile = \"onyx3000_ip35\"\n{v12}")] {
            let mut cfg = config(&text);
            let built = cfg.composition().unwrap();
            cfg.modules = cfg.standard_modules();
            cfg.origin3200.c_bricks = None;
            for _ in 0..cfg.modules.len() {
                cfg.modules.rotate_left(1);
                assert_eq!(cfg.composition().unwrap(), built, "{:?}", cfg.modules);
            }
            cfg.modules.reverse();
            assert_eq!(cfg.composition().unwrap(), built, "{:?}", cfg.modules);
        }
    }

    /// No two node boards keep their flash in one file, whichever of them names it.
    #[test]
    fn node_boards_do_not_share_a_flash_file() {
        for (first, second, key) in [("x", "x", 1), ("", "f", 1), ("f.1", "", 0)] {
            let node = |f: &str| if f.is_empty() { "{}".to_string() } else { format!("{{ flash = \"{f}\" }}") };
            let e = config(&format!("[machine]\nprofile = \"origin2000_ip27\"\nflash = \"f\"\n[[modules]]\nat = \"1\"\ntype = \"origin2000\"\nnodes = [{}, {}]\n", node(first), node(second))).check().unwrap_err();
            assert_eq!((e.code, e.key), (C::Conflict, format!("modules[0].nodes[{key}].flash")), "{first} {second}: {}", e.message);
        }
    }

    /// The machine's `banks` are checked only when a node board has them, with that board's processor.
    #[test]
    fn node_boards_with_their_own_memory_leave_the_machines_alone() {
        let of = |second: &str| config(&format!("banks = [3]\n[machine]\nprofile = \"origin2000_ip27\"\n[[modules]]\nat = \"1\"\ntype = \"origin2000\"\nnodes = [{{ banks = [128] }}, {{ {second} }}]\n")).check();
        assert_eq!(of("banks = [128]"), Ok(()));
        assert_eq!(of("cpus = 2").unwrap_err().key, "banks[0]");
        // The machine's own r10000 takes no 256 MB bank.
        let two = |second: &str| config(&format!("banks = [256, 256]\ndevices = []\n[machine]\nprofile = \"origin2000_ip27\"\n[[modules]]\nat = \"1\"\ntype = \"origin2000\"\nnodes = [{{ cpu = \"r12000\" }}, {second}]\n")).check();
        assert_eq!(two("{ cpu = \"r12000\" }"), Ok(()));
        assert_eq!(two("{}").unwrap_err().key, "banks[0]");
    }

    /// What iris does not build is refused by its name, with the key at fault.
    #[test]
    fn a_refusal_names_the_module_the_port_or_the_cable() {
        let list = |bricks: &[&str], cables: &[[&str; 2]], extra: &str| {
            let kind = |at: &str| match at.trim_start_matches(|c: char| !c.is_ascii_lowercase()).as_bytes()[0] { b'c' => "c-brick", b'i' => "i-brick", b'r' => "r-brick", b'g' => "g-brick", _ => "x-brick" };
            let modules: String = bricks.iter().map(|at| format!("[[modules]]\nat = \"{at}\"\ntype = \"{}\"\n{extra}\n", kind(at))).collect();
            modules + &cables.iter().map(|[a, b]| format!("[[cables]]\nends = [\"{a}\", \"{b}\"]\n")).collect::<String>()
        };
        for (text, key, names) in [
            (list(&["001c04", "001i14", "001r19"], &[], ""), "modules[2].type", "module 001r19: iris has no r-brick"),
            (list(&["001c04", "001c07", "001c10", "001i14"], &[], ""), "modules[2].type", "at most 2 of type c-brick"),
            (list(&["001c04", "001i14", "001g24"], &[], ""), "modules[2].type", "no g-brick for the SGI Origin 3200"),
            (list(&["001c04", "001c04"], &[], ""), "modules[1].at", "two modules"),
            (list(&["001c04", "001i04"], &[], ""), "modules[1].at", "the other is 001c04"),
            (list(&["+01c04", "001i14"], &[], ""), "modules[0].at", "as 001c04"),
            (list(&["1c4", "001i14"], &[], ""), "modules[0].at", "as 001c04"),
            (list(&["001c04"], &[], ""), "modules", "needs a module of type i-brick"),
            (list(&["001c04", "002i14"], &[], ""), "modules[1].at", "only in the rack"),
            (list(&["001c04", "001c07", "001i14"], &[["001c04/xio", "001i14/a"]], ""), "cables", "001c07/link"),
            (list(&["001c04", "001i14"], &[["001c04/xio", "001i14/b"]], ""), "cables[0]", "001c04/xio to 001i14/b"),
            (list(&["001c04", "001i14"], &[["001c04/xio", "001i14/9"]], ""), "cables[0]", "no such port (ports: a, b)"),
            (list(&["001c04", "001i14"], &[["001c04/xio", "001c07/link"]], ""), "cables[0]", "no module is at 001c07"),
            (list(&["001c04", "001i14"], &[["001c04/xio", "001i14/a"], ["001i14/a", "001c04/xio"]], ""), "cables[1]", "another cable"),
            (list(&["001c04"], &[], "nodes = [{}, {}]"), "modules[0].nodes", "type c-brick holds one node board"),
            (list(&["001i14"], &[], "nodes = [{}]"), "modules[0].nodes", "type i-brick holds no node board"),
            (list(&["001c04", "001i14"], &[], "").replacen("c-brick\"\n", "c-brick\"\nnodes = [{ banks = [128] }]\n", 1), "modules[0].nodes[0].banks", "node board 001c04"),
            ("[[cables]]\nends = [\"a\", \"b\"]\n".into(), "cables", "none is listed"),
        ] {
            let e = config(&format!("{ORIGIN}{text}")).check().unwrap_err();
            assert!(e.key == key && e.message.contains(names), "{text}: {e:?}");
        }
        for nodes in ["profile = \"origin3200_ip35\"\nnodes = 1", "profile = \"origin2000_ip27\"\nnodes = 1"] {
            let both = MachineConfig::from_toml_str(&format!("[machine]\n{nodes}\n{}", list(&["001c04", "001i14"], &[], ""))).unwrap_err();
            assert!(both.to_string().contains("the [[modules]] listed say how many"), "{both}");
        }
        let one_box = config(&format!("[machine]\nprofile = \"fuel_ip34\"\n{}", list(&["001c04"], &[], ""))).check().unwrap_err();
        assert_eq!((one_box.code, one_box.key.as_str()), (C::NotOnMachine, "modules"));
        let bare = config(&format!("[machine]\nprofile = \"onyx3000_ip35\"\n{}", list(&["001c04", "001i14"], &[], ""))).check().unwrap_err();
        assert!(bare.message.contains("001c04 has no graphics brick") && bare.message.contains("needs g-brick"), "{bare:?}");
    }
}
