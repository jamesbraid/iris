//! The Origin 3200 and the Onyx 3000: one or two C-bricks, each a Bedrock node with one, two or four 400 MHz R12000s,
//! and an I-brick on the first C-brick's XIO connector carrying the base I/O. Two C-bricks are joined
//! by a direct NUMAlink with no router.
//!
//! Selected with `[machine] profile = "origin3200_ip35"` or `"onyx3000_ip35"`; `[origin3200]` selects
//! the C-brick count, console and flash, and `[onyx3000]` takes its keys. `banks` is
//! per C-brick (256 + 256 MiB by default). The first C-brick's L1 is the console.
//!
//! The I-brick is an XBridge whose heads E and F are widgets 14 and 15, its host port A (widget 10)
//! connected to the C-brick; head F's bus (the IO7) holds a Fibre Channel adapter at device 1 (always
//! attached, with the disks of `[fibre_channel]`, 64-bit data phases), the IOC3 at 4 and USB at 5. Port B
//! ([`SPARE_PORT`]) is declared and empty.
//!
//! The Onyx 3000's graphics entry (`kona` or `vpro`) picks the graphics brick, and `c_bricks` the
//! C-bricks. Only ir3's widget 11 is established; the rest is the model's composition.
//! `model = "ir3"` is a single-pipe G-brick: the pipe sits at widget 11 of the I-brick's XBridge
//! ([`SPARE_PORT`]), its DMA and interrupts reaching the first C-brick through the XBridge's host
//! port, with one or two C-bricks. `model = "v12"` puts a V-brick (an XBridge and the V12 at
//! widget 8) on the second C-brick's own XIO connector, so it needs two (its default); the V-brick's
//! connection to a C-brick is established, its having no PCI devices inferred.
//!
//! # What is approximated here
//!
//! - A C-brick holds two or four processors; `[machine] cpus` populates one, two or four on each.
//!   The positions left empty are listed absent in a fresh flash, and the L1 names one PIMM for each
//!   processor interface in use (the real module count for a population is not established).
//! - The low nibble of the board identification word is a choice: 2 is the 400 MHz, 8 MiB row.
//! - The I-brick's L1 is a stub: the first C-brick's answers its bay and letter and the rest as its own.
//! - The IEEE 1394 controller is not modelled, so the PROM prints `No 1394 Firewire found on BASEIO`.
//! - The IO7's IOC3 is the Fuel's with the placeholder subsystem id `0xffff`.
//! - The V12's widget: 8 and 12 are equal candidates from the X-brick's slot table; 8 is the choice
//!   ([`VPRO_WIDGET`]). The V-brick's XBridge has both PCI heads, empty, as the chip always does.
//! - The V-brick's controller answers as an X-brick (`[[modules]]` `v-brick`): the type letter, and a stub serving
//!   every other request as its C-brick's; its real board records are not established.
//! - The G-brick's L1 and its link are not modelled; the pipe is a widget of the I-brick's XBridge
//!   (established: each pipe sits at widget 11 of an I-brick or X-brick XBridge over a direct link;
//!   one behind an N-brick is not modelled).
//! - The I-brick's controller lists the G-brick at port 2 of its attached-brick reply, letter `G`, at
//!   bay 24 unless `[[modules]]` says otherwise (the model's choice; the PROM needs a name there or takes the port for a second host).
//! - The status bar's activity bits and clock blink are not wired: the pipe's status has its own counters.
//! - Which products an Onyx 3000 takes follows `KonaHost::Onyx3000`: InfiniteReality3 only on a G-brick.
//! - The I-brick has no PS/2 path (observed in the PROM run), so without a USB keyboard in its OHCI the
//!   PROM prints "Cannot connect to keyboard" and the board draws nothing; with one, `console = g` works.
//!
//! Board composition ported from hw/mips/sgi/sn-machine.c and
//! hw/mips/sgi/sn1-node.c in jamesbraid/qemu-sgi-origami, where no Onyx 3000 hardware graph has been captured.

use crate::config::{MachineConfig, MachineProfile};
use crate::cpu::parts::{self, Part};
use crate::dev::bedrock::{Bedrock, Population};
use crate::dev::bedrock_flash::{FirmwareRecord, Flash, Header};
use crate::clock::Clock;
use crate::dev::ioc3::IO7;
use crate::dev::isp2200::card::Card;
use crate::dev::kona::{Kona, KonaConfig};
use crate::dev::l1::{AttachedBrick, BoardIdentity, ComputeNode, L1Config, L1};
use crate::dev::battery_clock::YearBase;
use crate::dev::timekeeper::Timekeeper;
use crate::dev::xbridge::{XBridge, HEAD_E, HEAD_F, HOST_WIDGET, PCI_ROUTING};
use crate::hptimer::TimerManager;
use crate::ip35::node::NodeSpec;
use crate::ip35::presence::PresenceHold;
use crate::dev::serial_dev::connect_l1_board;
use crate::ip35::{attach_ioc3, attach_usb, attach_vpro, xbridge_on};
use crate::sn::BoardIo;
use crate::topology::{DeviceFamily, MachineSlotKind};
use crate::sn::NodeBoard;
use crate::traits::{Device, Resettable, Saveable};
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

/// The processors an Origin 3200 C-brick is built with: the 400 MHz R12000
/// with an 8 MiB secondary cache.
pub const CPUS: &[&Part] = &[&parts::R12000_400_8M];

/// The C-brick's 400 MHz / 8 MiB PROM record selects these inputs; on a mismatch with the
/// processor's Config the PROM disables that processor slice, prints a notice and starts up. The
/// mode word is the stock IP35 PROM's row for that population (Config 0x5414a785); the machine type is 0,
/// the class the PROM derives from [`BOARD_ID`].
const FIRMWARE: FirmwareRecord = FirmwareRecord {
    cpu_mode_word: parts::R12000_400_8M_SYSCLK_200.mode_word,
    cpu_clock_hz: parts::R12000_400_8M_SYSCLK_200.part.mhz * 1_000_000,
    machine_type: 0,
    header: Header::Refreshed,
};

/// Bits 15:12 of the board identification word are the product code (0 is a C-brick) and the low
/// nibble the PROM's configuration row; 2 is the 400 MHz, 8 MiB row (a choice, not established).
const BOARD_ID: u64 = 2;

/// The L1's brick type character for a C-brick.
const L1_TYPE: u32 = 0x43;

/// A C-brick's node board and processor module as its L1 names them: the names are the product's,
/// the part and revision the marked placeholders the L1 model uses. None is observed.
const NODE_BOARD: BoardIdentity = BoardIdentity { name: "NODE", part: "NOTOBSERVED0", revision: "00" };
const PIMM: BoardIdentity = BoardIdentity { name: "PIMM", part: "NOTOBSERVED0", revision: "00" };

/// The second Crosstown2 port of the I-brick, declared with nothing connected to it.
const SPARE_PORT: u8 = 11;

/// The machine's C-bricks, the one with the I-brick first.
pub(crate) fn node_specs(cfg: &MachineConfig) -> Result<Vec<NodeSpec>, String> {
    let section = cfg.ip35_section();
    let revision = section.l1_revision.as_deref().map(crate::dev::l1::parse_revision).transpose()?;
    let nodes = cfg.composition().map_err(|p| p.message)?.nodes;
    (0u8..)
        .zip(nodes)
        .map(|(index, node)| {
            let processors = Population::populated_cpus(usize::from(node.cpus))?;
            let mut mac = cfg.network().mac;
            mac[5] = mac[5].wrapping_add(index);
            let mut l1 = L1Config {
                rack: node.module.rack,
                bay: node.module.bay,
                type_code: L1_TYPE,
                mac,
                brick_serial: Some(format!("EMUN{index:02}")),
                node_board: Some(NODE_BOARD),
                attached: node.io.map(|io| AttachedBrick { bay: io.at.bay, type_code: io.kind.letter.map_or(0, |c| c.to_ascii_uppercase().into()), graphics_bay: io.graphics }),
                compute_node: Some(ComputeNode { index, pimm_mask: pimm_mask(processors), pimm: PIMM }),
                ..Default::default()
            };
            if index == 0 {
                l1.revision = revision.or(l1.revision);
                l1.brick_serial = section.brick_serial.clone().or(l1.brick_serial);
            }
            Ok(NodeSpec {
                name: "C-brick",
                module: &parts::R12000_400_8M_SYSCLK_200,
                firmware: FIRMWARE,
                board_id: BOARD_ID,
                banks_mib: node.banks,
                processors,
                absent: absent_positions(processors),
                l1,
                flash: node.flash,
            })
        })
        .collect()
}

/// The processor positions of a C-brick populated as `processors` that hold nothing, as the letters
/// the PROM names them by: A and B are the slots of the first processor interface, C and D the
/// second's. A fresh flash lists them disabled.
fn absent_positions(processors: Population) -> &'static str {
    match processors.mask() {
        0b0001 => "BCD",
        0b0101 => "BD",
        0b0111 => "D",
        _ => "",
    }
}

/// The processor modules a C-brick populated as `processors` carries, a bit each: one for each
/// processor interface with a processor on it. Approximation: the real module count for a
/// population is not established.
fn pimm_mask(processors: Population) -> u8 {
    (0..2u8).filter(|&interface| (0..2).any(|slot| processors.populated(interface, slot))).fold(0, |mask, interface| mask | 1 << interface)
}

/// Head E's bus, "Bus 2": two slots at 1 and 2, the device numbers inferred.
pub(crate) const HEAD_E_SLOTS: &[(u8, MachineSlotKind, Option<&str>)] = &[(1, MachineSlotKind::PCI_SLOT, Some("bus2-slot1")), (2, MachineSlotKind::PCI_SLOT, Some("bus2-slot2"))];

/// Head F's bus, "Bus 1": the Fibre Channel adapter at 1, the IOC3 at 4, USB at 5, slots at 2 and 3 (inferred).
/// Device 0 is none: its INTA is the IOC3's SuperIO interrupt.
pub(crate) const HEAD_F_SLOTS: &[(u8, MachineSlotKind, Option<&str>)] = &[
        (1, MachineSlotKind::Fixed("qla2200"), None),
        (2, MachineSlotKind::PCI_SLOT, Some("bus1-slot2")),
        (3, MachineSlotKind::PCI_SLOT, Some("bus1-slot3")),
        (4, MachineSlotKind::Fixed("ioc3"), None),
        (5, MachineSlotKind::Fixed("ohci"), None),
        (6, MachineSlotKind::Fixed("ieee1394"), None),
    ];

/// The I-brick's Fibre Channel adapter, device 1 of head F.
const FIBRE_DEVICE: u8 = 1;

fn fibre_at() -> crate::slot_path::MachineSlotPath {
    format!("xio{HEAD_F}/pci0/{FIBRE_DEVICE}").parse().expect("a slot path")
}

/// The Origin 3200's and Onyx 3000's slots on the I-brick.
pub(crate) fn slots(s: &mut Vec<crate::topology::MachineSlot>, onyx: bool) {
    crate::topology::pci_bus_slots(s, &format!("xio{HEAD_E}/pci0"), "I-brick XBridge head E", HEAD_E_SLOTS);
    crate::topology::pci_bus_slots(s, &format!("xio{HEAD_F}/pci0"), "I-brick XBridge head F", HEAD_F_SLOTS);
    crate::topology::loop_slots(s, &fibre_at());
    crate::topology::ethernet_slot(s, &format!("xio{HEAD_F}/pci0/4/ethernet"), "ioc3");
    if onyx {
        graphics_slots(s);
    }
}

/// The I-brick's base I/O on `xbridge` (the first C-brick's crossbar): a Fibre Channel adapter at
/// device 1 of head F, the IOC3 and USB. Head F's link reset resets the IOC3 and USB, and any
/// other port's goes to `link_reset`, for a product with a board at the I-brick's other port.
fn build_baseio(
    cfg: &MachineConfig,
    l1s: &[Arc<L1>],
    xbridge: &Arc<XBridge>,
    timers: &Arc<TimerManager>,
    clock: &Clock,
    heartbeat: Arc<AtomicU64>,
    link_reset: impl Fn(u8) + Send + Sync + 'static,
) -> Result<BoardIo, String> {
    let l1 = &l1s[0];
    // IRIX on the IP35 machines counts the Timekeeper's year cell from 1968.
    let timekeeper = Arc::new(Timekeeper::with_nvram_file(Path::new(&cfg.nvram), YearBase::From(1968), timers.clock().clone())?);
    let mut resolved = crate::topology::DevicePlacement::new(cfg)?;
    for head in [HEAD_E, HEAD_F] {
        resolved.bind_pci(&format!("xio{head}/pci0"), xbridge.bus(head).clone())?;
    }
    let cards = resolved.build_cards(cfg, timers)?;
    if !cards.fibre.is_empty() {
        return Err("[[devices]] qla2200: the I-brick has its Fibre Channel adapter built in".into());
    }
    let cards = Arc::new(cards);
    // The I-brick's head F bus, from published `hinv -mv` of an Origin 3200, an Onyx 3000 and an
    // Origin 3400: QLogic 2200 at slot 1, IOC3 at 4, USB at 5 (1394 at 6 unmodelled). Head F as
    // widget 15 and E as 14 is inferred from the port letters; head E's bus is empty.
    let pci = xbridge.bus(HEAD_F);
    // The on-board Fibre Channel adapter, with the disks placed on its loop.
    let disks = resolved.card_loop(&fibre_at());
    let disk_refs = crate::dev::isp2200::card::disk_refs(&fibre_at(), &disks);
    let card = Card::open(&disks, cfg.ci, timers)?;
    card.attach(pci, FIBRE_DEVICE);
    // The slot runs 64-bit data phases, inferred from the PROM: its rings are right only if the
    // bridge reverses each adapter DMA doubleword as it does on such a slot.
    xbridge.set_dma_64bit(HEAD_F, FIBRE_DEVICE, true);
    eprintln!("iris: Fibre Channel on the I-brick, {} loop disk(s)", disks.len());
    let fibre = card.fc;
    fibre.set_heartbeat(heartbeat.clone());
    let ioc3 = attach_ioc3(timers, pci, &IO7, l1, &timekeeper);
    ioc3.set_heartbeat(heartbeat);
    let eth = ioc3.eth().expect("the IO7's IOC3 has Ethernet").clone();
    // The I-brick's keyboard and mouse are USB, not the IOC3's PS/2 ports.
    let usb = attach_usb(pci, &ioc3, timers, true, resolved.keyboard().is_some())?;
    let (reset_ioc3, reset_usb) = (ioc3.clone(), usb.clone());
    xbridge.set_reset_output(Arc::new(move |port| {
        if port == HEAD_F {
            reset_ioc3.power_on();
            reset_usb.power_on();
        }
        link_reset(port);
    }));
    xbridge.register_locks();
    ioc3.register_locks();
    fibre.register_locks();
    let section = cfg.ip35_section();
    let (console, keys) = connect_l1_board(
        cfg,
        cfg.machine.profile.product_name().unwrap_or_default(),
        ["IOC3 A", "IOC3 B"],
        (section.l1_port, section.l1_log.as_deref()),
        [&|b| l1.set_serial_backend(b), &|b| ioc3.set_serial_backend(0, b), &|b| ioc3.set_serial_backend(1, b)],
    )?;
    let (reset_xbridge, reset_ioc3, reset_usb, reset_clock) = (xbridge.clone(), ioc3.clone(), usb.clone(), timekeeper.clone());
    // `scsi2` and `cow2`: the Fibre Channel loop's disks.
    let monitor: Vec<Arc<dyn Device>> = vec![ioc3.ps2(), fibre.clone(), crate::pci::pci_host_commands("XBridge", &[xbridge.bus(HEAD_E), pci], None)];
    let scsi_fibre = fibre.clone();
    let blocking_usb = usb.clone();
    let snapshot = crate::sn::IoSnapshot {
        // The XBridge last: its loaded registers send the node its interrupts.
        parts: vec![
            ("ioc3".into(), ioc3.clone() as Arc<dyn Saveable + Send + Sync>),
            ("eth".into(), eth.clone()),
            ("usb".into(), usb.clone()),
            ("fibre".into(), fibre.clone()),
            ("timekeeper".into(), timekeeper.clone()),
            ("xbridge".into(), xbridge.clone()),
        ],
        disks: disk_refs,
        disk_slots: vec![(fibre_at(), crate::sn::DiskPlacement::LoopIds)],
        refusal: None,
        blockers: vec![Arc::new(move || blocking_usb.snapshot_blocker())],
        cards: None,
        vpro: Vec::new(),
    };
    let devices: Vec<Arc<dyn Device>> = vec![ioc3.clone(), usb, fibre];
    Ok(BoardIo {
        devices,
        reset: Box::new(move || {
            reset_xbridge.power_on();
            reset_ioc3.power_on();
            reset_usb.power_on();
            reset_clock.power_on();
        }),
        at_batch: None,
        monitor,
        ps2: ioc3.ps2(),
        flush_nvram: Box::new(move || timekeeper.flush_nvram()),
        console,
        keys,
        attach_net: Box::new(move |link| eth.attach(link)),
        disks: Box::new(move |f| {
            use crate::scsi_monitor::ScsiTargets;
            f(&[scsi_fibre.scsi_bus()])
        }),
        disc_changer: None,
        scratch: None,
        displays: Vec::new(),
        status: None,
        fasttick: None,
        cpus: None,
        gpu_faults: Vec::new(),
        snapshot: Some(snapshot),
    }
    .with_cards(&cards))
}

/// Where an InfiniteReality pipe sits: widget 11 of the I-brick's XBridge,
/// its port B.
pub(crate) const PIPE_WIDGET: u8 = SPARE_PORT;

/// The V-brick's V12 at widget 8 of its XBridge. Approximation: no V-brick widget listing is
/// captured; 8 and 12 are equal candidates from the X-brick's slot table.
pub(crate) const VPRO_WIDGET: u8 = 8;

/// With no slot named a V12 takes the V-brick's port and a pipe the I-brick's; the other boards need the slot named.
fn graphics_slots(s: &mut Vec<crate::topology::MachineSlot>) {
    use crate::config::GraphicsBoard::{Ir3, V12};
    let at = format!("node1/xio{VPRO_WIDGET}");
    crate::topology::open_slot(s, &at, &[DeviceFamily::Gfx], &[]);
    crate::topology::boards(s, &at, &[V12], None);
    crate::topology::named_boards(s, &at, &[Ir3]);
    let at = format!("xio{PIPE_WIDGET}");
    crate::topology::open_slot(s, &at, &[DeviceFamily::Gfx], &["graphics"]);
    crate::topology::boards(s, &at, &[Ir3], Some(Ir3));
    for widget in (8..HEAD_E).filter(|&w| w != HOST_WIDGET && w != VPRO_WIDGET) {
        let at = format!("node1/xio{widget}");
        crate::topology::open_slot(s, &at, &[DeviceFamily::Gfx], &[]);
        crate::topology::named_boards(s, &at, &[Ir3, V12]);
    }
}

/// The C-brick whose XIO link reaches the graphics board and its widget there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GraphicsPort {
    pub node: usize,
    pub widget: u8,
}

/// Where the board is placed.
pub(crate) fn graphics_port(cfg: &MachineConfig) -> Result<GraphicsPort, String> {
    let at = crate::topology::DevicePlacement::new(cfg)?.graphics().cloned();
    let (node, widget) = at.and_then(|at| at.xio_port()).unwrap_or((0, PIPE_WIDGET));
    Ok(GraphicsPort { node: node.into(), widget })
}

/// The I-brick on the first C-brick and the Onyx 3000's graphics brick behind it, and for C-bricks
/// of several processors the holds their PROM's processor join needs.
pub(crate) fn build_io(cfg: &MachineConfig, nodes: &[NodeBoard<Bedrock, Flash>], l1s: &[Arc<L1>], timers: &Arc<TimerManager>, clock: &Clock) -> Result<BoardIo, String> {
    let mut io = build_bricks(cfg, nodes, l1s, timers, clock)?;
    // One hold for each C-brick of several: the join is a node's own, between its two processor
    // interfaces. Any processor's batch boundary runs every node's check.
    let mut holds = Vec::new();
    for (n, (node, board)) in nodes.iter().zip(cfg.composition().map_err(|p| p.message)?.nodes).enumerate().filter(|(_, (_, board))| board.cpus > 1) {
        let hold = PresenceHold::new(Population::populated_cpus(board.cpus.into())?, clock.clone(), &node.chip);
        if let Some(s) = io.snapshot.as_mut() {
            s.parts.push((format!("presence{n}").into(), hold.clone()));
            let hold = hold.clone();
            s.blockers.push(Arc::new(move || hold.snapshot_blocker()));
        }
        holds.push((hold, node.first_cpu..node.first_cpu + usize::from(board.cpus)));
    }
    if !holds.is_empty() {
        let (at_batch, on_reset, of_cpus) = (holds.clone(), holds.clone(), holds);
        io.at_batch = Some(Arc::new(move || at_batch.iter().for_each(|(hold, _)| hold.at_batch())));
        let base_reset = std::mem::replace(&mut io.reset, Box::new(|| {}));
        io.reset = Box::new(move || {
            on_reset.iter().for_each(|(hold, _)| hold.reset());
            base_reset();
        });
        io.cpus = Some(Box::new(move |all| {
            for (hold, cpus) in &of_cpus {
                hold.set_cpus(&all[cpus.clone()]);
            }
        }));
    }
    Ok(io)
}

/// The I-brick on the first C-brick, and the Onyx 3000's graphics board where [`placement`] puts it:
/// a widget of the I-brick's XBridge on the first C-brick, or of an XBridge of its own (no PCI
/// devices) on another's XIO connector. Its DMA and interrupts go through that C-brick's Bedrock.
fn build_bricks(cfg: &MachineConfig, nodes: &[NodeBoard<Bedrock, Flash>], l1s: &[Arc<L1>], timers: &Arc<TimerManager>, clock: &Clock) -> Result<BoardIo, String> {
    let xbridge = xbridge_on(&nodes[0].chip);
    // The status bar's activity bits and the monitor's `speed` and `ticks`,
    // with a display or without.
    let heartbeat = Arc::new(AtomicU64::new(0));
    // CPU 0's tick counter is its Compare count, wired with the CPUs (`sn`).
    let status = crate::status::MachineStatus::without_ticks(heartbeat.clone());
    status.set_scsi_wide(true);
    if cfg.machine.profile != MachineProfile::Onyx3000Ip35 {
        let mut io = build_baseio(cfg, l1s, &xbridge, timers, clock, heartbeat, |_| {})?;
        io.status = Some(status);
        return Ok(io);
    }
    let GraphicsPort { node, widget } = graphics_port(cfg)?;
    let on_ibrick = node == 0;
    let bedrock = &nodes[node].chip;
    let bridge = if on_ibrick { xbridge.clone() } else { xbridge_on(bedrock) };
    let brick = if on_ibrick { "the I-brick".to_string() } else { format!("the graphics brick of C-brick {node}") };
    // What a link reset of the board's port does, what a machine reset does, and the board's
    // entries in the machine's lists.
    type Hook = Arc<dyn Fn() + Send + Sync>;
    let board = cfg.graphics_entry().ok_or("the Onyx 3000 needs a graphics board")?;
    let (link_reset, power_on, attach_board): (Hook, Hook, Box<dyn FnOnce(&mut BoardIo)>) = if board.model.is_vpro() {
        let vpro = attach_vpro(cfg, bedrock, widget, bedrock.interrupt_sender(widget, None), &status, |vpro| Ok(bridge.attach_widget(widget, vpro)))?;
        eprintln!("iris: {} at widget {widget} of {brick}", board.label());
        // A link reset of the V12's port resets the board behind it.
        let (weak, reset) = (Arc::downgrade(&vpro), vpro.clone());
        (
            Arc::new(move || {
                if let Some(vpro) = weak.upgrade() {
                    vpro.power_on();
                }
            }),
            Arc::new(move || reset.power_on()),
            Box::new(move |io| {
                if let Some(s) = io.snapshot.as_mut() {
                    s.vpro.push(("vpro".into(), vpro.clone()));
                }
                io.displays.push(vpro.display());
                io.gpu_faults.push(vpro.gpu_fault());
                io.monitor.push(vpro.clone());
                io.devices.push(vpro);
            }),
        )
    } else {
        let product = crate::dev::kona::KonaProduct::of_board(board.model).ok_or_else(|| format!("{} is not a board of the Onyx 3000", board.model))?;
        let pipe = attach_ir3(bedrock, &bridge, cfg, KonaConfig::new(product, board.raster_managers.into())?, &board, &status, widget)?;
        eprintln!("iris: {} on the G-brick at widget {widget} of {brick}", product.spec().label);
        // A link reset of the pipe's port resets the widget's Crosstalk registers, not the board.
        let (weak, reset) = (Arc::downgrade(&pipe), pipe.clone());
        (
            Arc::new(move || {
                if let Some(pipe) = weak.upgrade() {
                    pipe.link_reset();
                }
            }),
            Arc::new(move || reset.power_on()),
            Box::new(move |io| {
                if let Some(s) = io.snapshot.as_mut() {
                    s.refusal.get_or_insert_with(|| "its InfiniteReality pipe has no saved state wired in".into());
                }
                io.displays.push(pipe.display());
                io.monitor.push(pipe.clone());
                io.devices.push(pipe);
            }),
        )
    };
    let at_port = move |port: u8| {
        if port == widget {
            link_reset();
        }
    };
    let mut io = if on_ibrick {
        build_baseio(cfg, l1s, &xbridge, timers, clock, heartbeat, at_port)?
    } else {
        bridge.set_reset_output(Arc::new(at_port));
        bridge.register_locks();
        build_baseio(cfg, l1s, &xbridge, timers, clock, heartbeat, |_| {})?
    };
    attach_board(&mut io);
    io.status = Some(status);
    // A graphics brick's own XBridge after the board behind it.
    if let Some(s) = io.snapshot.as_mut().filter(|_| !on_ibrick) {
        s.parts.push(("graphics_xbridge".into(), bridge.clone()));
    }
    let base_reset = std::mem::replace(&mut io.reset, Box::new(|| {}));
    let own_bridge = (!on_ibrick).then_some(bridge);
    io.reset = Box::new(move || {
        base_reset();
        if let Some(bridge) = &own_bridge {
            bridge.power_on();
        }
        power_on();
    });
    Ok(io)
}

/// An InfiniteReality pipe at `widget` of `xbridge` (11 of the I-brick's): DMA enters Bedrock as that
/// widget's inbound traffic, interrupt packets go to the address the driver programs, defaulting to
/// the host port.
fn attach_ir3(
    bedrock: &Arc<Bedrock>,
    xbridge: &Arc<XBridge>,
    cfg: &MachineConfig,
    kona: KonaConfig,
    board: &crate::devices::BoardConfig,
    status: &Arc<crate::status::MachineStatus>,
    widget: u8,
) -> Result<Arc<Kona>, String> {
    let kona = kona.with_host_widget(HOST_WIDGET)?.with_widget(widget)?.with_pool(cfg.graphics.threads(crate::config::VPRO_GRAPHICS_THREADS), cfg.graphics.tile);
    let flash = board.flash.as_deref().map(|p| crate::dev::kona::flash_file(Path::new(p))).transpose()?;
    // Its interrupt packets are the chip's inbound writes from that widget, to
    // the address the driver programmed.
    let pipe = Kona::new(kona, bedrock.inbound(widget), bedrock.inbound(widget), status.clone(), flash)?;
    bedrock.io.connect_widget(widget, xbridge.attach_widget(widget, pipe.clone()));
    Ok(pipe)
}

#[cfg(test)]
mod tests;
