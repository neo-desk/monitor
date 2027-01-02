//! System Monitor: processes, CPU, memory, disks and network.
//!
//!     cargo run -p neo-monitor
//!     cargo run -p neo-monitor -- --snapshot target/snapshots
//!
//! It is a reactive app: readings are taken on a timer and held, the charts
//! are a fold over them, each choice (the page, the filter, the order) is
//! held from what chose it, and what is done to processes is an event.

// Release builds on Windows open no console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ask;
mod detail;
mod energy;
mod evidence;
mod heat;
mod hwinfo;
mod inspect;
mod meters;
mod net;
mod power;
mod sensors;
#[cfg(target_os = "macos")]
mod smc;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use neo::frp::{Behavior, Event, Mut, Sink};
use neo::prelude::*;
use neo::{Inputs, Key, KeyEvent, Outputs, Proxy, Reactive, Size};
use neo_desktop::Desktop;
use neo_desktop::control::{Commands, Effect, Reply};
use neo_desktop::reactive::Shared;
use neo_desktop::fs::{human_bytes_binary, human_size};
use neo_desktop::ui::{SIDEBAR_W, nav_item, notice, pane, section, split};
use serde_json::json;
use sysinfo::{Disks, Networks, Pid, ProcessRefreshKind, ProcessesToUpdate, Signal, System, UpdateKind, Users};

const HISTORY: usize = 60;
const SAMPLE: Duration = Duration::from_millis(1500);
const MAX_PROCESSES: usize = 150;
/// The window's size before it has said what it is.
const START: Size = Size::new(1060.0, 700.0);
/// Narrower than this, the sidebar is a rail of icons, and the meters go.
const RAIL_BELOW: f32 = 720.0;
const RAIL_W: f32 = 56.0;
/// The room a process's name is given at the least in a small window,
/// before other columns are.
const NAME_W: f32 = 120.0;
/// Shorter than this, the sidebar's pages don't fit under one another with
/// room to spare, and it is a rail of icons too.
const RAIL_SHORTER: f32 = 340.0;
/// Shorter than this, the sidebar has no room for the meters under its pages.
const METERS_SHORTER: f32 = 480.0;
/// Narrower than this, the CPU column is the figure, without its bar.
const CPU_BAR_BELOW: f32 = 640.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Processes,
    Resources,
    Sensors,
    Energy,
    Network,
    Storage,
}

impl Page {
    const ALL: [Page; 6] = [Page::Processes, Page::Resources, Page::Sensors, Page::Energy, Page::Network, Page::Storage];

    /// Its name, as `monitor.page` takes it.
    fn id(self) -> &'static str {
        match self {
            Page::Processes => "processes",
            Page::Resources => "resources",
            Page::Sensors => "sensors",
            Page::Energy => "energy",
            Page::Network => "network",
            Page::Storage => "storage",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortBy {
    Name,
    User,
    Cpu,
    Memory,
    Swap,
    Energy,
    Threads,
    Pid,
}

/// One row of the process table, copied out of sysinfo on each sample.
#[derive(Clone, Debug)]
struct Proc {
    pid: Pid,
    name: String,
    user: String,
    /// Percent of the whole machine, 0 to 100.
    cpu: f32,
    memory: u64,
    virtual_memory: u64,
    /// The part of `memory` that is in RAM right now.
    resident: u64,
    threads: Option<u32>,
    /// Swapped-out bytes, on systems that report it cheaply for every process.
    swap: Option<u64>,
    /// The power it drew since the last sample, in watts, where that is known.
    energy: Option<f32>,
}

#[derive(Clone, Debug)]
enum Msg {
    Page(Page),
    /// Which programs are using the network, just asked.
    NetUsing(Vec<net::Using>),
    /// Take a reading now, as the timer does every [`SAMPLE`].
    Sample,
    Query(String),
    Sort(SortBy),
    Select(Pid),
    /// Show the selected process's threads, memory and swap.
    Inspect,
    CloseInspect,
    ThreadSort(detail::ThreadSort),
    /// A swap measurement finished, for the process with this ID.
    Swap(u32, Option<u64>),
    /// A reading from the sensor thread.
    Heat(sensors::Reading),
    /// A reading of the power meters.
    Power(meters::Reading),
    Move(isize),
    /// Move the selection's end, keeping where it began: Shift with an arrow.
    Extend(isize),
    /// Ask Apollo what the selected processes are.
    AskApollo,
    /// What was found out about them, to send with the question.
    FoundOut(String, String),
    End,
    ConfirmEnd,
    CancelEnd,
    /// `monitor.processes`, answered with the list as it stands.
    Processes(Reply),
    /// `monitor.process`, answered with the process of this ID.
    Process(u32, Reply),
    /// `monitor.energy`, answered with the latest power reading.
    Energy(Reply),
    /// The Settings entry and panel every Neo app has.
    Desktop(neo_desktop::DesktopMsg),
}

/// What System Monitor can be asked to do by name: from a key in its
/// settings file, a hook, or `neo run monitor.…`.
fn commands() -> Commands<Msg> {
    Commands::new("neo-monitor", "monitor")
        .with("page", "page: processes|resources|sensors|energy|network|storage", "Goes to the page named.", |a| {
            let name = a.text(0)?;
            Page::ALL.into_iter().find(|p| p.id().eq_ignore_ascii_case(name.trim())).map(Msg::Page).ok_or_else(|| format!("monitor.page takes processes, resources, sensors, energy, network or storage, not {name}"))
        })
        .effect(Effect::Change)
        .with("filter", "text: text", "Shows only the processes whose name has TEXT in it, or whose PID it is.", |a| Ok(Msg::Query(a.text(0)?)))
        .effect(Effect::Change)
        .add("filter.clear", "Shows every process again.", || Msg::Query(String::new()))
        .effect(Effect::Change)
        .with("sort", "column: name|user|cpu|memory|swap|energy|threads|pid", "Sorts the processes by the column named; again, the other way round.", |a| {
            let name = a.text(0)?;
            SORTS.iter().find(|(n, _)| n.eq_ignore_ascii_case(name.trim())).map(|(_, by)| Msg::Sort(*by)).ok_or_else(|| format!("monitor.sort takes one of {}, not {name}", SORTS.map(|(n, _)| n).join(", ")))
        })
        .effect(Effect::Change)
        .with("select", "pid: integer", "Selects the process whose ID is PID.", |a| Ok(Msg::Select(Pid::from_u32(a.number(0)? as u32))))
        .effect(Effect::Change)
        .add("select.next", "Selects the process below the one selected.", || Msg::Move(1))
        .effect(Effect::Change)
        .add("select.previous", "Selects the process above the one selected.", || Msg::Move(-1))
        .effect(Effect::Change)
        .add("select.extend-down", "Takes the process below into the selection.", || Msg::Extend(1))
        .effect(Effect::Change)
        .add("select.extend-up", "Takes the process above into the selection.", || Msg::Extend(-1))
        .effect(Effect::Change)
        .add("inspect", "Shows the selected process's threads, memory and swap.", || Msg::Inspect)
        .effect(Effect::Change)
        .add("inspect.close", "Goes back from a process's threads to the list.", || Msg::CloseInspect)
        .effect(Effect::Change)
        .add("ask-apollo", "Asks Apollo what the selected processes are.", || Msg::AskApollo)
        .effect(Effect::Outward)
        // Only asks first, but what it asks to do can't be undone.
        .add("end", "Asks whether to end the selected process.", || Msg::End)
        .effect(Effect::Outward)
        .add("end.confirm", "Ends the selected process, once asked whether to.", || Msg::ConfirmEnd)
        .effect(Effect::Outward)
        .add("end.cancel", "Leaves the selected process running after all.", || Msg::CancelEnd)
        .effect(Effect::Change)
        .query("processes", "", &format!("list {PROC}"), "The processes in the list, as filtered and sorted, the first first.", |_, reply| Ok(Msg::Processes(reply)))
        .effect(Effect::Read)
        .query("process", "pid: integer", PROC, "The process whose ID is PID, as last read.", |a, reply| Ok(Msg::Process(a.number(0)? as u32, reply)))
        .effect(Effect::Read)
        .query("energy", "", ENERGY, "The power the computer draws, as last read: the whole of it where that is metered, each reading, and the battery. In watts.", |_, reply| Ok(Msg::Energy(reply)))
        .effect(Effect::Read)
        .event("page", "page: processes|resources|sensors|energy|network|storage", "A page of System Monitor was gone to.")
        .event("inspected", "pid: integer, name?: text", "A process's threads, memory and swap were shown.")
        .event("apollo-asked", "pids: list integer, names: list text", "Apollo was asked what the selected processes are.")
        .event("process-ended", "pid: integer, name: text", "A process was asked to quit, and could be.")
        .desktop(Msg::Desktop)
}

/// A process, as `monitor.processes` and `monitor.process` answer: memory
/// and swap in bytes, CPU in percent of the whole machine, energy in watts.
const PROC: &str = "{pid: integer, name: text, user: text, cpu: number, memory: integer, threads?: integer, swap?: integer, energy?: number}";

/// What `monitor.energy` answers. `total` is the whole computer where
/// `whole` is true, and otherwise only the parts that are metered.
const ENERGY: &str = "{total?: number, whole?: bool, sources: list {part: text, name: text, origin: text, watts: number, measured: bool}, battery_percent?: number, battery_watts?: number, battery: text, missing: list text}";

fn energy_json(r: &meters::Reading) -> serde_json::Value {
    let total = r.total();
    let battery = match r.battery.as_ref().map(|b| b.charge) {
        None => "none",
        Some(meters::Charge::Discharging) => "discharging",
        Some(meters::Charge::Charging) => "charging",
        Some(meters::Charge::Full) => "full",
        Some(meters::Charge::Idle) => "idle",
    };
    json!({
        "total": total.as_ref().map(|t| t.watts),
        "whole": total.as_ref().map(|t| t.whole),
        "sources": r.sources.iter().map(|s| json!({ "part": s.part.id(), "name": s.name, "origin": s.origin, "watts": s.watts, "measured": s.measured })).collect::<Vec<_>>(),
        "battery_percent": r.battery.as_ref().and_then(|b| b.percent),
        "battery_watts": r.battery.as_ref().and_then(|b| b.watts),
        "battery": battery,
        "missing": r.missing,
    })
}

fn proc_json(p: &Proc) -> serde_json::Value {
    json!({ "pid": p.pid.as_u32(), "name": p.name, "user": p.user, "cpu": p.cpu, "memory": p.memory, "threads": p.threads, "swap": p.swap, "energy": p.energy })
}

/// The columns the processes sort by, as `monitor.sort` names them.
const SORTS: [(&str, SortBy); 8] = [("name", SortBy::Name), ("user", SortBy::User), ("cpu", SortBy::Cpu), ("memory", SortBy::Memory), ("swap", SortBy::Swap), ("energy", SortBy::Energy), ("threads", SortBy::Threads), ("pid", SortBy::Pid)];

/// Where a process's program is. The system does not always say, of one
/// that is not the user's own; `ps` is asked then, which may.
fn program_of(sys: &System, pid: Pid) -> Option<String> {
    let known = sys.process(pid).and_then(|p| p.exe()).map(|e| e.display().to_string()).filter(|e| !e.is_empty());
    known.or_else(|| {
        let out = neo_desktop::command("ps").args(["-p", &pid.as_u32().to_string(), "-o", "comm="]).output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_owned()).filter(|p| p.starts_with('/'))
    })
}

fn filled(n: usize) -> VecDeque<f32> {
    std::iter::repeat_n(0.0, n).collect()
}

fn push(q: &mut VecDeque<f32>, v: f32) {
    q.push_back(v);
    while q.len() > HISTORY {
        q.pop_front();
    }
}


/// The load average: how many processes were waiting to run, over one,
/// five and fifteen minutes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Load {
    one: f64,
    five: f64,
    fifteen: f64,
}

/// One reading of the whole computer, taken every [`SAMPLE`].
#[derive(Clone, Debug, Default)]
struct Reading {
    /// Percent of the whole machine.
    cpu: f32,
    /// Percent of memory in use.
    memory: f32,
    /// Memory pressure, and how the system grades it.
    pressure: Option<power::Pressure>,
    /// Bytes a second received and sent, over every interface.
    rx: f32,
    tx: f32,
    /// The interfaces worth showing.
    interfaces: Vec<net::Interface>,
    procs: Vec<Proc>,
    /// Each core's use, in percent.
    cores: Vec<f32>,
    load: Load,
    memory_used: u64,
    memory_total: u64,
    swap_used: u64,
    swap_total: u64,
}

/// What readings are taken from: the system's counters, kept from one
/// reading to the next to give rates.
struct Probe {
    sys: System,
    networks: Networks,
    users: Users,
    meter: power::Meter,
    /// The processor's power, and when it was read, from the meters' thread.
    processor: Arc<Mutex<Option<(f32, Instant)>>>,
    last_sample: Instant,
}

impl Probe {
    fn new() -> Self {
        Self { sys: System::new(), networks: Networks::new_with_refreshed_list(), users: Users::new_with_refreshed_list(), meter: power::Meter::default(), processor: Default::default(), last_sample: Instant::now() }
    }

    /// Reads the computer as it is now.
    fn read(&mut self) -> Reading {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_cpu().with_memory().with_user(UpdateKind::OnlyIfNotSet));
        self.networks.refresh(true);
        let total = self.sys.total_memory().max(1) as f32;
        let now = Instant::now();
        let secs = now.duration_since(self.last_sample).as_secs_f32().max(0.05);
        self.last_sample = now;
        let (rx, tx) = self.networks.list().values().fold((0u64, 0u64), |(r, t), n| (r + n.received(), t + n.transmitted()));
        let pids: Vec<u32> = self.sys.processes().values().filter(|p| p.thread_kind().is_none()).map(|p| p.pid().as_u32()).collect();
        let quick = inspect::quick(&pids);
        let shares: std::collections::HashMap<u32, f32> = self.sys.processes().values().filter(|p| p.thread_kind().is_none()).map(|p| (p.pid().as_u32(), p.cpu_usage())).collect();
        // A reading of the processor's meter older than a few seconds is not of now.
        let processor = self.processor.lock().ok().and_then(|p| *p).filter(|(_, at)| at.elapsed() < Duration::from_secs(6)).map(|(w, _)| w);
        let energy = self.meter.sample(&shares, processor);
        let procs = self
            .sys
            .processes()
            .values()
            .filter(|p| p.thread_kind().is_none())
            .map(|p| Proc {
                pid: p.pid(),
                name: p.name().to_string_lossy().into_owned(),
                user: p.user_id().and_then(|u| self.users.get_user_by_id(u)).map(|u| u.name().to_string()).unwrap_or_default(),
                // Of one core, as the system's own monitor and `top` give it: a
                // process busy on two cores reads 200%. Shared out over every
                // core instead, a process flat out on one of ten read 10% and
                // looked idle.
                cpu: p.cpu_usage(),
                // The footprint where the system keeps one, as its own
                // monitor shows; otherwise what is resident.
                memory: quick.get(&p.pid().as_u32()).and_then(|q| q.footprint).unwrap_or(p.memory()),
                virtual_memory: p.virtual_memory(),
                resident: p.memory(),
                threads: quick.get(&p.pid().as_u32()).and_then(|q| q.threads),
                swap: quick.get(&p.pid().as_u32()).and_then(|q| q.swap),
                energy: energy.get(&p.pid().as_u32()).copied(),
            })
            .collect();
        let load = System::load_average();
        Reading {
            cpu: self.sys.global_cpu_usage(),
            memory: self.sys.used_memory() as f32 / total * 100.0,
            pressure: power::pressure(),
            rx: rx as f32 / secs,
            tx: tx as f32 / secs,
            interfaces: net::interfaces(&self.networks, secs),
            procs,
            cores: self.sys.cpus().iter().map(|c| c.cpu_usage()).collect(),
            load: Load { one: load.one, five: load.five, fifteen: load.fifteen },
            memory_used: self.sys.used_memory(),
            memory_total: self.sys.total_memory(),
            swap_used: self.sys.used_swap(),
            swap_total: self.sys.total_swap(),
        }
    }

    /// What is known of `chosen`, for asking Apollo about them.
    fn asked_about(&self, chosen: &[Proc]) -> Vec<ask::About> {
        chosen.iter().map(|p| ask::About { name: p.name.clone(), pid: p.pid.as_u32(), user: p.user.clone(), program: program_of(&self.sys, p.pid), cpu: p.cpu, memory: p.memory }).collect()
    }

    /// What the system keeps of each, to hand: what started it, how, and
    /// when. Each one's parents, command line, seconds running and threads.
    fn known(&self, about: &[ask::About], procs: &[Proc]) -> Vec<Known> {
        about
            .iter()
            .map(|a| {
                let pid = Pid::from_u32(a.pid);
                let mut parents = vec![];
                let mut at = self.sys.process(pid).and_then(|p| p.parent());
                while let Some(p) = at.and_then(|p| self.sys.process(p)).filter(|_| parents.len() < 6) {
                    parents.push(p.name().to_string_lossy().into_owned());
                    at = p.parent();
                }
                let process = self.sys.process(pid);
                (parents, process.map(|p| p.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect()).unwrap_or_default(), process.map_or(0, |p| p.run_time()), procs.iter().find(|p| p.pid == pid).and_then(|p| p.threads))
            })
            .collect()
    }

    /// Asks the process `pid` to quit, and says what came of it.
    fn end(&self, pid: Pid, name: &str) -> (Tone, String, bool) {
        match self.sys.process(pid).map(|p| p.kill_with(Signal::Term).unwrap_or_else(|| p.kill())) {
            Some(true) => (Tone::Good, format!("Asked {name} ({pid}) to quit."), true),
            Some(false) => (Tone::Bad, format!("Could not end {name}. It may belong to another user."), false),
            None => (Tone::Warn, format!("{name} has already exited."), false),
        }
    }
}

/// A process's parents, command line, seconds running and threads.
type Known = (Vec<String>, Vec<String>, u64, Option<u32>);

/// What the charts show: the last [`HISTORY`] readings. A fold over them.
#[derive(Clone, Debug)]
struct History {
    cpu: VecDeque<f32>,
    memory: VecDeque<f32>,
    /// Memory pressure from 0 to 100.
    pressure: VecDeque<f32>,
    rx: VecDeque<f32>,
    tx: VecDeque<f32>,
}

impl Default for History {
    fn default() -> Self {
        Self { cpu: filled(HISTORY), memory: filled(HISTORY), pressure: filled(HISTORY), rx: filled(HISTORY), tx: filled(HISTORY) }
    }
}

impl History {
    fn with(&self, r: &Reading) -> History {
        let mut h = self.clone();
        push(&mut h.cpu, r.cpu);
        push(&mut h.memory, r.memory);
        if let Some(p) = r.pressure {
            push(&mut h.pressure, p.percent);
        }
        push(&mut h.rx, r.rx);
        push(&mut h.tx, r.tx);
        h
    }
}

/// The hottest CPU and GPU sensor at each reading of the sensors.
#[derive(Clone, Debug, Default)]
struct HeatHistory {
    cpu: VecDeque<f32>,
    gpu: VecDeque<f32>,
}

impl HeatHistory {
    fn with(&self, reading: &sensors::Reading) -> HeatHistory {
        let mut h = self.clone();
        // With no core sensor reporting, the chart follows the chips beside them.
        if let Some(t) = reading.hottest(sensors::Kind::Cpu).or_else(|| reading.beside_cpu()) {
            push(&mut h.cpu, t);
        }
        if let Some(t) = reading.hottest(sensors::Kind::Gpu) {
            push(&mut h.gpu, t);
        }
        h
    }
}

/// Which processes are selected, and whether ending the one is being
/// asked about. A fold over the messages that move it, each with the list
/// as it is sorted then.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Selection {
    selected: Option<Pid>,
    /// Where a selection of several began: they are those from here to
    /// `selected`, as the list is sorted. `None` when one is selected.
    anchor: Option<Pid>,
    confirm_end: bool,
}

impl Selection {
    fn after(self, m: &Msg, order: &[Pid]) -> Selection {
        let mut s = self;
        match m {
            Msg::Select(pid) => {
                if s.selected != Some(*pid) {
                    s.confirm_end = false;
                }
                s.selected = Some(*pid);
                s.anchor = None;
            }
            Msg::Move(d) => {
                let pos = s.selected.and_then(|sel| order.iter().position(|p| *p == sel));
                let next = match pos {
                    None => 0,
                    Some(i) => (i as isize + d).clamp(0, order.len().saturating_sub(1) as isize) as usize,
                };
                if let Some(p) = order.get(next) {
                    s.selected = Some(*p);
                    s.anchor = None;
                    s.confirm_end = false;
                }
            }
            Msg::Extend(d) => {
                // From the one selected, which stays one end of them.
                let began = s.anchor.or(s.selected);
                s = s.after(&Msg::Move(*d), order);
                s.anchor = began.filter(|b| Some(*b) != s.selected);
            }
            Msg::Inspect if s.selected.is_some() => s.confirm_end = false,
            Msg::End => s.confirm_end = s.selected.is_some(),
            Msg::CancelEnd | Msg::ConfirmEnd => s.confirm_end = false,
            _ => {}
        }
        s
    }
}

/// The processes as the list shows them: filtered by `query`, sorted.
fn sorted<'a>(procs: &'a [Proc], query: &str, sort: SortBy, descending: bool) -> Vec<&'a Proc> {
    let q = query.to_lowercase();
    let mut v: Vec<&Proc> = procs.iter().filter(|p| q.is_empty() || p.name.to_lowercase().contains(&q) || p.pid.to_string() == q).collect();
    v.sort_by(|a, b| {
        let o = match sort {
            SortBy::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            SortBy::User => a.user.cmp(&b.user).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            SortBy::Cpu => a.cpu.total_cmp(&b.cpu),
            SortBy::Memory => a.memory.cmp(&b.memory),
            SortBy::Swap => a.swap.cmp(&b.swap),
            SortBy::Energy => a.energy.unwrap_or(-1.0).total_cmp(&b.energy.unwrap_or(-1.0)),
            SortBy::Threads => a.threads.cmp(&b.threads),
            SortBy::Pid => a.pid.cmp(&b.pid),
        };
        if descending { o.reverse() } else { o }
    });
    v
}

/// Every process selected: the one, or those from where the selection
/// began to where it ends, in the order the list shows them.
fn chosen<'a>(procs: &'a [Proc], order: &[&'a Proc], s: Selection) -> Vec<&'a Proc> {
    let at = |pid: Option<Pid>| pid.and_then(|pid| order.iter().position(|p| p.pid == pid));
    match (at(s.selected), at(s.anchor)) {
        (Some(a), Some(b)) => order[a.min(b)..=a.max(b)].to_vec(),
        (Some(a), None) => vec![order[a]],
        // Filtered out of the list, it is still the one selected.
        (None, _) => s.selected.and_then(|pid| procs.iter().find(|p| p.pid == pid)).into_iter().collect(),
    }
}

/// The list as it stands: the latest reading, filtered and sorted.
#[derive(Clone)]
struct List {
    reading: Rc<Reading>,
    query: String,
    sort: SortBy,
    descending: bool,
}

impl List {
    fn sorted(&self) -> Vec<&Proc> {
        sorted(&self.reading.procs, &self.query, self.sort, self.descending)
    }

    fn order(&self) -> Vec<Pid> {
        self.sorted().iter().map(|p| p.pid).collect()
    }

    fn chosen(&self, s: Selection) -> Vec<Proc> {
        chosen(&self.reading.procs, &self.sorted(), s).into_iter().cloned().collect()
    }
}

/// What the window shows at a moment, gathered from the app's behaviors.
struct Screen {
    page: Page,
    reading: Rc<Reading>,
    disks: Rc<Disks>,
    cpu: VecDeque<f32>,
    memory: VecDeque<f32>,
    pressure: VecDeque<f32>,
    rx: VecDeque<f32>,
    tx: VecDeque<f32>,
    query: String,
    sort: SortBy,
    descending: bool,
    selected: Option<Pid>,
    anchor: Option<Pid>,
    confirm_end: bool,
    status: Option<(Tone, String)>,
    /// The process whose threads are shown in place of the process list.
    inspect: Option<detail::Inspect>,
    /// The latest temperatures and fan speeds, once the reader has answered.
    heat: Option<sensors::Reading>,
    cpu_heat: VecDeque<f32>,
    gpu_heat: VecDeque<f32>,
    /// Which programs are using the network, once it has been asked.
    net_using: Option<Vec<net::Using>>,
    /// The latest reading of the power meters, and the history of them.
    power: Option<(Rc<meters::Reading>, energy::PowerHistory)>,
    /// How wide the window is: a small tile shows less.
    width: f32,
    /// How tall: a short one has the pages as a rail, and no meters.
    height: f32,
}

impl Screen {
    fn sorted(&self) -> Vec<&Proc> {
        sorted(&self.reading.procs, &self.query, self.sort, self.descending)
    }

    fn selected_proc(&self) -> Option<&Proc> {
        self.selected.and_then(|pid| self.reading.procs.iter().find(|p| p.pid == pid))
    }

    fn chosen(&self) -> Vec<&Proc> {
        chosen(&self.reading.procs, &self.sorted(), Selection { selected: self.selected, anchor: self.anchor, confirm_end: self.confirm_end })
    }
}

/// System Monitor, as it starts: one reading taken.
struct Monitor {
    desktop: Desktop,
    probe: Probe,
    reading: Reading,
    history: History,
    /// The disks, as they were when it started.
    disks: Disks,
    page: Page,
    selected: Option<Pid>,
    net_using: Option<Vec<net::Using>>,
    /// How big the window is, until it says.
    size: Size,
}

impl Monitor {
    fn new() -> Self {
        let mut probe = Probe::new();
        let reading = probe.read();
        let history = History::default().with(&reading);
        Self { desktop: Desktop::load(), probe, reading, history, disks: Disks::new_with_refreshed_list(), page: Page::Processes, selected: None, net_using: None, size: START }
    }

    /// Takes another reading, as the timer does.
    fn sample(&mut self) {
        self.reading = self.probe.read();
        self.history = self.history.with(&self.reading);
    }
}

/// What a running System Monitor holds, for tests to look at.
#[cfg_attr(not(test), allow(dead_code))]
struct Running {
    probe: Rc<RefCell<Probe>>,
    reading: Behavior<Rc<Reading>>,
    history: Behavior<History>,
    page: Behavior<Page>,
    list: Behavior<List>,
    selection: Behavior<Selection>,
    status: Behavior<Option<(Tone, String)>>,
    shared: Shared<Msg>,
}

/// A key no widget took, with a process being inspected or not, and one
/// selected or not.
fn keys(k: &KeyEvent, inspecting: bool, selected: bool) -> Option<Msg> {
    if inspecting {
        return matches!(k.key, Key::Escape | Key::Backspace).then_some(Msg::CloseInspect);
    }
    match k.key {
        Key::Enter => selected.then_some(Msg::Inspect),
        Key::Up if k.modifiers.shift => Some(Msg::Extend(-1)),
        Key::Down if k.modifiers.shift => Some(Msg::Extend(1)),
        Key::Up => Some(Msg::Move(-1)),
        Key::Down => Some(Msg::Move(1)),
        Key::Delete => selected.then_some(Msg::End),
        Key::Escape => Some(Msg::CancelEnd),
        _ => None,
    }
}

/// Zips behaviors into nested pairs: `(a, (b, (c, d)))`.
macro_rules! zip_all {
    ($a:expr) => { $a.clone() };
    ($a:expr, $($rest:expr),+) => { $a.zip(&zip_all!($($rest),+), |a, rest| (a, rest)) };
}

impl Reactive for Monitor {
    type Message = Msg;
    type Handle = Running;

    fn build(self, io: Inputs<Msg>) -> (Outputs<Msg>, Running) {
        let Monitor { desktop, probe, reading, history, disks, page, selected, net_using, size } = self;
        let ui = io.ui.clone();
        let shared = Shared::with(&io, desktop, commands(), ui.filter_map(|m| if let Msg::Desktop(d) = m { Some(d) } else { None }));
        let proxy = io.started.map(Some).hold(None);
        let probe = Rc::new(RefCell::new(probe));

        // Readings, taken on a timer (or when asked); the latest held, and
        // the charts a fold over them.
        let readings = Sink::<Rc<Reading>>::new();
        let take = ui.filter(|m| matches!(m, Msg::Sample)).map(|_| ()).merge(&Event::every(SAMPLE));
        let p = probe.clone();
        let r = readings.clone();
        take.listen(move |()| r.send(Rc::new(p.borrow_mut().read()))).forever();
        let readings = readings.event();
        let reading = readings.hold(Rc::new(reading));
        let history = readings.fold(history, |h, r| h.with(&r));

        // The choices: each held from what chose it.
        let pages = ui.filter_map(|m| if let Msg::Page(p) = m { Some(p) } else { None });
        let page = pages.hold(page);
        let query = ui.filter_map(|m| if let Msg::Query(q) = m { Some(q) } else { None }).hold(String::new());
        let sort = ui.filter_map(|m| if let Msg::Sort(s) = m { Some(s) } else { None }).fold((SortBy::Cpu, true), |&(sort, descending), s| {
            // The same column again turns it round; another starts with the most first, or A first.
            if sort == s { (s, !descending) } else { (s, matches!(s, SortBy::Cpu | SortBy::Memory | SortBy::Swap | SortBy::Energy | SortBy::Threads)) }
        });
        let list = zip_all!(reading, query, sort).map(|(reading, (query, (sort, descending)))| List { reading, query, sort, descending });
        let selection = ui.snapshot(&list, |m, l| (m, l)).fold(Selection { selected, ..Default::default() }, |s, (m, l)| match m {
            Msg::Select(_) | Msg::Move(_) | Msg::Extend(_) | Msg::Inspect | Msg::End | Msg::CancelEnd | Msg::ConfirmEnd => s.after(&m, &l.order()),
            _ => *s,
        });
        let heat_readings = ui.filter_map(|m| if let Msg::Heat(h) = m { Some(h) } else { None });
        let heat = heat_readings.map(Some).hold(None);
        let heat_history = heat_readings.fold(HeatHistory::default(), |h, r| h.with(&r));
        let net_using = ui.filter_map(|m| if let Msg::NetUsing(u) = m { Some(Some(u)) } else { None }).hold(net_using);
        let power = ui.filter_map(|m| if let Msg::Power(r) = m { Some(r) } else { None }).fold(None::<(Rc<meters::Reading>, energy::PowerHistory)>, |before, r| {
            let history = before.as_ref().map(|(_, h)| h.clone()).unwrap_or_default().with(&r);
            Some((Rc::new(r), history))
        });

        // What is said in the footer: what came of asking Apollo, of ending
        // a process, or of the settings files. Each comes from what was done.
        let said = Sink::<Option<(Tone, String)>>::new();
        let status = said.event().hold(None);

        // Asking Apollo about the processes chosen: what is known of them
        // is found out off the main thread, and comes back as `FoundOut`.
        let (p, s, control, prox) = (probe.clone(), said.clone(), shared.control.clone(), proxy.clone());
        ui.filter(|m| matches!(m, Msg::AskApollo))
            .snapshot(&list.zip(&selection, |l, s| (l, s)), |_, (l, s)| l.chosen(s))
            .listen(move |chosen| {
                let probe = p.borrow();
                let about = probe.asked_about(&chosen);
                let Some(question) = ask::question(&about) else { return };
                control.with(|c| c.emit("apollo-asked", json!({ "pids": about.iter().map(|a| a.pid).collect::<Vec<_>>(), "names": about.iter().map(|a| a.name.as_str()).collect::<Vec<_>>() })));
                let known = probe.known(&about, &chosen);
                // One is looked at closely, which takes a second or two; several are only described.
                let closely = about.len() == 1 && !cfg!(test);
                let Some(proxy) = prox.sample() else { return };
                s.send(Some((Tone::Good, "Looking at what it is doing, to ask Apollo…".into())));
                std::thread::spawn(move || {
                    let found: Vec<Vec<String>> = about.iter().zip(known).map(|(a, (parents, command, running, threads))| evidence::gather(&evidence::Subject { about: a, parents, command, running, threads }, closely)).collect();
                    proxy.send(Msg::FoundOut(question, ask::set_out(&found)));
                });
            })
            .forever();
        let s = said.clone();
        ui.filter_map(|m| if let Msg::FoundOut(q, f) = m { Some((q, f)) } else { None })
            .listen(move |(question, found)| {
                // Tests must not start Apollo, or put questions to the one that is running.
                let asked = if cfg!(test) { Ok(()) } else { neo_desktop::apollo::ask_about(&question, &found) };
                s.send(asked.err().map(|e| (Tone::Bad, format!("Apollo could not be asked: {e}"))));
            })
            .forever();

        // Ending the process selected, once asked whether to.
        let (p, s, control) = (probe.clone(), said.clone(), shared.control.clone());
        ui.filter(|m| matches!(m, Msg::ConfirmEnd))
            .snapshot(&list.zip(&selection, |l, s| (l, s)), |_, (l, s)| s.selected.map(|pid| (pid, l.reading.procs.iter().find(|p| p.pid == pid).map(|p| p.name.clone()).unwrap_or_default())))
            .filter_map(|e| e)
            .listen(move |(pid, name)| {
                let (tone, words, ended) = p.borrow().end(pid, &name);
                if ended {
                    control.with(|c| c.emit("process-ended", json!({ "pid": pid.as_u32(), "name": name })));
                }
                s.send(Some((tone, words)));
            })
            .forever();

        // A mistake in the settings files, or a command a key or a hook
        // named that could not be run, read once the files are.
        let (s, control) = (said.clone(), shared.control.clone());
        let seen = Cell::new(shared.control.version());
        shared
            .poll
            .listen(move |()| {
                let version = control.version();
                let changed = seen.replace(version) != version;
                let problem = control.with(|c| if changed { c.problems().first().cloned() } else { None });
                if let Some(why) = control.with(|c| c.take_failure()).or(problem) {
                    s.send(Some((Tone::Bad, why)));
                }
            })
            .forever();

        // The process looked at closely: read again at each reading, its
        // swap measured off the main thread.
        let inspect = Mut::new(None::<detail::Inspect>);
        let inspects = ui.filter(|m| matches!(m, Msg::Inspect)).snapshot(&selection, |_, s| s.selected).filter_map(|p| p);
        inspect
            .on(&inspects.snapshot(&proxy, |pid, p| (pid, p)), |i, (pid, proxy)| {
                let mut inspect = detail::Inspect::new(pid);
                inspect.refresh(proxy.as_ref());
                *i = Some(inspect);
                true
            })
            // A page chosen is gone to at its top: from one process's
            // threads, Processes goes back to all of them.
            .on(&ui.filter(|m| matches!(m, Msg::CloseInspect | Msg::Page(_))), |i, _| i.take().is_some())
            .on(&ui.filter_map(|m| if let Msg::ThreadSort(s) = m { Some(s) } else { None }), |i, s| {
                let Some(i) = i else { return false };
                if i.sort == s {
                    i.descending = !i.descending;
                } else {
                    i.sort = s;
                    i.descending = matches!(s, detail::ThreadSort::Cpu | detail::ThreadSort::Time);
                }
                true
            })
            .on(&ui.filter_map(|m| if let Msg::Swap(pid, bytes) = m { Some((pid, bytes)) } else { None }), |i, (pid, bytes)| {
                // A result for a process that is no longer open is dropped.
                let Some(i) = i.as_mut().filter(|i| i.pid.as_u32() == pid) else { return false };
                i.set_swap(bytes);
                true
            })
            .on(&readings.snapshot(&proxy, |_, p| p), |i, proxy| {
                let Some(i) = i else { return false };
                i.refresh(proxy.as_ref());
                true
            });

        // Queries: the list as it stands, or one process as last read.
        let asked = ui.filter_map(|m| if let Msg::Processes(r) = m { Some(r) } else { None });
        shared.answer(&asked, &list, |l| json!(l.sorted().into_iter().map(proc_json).collect::<Vec<_>>()));
        ui.filter_map(|m| if let Msg::Process(pid, r) = m { Some((pid, r)) } else { None })
            .snapshot(&reading, |(pid, r), reading| (pid, r, reading))
            .listen(|(pid, r, reading)| match reading.procs.iter().find(|p| p.pid.as_u32() == pid) {
                Some(p) => r.send(proc_json(p)),
                None => r.fail(format!("there is no process {pid} running")),
            })
            .forever();
        ui.filter_map(|m| if let Msg::Energy(r) = m { Some(r) } else { None })
            .snapshot(&power, |r, power| (r, power))
            .listen(|(r, power)| match power {
                Some((reading, _)) => r.send(energy_json(&reading)),
                None => r.fail("System Monitor has not read the power meters yet; ask again in a few seconds"),
            })
            .forever();

        // Said, for `neo watch` and hooks.
        shared.emit(&pages, "page", |p| json!({ "page": p.id() }));
        let names = reading.clone();
        shared.emit(&inspects, "inspected", move |pid| json!({ "pid": pid.as_u32(), "name": names.sample().procs.iter().find(|p| p.pid == pid).map(|p| p.name.clone()) }));

        // Asking which programs use the network takes the best part of a
        // second, and reading sensors tens of milliseconds, so threads do
        // them, and only while their page is open.
        let watching_net: Arc<AtomicBool> = Default::default();
        let watching_heat: Arc<AtomicBool> = Default::default();
        let watching_power: Arc<AtomicBool> = Arc::new(AtomicBool::new(page.sample() == Page::Energy));
        let (net, heat_flag, power_flag) = (watching_net.clone(), watching_heat.clone(), watching_power.clone());
        pages
            .listen(move |p| {
                heat_flag.store(p == Page::Sensors, Ordering::Relaxed);
                net.store(p == Page::Network, Ordering::Relaxed);
                power_flag.store(p == Page::Energy, Ordering::Relaxed);
            })
            .forever();
        let processor = probe.borrow().processor.clone();
        io.started.listen(move |proxy| start_watchers(proxy, watching_net.clone(), watching_heat.clone(), watching_power.clone(), processor.clone())).forever();

        // What the window shows.
        let disks = Rc::new(disks);
        let shown = inspect.map(|i| i.clone());
        let window = io.geometry.map(|g| (g.frame.w, g.frame.h)).hold((size.w, size.h));
        let content = zip_all!(page, reading, history, list, selection, status, shown, heat, heat_history, net_using, power, window).map(move |(page, (reading, (history, (list, (s, (status, (inspect, (heat, (heat_history, (net_using, (power, (width, height))))))))))))| {
            let History { cpu, memory, pressure, rx, tx } = history;
            Screen {
                page,
                reading,
                disks: disks.clone(),
                cpu,
                memory,
                pressure,
                rx,
                tx,
                query: list.query,
                sort: list.sort,
                descending: list.descending,
                selected: s.selected,
                anchor: s.anchor,
                confirm_end: s.confirm_end,
                status,
                inspect,
                heat,
                cpu_heat: heat_history.cpu,
                gpu_heat: heat_history.gpu,
                net_using,
                power,
                width,
                height,
            }
            .content()
        });

        let mut out = Outputs::new(shared.with_settings(&content, "System Monitor Settings", Msg::Desktop));
        out.title = Behavior::constant("System Monitor".into());
        out.window = WindowSettings { size: START, min_size: Some(Size::new(320.0, 280.0)), app_id: Some("org.neo.Monitor".into()), ..Default::default() };
        let (inspecting, chosen) = (inspect.clone(), selection.clone());
        out.on_key = shared.on_key(move |k| keys(k, inspecting.with(|i| i.is_some()), chosen.sample().selected.is_some()));
        shared.dress(&mut out, &io, Msg::Desktop);
        (out, Running { probe, reading, history, page, list, selection, status, shared })
    }
}

/// Starts the threads that ask which programs use the network and read
/// the sensors, each working only while its flag says its page is open.
fn start_watchers(proxy: Proxy<Msg>, watching_net: Arc<AtomicBool>, watching_heat: Arc<AtomicBool>, watching_power: Arc<AtomicBool>, processor: Arc<Mutex<Option<(f32, Instant)>>>) {
    // The power meters are read all the time, cheaply, since the process
    // list's energy column shares out the processor's; the page's costlier
    // readings (asking graphics cards) only while it is open.
    let to_power = proxy.clone();
    std::thread::spawn(move || {
        let mut reader = meters::Reader::new();
        loop {
            let reading = reader.read(watching_power.load(Ordering::Relaxed));
            if let Ok(mut p) = processor.lock() {
                *p = reading.processor().map(|w| (w, Instant::now()));
            }
            if !to_power.send(Msg::Power(reading)) {
                return;
            }
            std::thread::sleep(energy::EVERY);
        }
    });
    let to_net = proxy.clone();
    std::thread::spawn(move || {
        let mut watcher = net::Watcher::default();
        let mut last: Option<Instant> = None;
        loop {
            if !watching_net.load(Ordering::Relaxed) {
                // Away from the page, what was counted goes stale: begin afresh on return.
                if last.take().is_some() {
                    watcher = net::Watcher::default();
                }
            } else if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
                last = Some(Instant::now());
                match watcher.sample() {
                    Some(using) => {
                        if !to_net.send(Msg::NetUsing(using)) {
                            return;
                        }
                    }
                    // This system does not say: nothing to keep asking.
                    None => return,
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    let brand = {
        let sys = System::new_with_specifics(sysinfo::RefreshKind::nothing().with_cpu(sysinfo::CpuRefreshKind::nothing()));
        sys.cpus().first().map(|c| c.brand().to_string()).unwrap_or_default()
    };
    std::thread::spawn(move || {
        let mut reader = sensors::Reader::new(&brand);
        let mut last: Option<Instant> = None;
        loop {
            if !watching_heat.load(Ordering::Relaxed) {
                last = None;
            } else if last.is_none_or(|t| t.elapsed() >= heat::EVERY) {
                last = Some(Instant::now());
                if !proxy.send(Msg::Heat(reader.read())) {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    });
}

impl Screen {
    /// The window's content, which the settings panel goes over.
    fn content(&self) -> Element<Msg> {
        if self.narrow() {
            return self.railed();
        }
        let cpu = *self.cpu.back().unwrap_or(&0.0);
        let mem = *self.memory.back().unwrap_or(&0.0);
        let mut side = column().spacing(2.0).width(Length::Fill).push(section("Monitor"));
        for (page, glyph, name) in [(Page::Processes, icons::LIST, "Processes"), (Page::Resources, icons::ACTIVITY, "Resources"), (Page::Sensors, icons::THERMOMETER, "Sensors"), (Page::Energy, icons::ZAP, "Energy"), (Page::Network, icons::NETWORK, "Network"), (Page::Storage, icons::HARD_DRIVE, "Storage")] {
            side = side.push(nav_item(glyph, name, self.page == page, Msg::Page(page)));
        }
        let mini = |label: &str, v: f32, tone: Tone| -> Element<Msg> { column().spacing(6.0).width(Length::Fill).push(row().width(Length::Fill).push(text(label).role(TextRole::Caption).tone(Tone::Muted)).push(Space::fill_x()).push(text(format!("{v:.0}%")).mono().role(TextRole::Caption))).push(progress_bar(v / 100.0).height(8.0).tone(tone)).into() };
        let mut meters = column().spacing(12.0).width(Length::Fill).push(mini("CPU", cpu, Tone::Accent)).push(mini("Memory", mem, Tone::Good));
        // Swap across the whole system, on computers that have any.
        let swap_total = self.reading.swap_total;
        if swap_total > 0 {
            meters = meters.push(mini("Swap", self.reading.swap_used as f32 / swap_total as f32 * 100.0, Tone::Warn));
        }
        // Memory pressure, coloured as the system grades it.
        if let Some(p) = self.reading.pressure {
            meters = meters.push(mini("Pressure", p.percent, pressure_tone(p.level)));
        }
        side = side.push(Space::fill_y());
        if self.height >= METERS_SHORTER {
            side = side.push(container(meters).padding([10.0, 12.0]));
        }
        split(side, self.body())
    }

    fn body(&self) -> Element<Msg> {
        match self.page {
            Page::Processes => match &self.inspect {
                Some(inspect) => self.detail(inspect),
                None => self.processes(),
            },
            Page::Resources => self.resources(),
            Page::Sensors => self.sensors(),
            Page::Energy => self.energy(),
            Page::Network => self.network(),
            Page::Storage => self.storage(),
        }
    }

    /// Whether the window is too narrow or too short for the sidebar: in a small tile, say.
    fn narrow(&self) -> bool {
        self.width < RAIL_BELOW || self.height < RAIL_SHORTER
    }

    /// How wide the page beside the sidebar or the rail is.
    pub(crate) fn room(&self) -> f32 {
        self.width - if self.narrow() { RAIL_W } else { SIDEBAR_W } - 12.0
    }

    /// The pages as a rail of icons, for a window too narrow for the sidebar.
    fn railed(&self) -> Element<Msg> {
        // Six pages fit the shortest window: a button of 34 and a gap of 2 each.
        let mut rail = column().spacing(2.0).width(RAIL_W).height(Length::Fill).padding([6.0, 8.0]).align(Align::Center);
        for (page, glyph) in [(Page::Processes, icons::LIST), (Page::Resources, icons::ACTIVITY), (Page::Sensors, icons::THERMOMETER), (Page::Energy, icons::ZAP), (Page::Network, icons::NETWORK), (Page::Storage, icons::HARD_DRIVE)] {
            rail = rail.push(icon_button(glyph, 34.0).kind(ButtonKind::Ghost).selected(self.page == page).on_press(Msg::Page(page)));
        }
        row().width(Length::Fill).height(Length::Fill).padding([0.0, 12.0, 12.0, 0.0]).push(rail).push(pane(self.body())).into()
    }
}

/// The colour for a memory pressure level: green, yellow and red, as
/// Activity Monitor has them.
fn pressure_tone(level: power::Level) -> Tone {
    match level {
        power::Level::Normal => Tone::Good,
        power::Level::Warning => Tone::Warn,
        power::Level::Critical => Tone::Bad,
    }
}

impl Screen {
    /// Whether any process has an energy figure, so the table shows the column.
    fn has_energy(&self) -> bool {
        self.reading.procs.iter().any(|p| p.energy.is_some())
    }
}

/// The columns of the process table beside the name, in the order they
/// stand in and how wide each is: as many as there is `room` for, the most
/// telling first.
fn process_columns(room: f32, energy: bool) -> Vec<(SortBy, &'static str, f32)> {
    use SortBy::*;
    let column = |by| if by == Cpu && room < CPU_BAR_BELOW { (by, "CPU", 64.0) } else { heading(by) };
    // The table's padding, and the name's least room: more of it in a small
    // window, where the columns are few.
    let mut left = room - 46.0 - if room < CPU_BAR_BELOW { NAME_W } else { 80.0 };
    let mut kept = vec![];
    for by in [Cpu, Memory, Pid, User, Threads, Energy, Swap] {
        let there = match by {
            Swap => inspect::QUICK_SWAP,
            Energy => energy,
            _ => true,
        };
        let need = column(by).2 + 12.0;
        if there && need <= left {
            left -= need;
            kept.push(by);
        }
    }
    [User, Cpu, Memory, Swap, Energy, Threads, Pid].into_iter().filter(|by| kept.contains(by)).map(column).collect()
}

/// A column of the process table: its heading, and how wide it is.
fn heading(by: SortBy) -> (SortBy, &'static str, f32) {
    let (label, width) = match by {
        SortBy::Name => ("Name", NAME_W),
        SortBy::User => ("User", 110.0),
        SortBy::Cpu => ("CPU", 120.0),
        SortBy::Memory => ("Memory", 90.0),
        SortBy::Swap => ("Swap", 80.0),
        SortBy::Energy => ("Energy", 80.0),
        SortBy::Threads => ("Threads", 76.0),
        SortBy::Pid => ("PID", 70.0),
    };
    (by, label, width)
}

pub(crate) fn panel<M: 'static>(title: &str, detail: String, body: impl Into<Element<M>>) -> Element<M> {
    container(column().spacing(12.0).width(Length::Fill).push(row().width(Length::Fill).align(Align::Center).push(text(title).role(TextRole::Title)).push(Space::fill_x()).push(text(detail).mono().role(TextRole::Caption).tone(Tone::Muted))).push(body)).surface(Surface::Well).padding(18.0).width(Length::Fill).into()
}

/// Lays `items` out `across` to a line, as many lines as that takes; the
/// last line's gaps are left empty, so everything is as wide as on the others.
pub(crate) fn lines<M: 'static>(items: Vec<Element<M>>, across: usize, spacing: f32) -> Element<M> {
    let across = across.max(1);
    let mut out = column().spacing(spacing).width(Length::Fill);
    let mut items = items.into_iter().peekable();
    while items.peek().is_some() {
        let mut line = row().spacing(spacing).width(Length::Fill);
        let mut n = 0;
        for item in items.by_ref().take(across) {
            line = line.push(item);
            n += 1;
        }
        // A line of one is the item alone; otherwise the gaps keep their place.
        if n > 1 || across > 1 {
            for _ in n..across {
                line = line.push(Space::fill_x());
            }
        }
        out = out.push(line);
    }
    out.into()
}

pub(crate) fn rate(bytes_per_sec: f32) -> String {
    format!("{}/s", human_size(bytes_per_sec as u64))
}

impl Screen {
    fn processes(&self) -> Element<Msg> {
        let v = self.sorted();
        let header_cell = |label: &str, by: SortBy, width: Length, align: Align| -> Element<Msg> {
            let active = self.sort == by;
            let mut r = row().spacing(4.0).align(Align::Center).push(text(label).role(TextRole::Label).tone(if active { Tone::Accent } else { Tone::Muted }));
            if active {
                r = r.push(icon(if self.descending { icons::CHEVRON_DOWN } else { icons::CHEVRON_UP }).size(12.0).tone(Tone::Accent));
            }
            Button::new(r).kind(ButtonKind::Ghost).padding([6.0, 6.0]).width(width).align_x(align).on_press(Msg::Sort(by)).into()
        };
        let columns = process_columns(self.room(), self.has_energy());
        let header = columns.iter().fold(row().spacing(12.0).width(Length::Fill).padding([4.0, 22.0, 4.0, 14.0]).push(header_cell("Name", SortBy::Name, Length::Fill, Align::Start)), |header, &(by, label, width)| {
            header.push(header_cell(label, by, Length::Fixed(width), if by == SortBy::User { Align::Start } else { Align::End }))
        });
        let chosen: Vec<Pid> = self.chosen().iter().map(|p| p.pid).collect();
        let mut rows = column().spacing(1.0).width(Length::Fill).padding([10.0, 4.0, 10.0, 10.0]);
        for p in v.iter().take(MAX_PROCESSES) {
            let figure = |words: String, tone: Tone, width: f32| -> Element<Msg> { text(words).mono().role(TextRole::Caption).tone(tone).align(Align::End).width(width).into() };
            let content = columns.iter().fold(row().spacing(12.0).align(Align::Center).width(Length::Fill).push(text(p.name.clone()).no_wrap().width(Length::Fill)), |content, &(by, _, width)| {
                content.push(match by {
                    SortBy::User => text(p.user.clone()).role(TextRole::Caption).tone(Tone::Muted).no_wrap().width(width).into(),
                    SortBy::Cpu if width < 120.0 => figure(format!("{:.1}%", p.cpu), Tone::Inherit, width),
                    SortBy::Cpu => row().spacing(8.0).align(Align::Center).width(width).push(Space::fill_x()).push(progress_bar((p.cpu / 100.0).min(1.0)).width(44.0).height(6.0)).push(text(format!("{:.1}%", p.cpu)).mono().role(TextRole::Caption).align(Align::End).width(50.0)).into(),
                    SortBy::Memory => figure(human_bytes_binary(p.memory), Tone::Inherit, width),
                    SortBy::Swap => figure(p.swap.map_or("—".into(), human_bytes_binary), Tone::Muted, width),
                    // A process drawing a watt or more stands out.
                    SortBy::Energy => figure(
                        p.energy.map_or("—".into(), power::watts),
                        match p.energy {
                            Some(w) if w >= 1.0 => Tone::Warn,
                            Some(_) => Tone::Inherit,
                            None => Tone::Faint,
                        },
                        width,
                    ),
                    SortBy::Threads => figure(p.threads.map_or("—".into(), |n| n.to_string()), Tone::Muted, width),
                    SortBy::Pid | SortBy::Name => figure(p.pid.to_string(), Tone::Muted, width),
                })
            });
            rows = rows.push(Button::new(content).kind(ButtonKind::Ghost).selected(chosen.contains(&p.pid)).padding([10.0, 6.0]).width(Length::Fill).align_x(Align::Start).on_press(Msg::Select(p.pid)));
        }
        let (counted, wide) = (self.room() >= 520.0, self.room() >= 420.0);
        let mut toolbar = row().spacing(10.0).align(Align::Center).width(Length::Fill).padding([14.0, 12.0]).push(text("Processes").role(TextRole::Title).no_wrap());
        if counted {
            toolbar = toolbar.push(text(format!("{} running", self.reading.procs.len())).role(TextRole::Caption).tone(Tone::Muted).no_wrap());
        }
        let filter = text_input(if wide { "Filter by name or PID" } else { "Filter" }, self.query.clone()).on_input(Msg::Query).on_cancel(Msg::Query(String::new()));
        let toolbar = toolbar.push(Space::fill_x()).push(container(filter).width(if counted { 240.0 } else { 140.0 }));
        let footer: Element<Msg> = match self.selected_proc() {
            Some(p) if self.confirm_end => row()
                .spacing(10.0)
                .align(Align::Center)
                .width(Length::Fill)
                .padding([16.0, 10.0])
                .push(icon(icons::TRIANGLE_ALERT).size(16.0).tone(Tone::Warn))
                .push(text(format!("End “{}”? Unsaved work in it may be lost.", p.name)).width(Length::Fill))
                .push(button("Cancel").on_press(Msg::CancelEnd))
                .push(Button::new(text("End process").role(TextRole::Strong)).kind(ButtonKind::Accent).on_press(Msg::ConfirmEnd))
                .into(),
            selected => {
                let mut r = row().spacing(10.0).align(Align::Center).width(Length::Fill).padding([16.0, 10.0]);
                r = match &self.status {
                    Some((tone, msg)) => r.push(notice(*tone, msg.clone())).push(Space::fill_x()),
                    None if chosen.len() > 1 => r.push(text(format!("{} processes selected", chosen.len())).role(TextRole::Caption).tone(Tone::Muted).width(Length::Fill)),
                    // Whatever is said here wraps in the room the buttons leave, and never squeezes them.
                    None => r.push(text(selected.map(|p| format!("{} · PID {}", p.name, p.pid)).unwrap_or_else(|| "Select a process to see its threads, end it, or ask Apollo what it is. Shift with the arrows selects several.".into())).role(TextRole::Caption).tone(Tone::Muted).width(Length::Fill)),
                };
                // Without the room for their names, the buttons are their pictures alone.
                let named = self.room() >= 640.0;
                let action = |glyph, name: &str, m: Msg| {
                    let mut inside = row().spacing(8.0).align(Align::Center).push(icon(glyph).size(15.0));
                    if named {
                        inside = inside.push(text(name));
                    }
                    Button::new(inside).on_press_maybe(selected.map(|_| m))
                };
                if !named && self.status.is_none() && chosen.len() <= 1 {
                    // What the line said is too long to sit beside them.
                    r = row().spacing(10.0).align(Align::Center).width(Length::Fill).padding([16.0, 10.0]).push(text(selected.map(|p| p.name.clone()).unwrap_or_default()).role(TextRole::Caption).tone(Tone::Muted).no_wrap().width(Length::Fill));
                }
                r.push(action(icons::SPARKLES, "Ask Apollo", Msg::AskApollo)).push(action(icons::CPU, "Threads and swap", Msg::Inspect)).push(action(icons::CIRCLE_STOP, "End process", Msg::End)).into()
            }
        };
        column().width(Length::Fill).height(Length::Fill).push(toolbar).push(Divider::horizontal()).push(header).push(scrollable(rows).height(Length::Fill)).push(Divider::horizontal()).push(footer).into()
    }

    fn resources(&self) -> Element<Msg> {
        let cpu = *self.cpu.back().unwrap_or(&0.0);
        let load = self.reading.load;
        let cores = &self.reading.cores;
        let mut grid = column().spacing(10.0).width(Length::Fill);
        // Four cores to a line, or two in a small window.
        let across = if self.room() >= 560.0 { 4 } else { 2 };
        for chunk in cores.chunks(across).enumerate() {
            let (ci, chunk) = chunk;
            let mut line = row().spacing(16.0).width(Length::Fill);
            for (i, c) in chunk.iter().enumerate() {
                let n = ci * across + i + 1;
                line = line.push(column().spacing(4.0).width(Length::Fill).push(row().width(Length::Fill).push(text(format!("Core {n}")).role(TextRole::Caption).tone(Tone::Muted)).push(Space::fill_x()).push(text(format!("{:.0}%", *c)).mono().role(TextRole::Caption))).push(progress_bar(*c / 100.0).height(6.0)));
            }
            for _ in chunk.len()..across {
                line = line.push(Space::fill_x());
            }
            grid = grid.push(line);
        }
        let cpu_panel = panel("Processor", format!("{cpu:.0}% · load {:.2} {:.2} {:.2}", load.one, load.five, load.fifteen), column().spacing(16.0).width(Length::Fill).push(sparkline(Vec::from(self.cpu.clone()), 0.0, 100.0).height(90.0)).push(grid));
        let (used, total) = (self.reading.memory_used, self.reading.memory_total);
        let (swap_used, swap_total) = (self.reading.swap_used, self.reading.swap_total);
        let mut mem_body = column().spacing(12.0).width(Length::Fill).push(sparkline(Vec::from(self.memory.clone()), 0.0, 100.0).height(70.0).tone(Tone::Good));
        // Pressure, which says more than how full memory is: a healthy system
        // keeps most of it in use as cache.
        if let Some(p) = self.reading.pressure {
            let tone = pressure_tone(p.level);
            mem_body = mem_body
                .push(row().spacing(8.0).align(Align::Center).width(Length::Fill).push(text("Memory pressure").role(TextRole::Caption).tone(Tone::Muted)).push(Space::fill_x()).push(text(p.level.label()).role(TextRole::Caption).tone(tone)).push(text(format!("{:.0}%", p.percent)).mono().role(TextRole::Caption)))
                .push(sparkline(Vec::from(self.pressure.clone()), 0.0, 100.0).height(44.0).tone(tone));
        }
        if swap_total > 0 {
            mem_body =
                mem_body.push(row().spacing(12.0).align(Align::Center).width(Length::Fill).push(text("Swap").role(TextRole::Caption).tone(Tone::Muted).width(60.0)).push(progress_bar(swap_used as f32 / swap_total as f32).height(6.0).tone(Tone::Warn)).push(text(format!("{} of {}", human_bytes_binary(swap_used), human_bytes_binary(swap_total))).mono().role(TextRole::Caption).tone(Tone::Muted)));
        }
        let mem_panel = panel("Memory", format!("{} of {}", human_bytes_binary(used), human_bytes_binary(total)), mem_body);
        let peak = self.rx.iter().chain(self.tx.iter()).copied().fold(1024.0f32, f32::max) * 1.15;
        let (rx, tx) = (*self.rx.back().unwrap_or(&0.0), *self.tx.back().unwrap_or(&0.0));
        let net_panel = panel(
            "Network",
            format!("↓ {}  ↑ {}", rate(rx), rate(tx)),
            row()
                .spacing(16.0)
                .width(Length::Fill)
                .push(column().spacing(6.0).width(Length::Fill).push(text("Download").role(TextRole::Caption).tone(Tone::Muted)).push(sparkline(Vec::from(self.rx.clone()), 0.0, peak).height(60.0)))
                .push(column().spacing(6.0).width(Length::Fill).push(text("Upload").role(TextRole::Caption).tone(Tone::Muted)).push(sparkline(Vec::from(self.tx.clone()), 0.0, peak).height(60.0).tone(Tone::Warn))),
        );
        let page = column().spacing(16.0).width(Length::Fill).padding(18.0).push(cpu_panel);
        // Side by side where there is the room, one over the other where there is not.
        let page = page.push(lines(vec![mem_panel, net_panel], if self.room() >= 640.0 { 2 } else { 1 }, 16.0));
        scrollable(page).into()
    }

    fn storage(&self) -> Element<Msg> {
        let mut col = column().spacing(12.0).width(Length::Fill).padding(18.0).push(text("Storage").role(TextRole::Title));
        let mut seen = std::collections::HashSet::new();
        for d in self.disks.list() {
            let total = d.total_space();
            // Skip pseudo file systems and duplicate views of the same volume.
            if total == 0 || !seen.insert((d.name().to_os_string(), total)) {
                continue;
            }
            let used = total.saturating_sub(d.available_space());
            let frac = used as f32 / total as f32;
            let tone = if frac > 0.9 {
                Tone::Bad
            } else if frac > 0.75 {
                Tone::Warn
            } else {
                Tone::Accent
            };
            let name = d.mount_point().display().to_string();
            col = col.push(
                container(
                    row().spacing(16.0).align(Align::Center).width(Length::Fill).push(icon(if d.is_removable() { icons::HARD_DRIVE } else { icons::DATABASE }).size(22.0).tone(Tone::Accent)).push(
                        column()
                            .spacing(8.0)
                            .width(Length::Fill)
                            .push(row().width(Length::Fill).push(text(name).role(TextRole::Strong)).push(Space::fill_x()).push(text(format!("{} free of {}", human_size(d.available_space()), human_size(total))).role(TextRole::Caption).tone(Tone::Muted)))
                            .push(progress_bar(frac).height(8.0).tone(tone))
                            .push(text(format!("{} · {}", d.name().to_string_lossy(), d.file_system().to_string_lossy())).mono().role(TextRole::Caption).tone(Tone::Faint)),
                    ),
                )
                .surface(Surface::Well)
                .padding(16.0)
                .width(Length::Fill),
            );
        }
        scrollable(col).into()
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--snapshot") {
        snapshots(std::path::PathBuf::from(args.get(i + 1).cloned().unwrap_or_else(|| "target/snapshots".into())));
        return;
    }
    if let Err(e) = neo::run_reactive(Monitor::new()) {
        eprintln!("neo-monitor: {e}");
        std::process::exit(1);
    }
}

fn harness(app: Monitor) -> neo::testing::ReactiveHarness<Monitor> {
    let size = app.size;
    neo::testing::reactive(app, size).expect("GPU")
}

fn snapshots(dir: std::path::PathBuf) {
    std::fs::create_dir_all(&dir).expect("create snapshot dir");
    // The last three as they are in small tiles beside other windows.
    let tile = Size::new(480.0, 460.0);
    for (name, page, scheme, size) in [
        ("monitor-processes", Page::Processes, neo_desktop::SchemePref::Light, START),
        ("monitor-resources", Page::Resources, neo_desktop::SchemePref::Dark, START),
        ("monitor-network", Page::Network, neo_desktop::SchemePref::Dark, START),
        ("monitor-tile-processes", Page::Processes, neo_desktop::SchemePref::Light, tile),
        ("monitor-tile-resources", Page::Resources, neo_desktop::SchemePref::Dark, tile),
        ("monitor-tile-network", Page::Network, neo_desktop::SchemePref::Light, Size::new(640.0, 460.0)),
    ] {
        let mut app = Monitor::new();
        app.desktop.appearance.scheme = scheme;
        app.page = page;
        app.size = size;
        for i in 0..HISTORY {
            // The last gap is long enough to measure energy over.
            std::thread::sleep(Duration::from_millis(if i + 1 == HISTORY { 1200 } else { 20 }));
            app.sample();
        }
        app.selected = sorted(&app.reading.procs, "", SortBy::Cpu, true).first().map(|p| p.pid);
        // The thread that asks which programs use the network is not running here: ask twice, for rates.
        if page == Page::Network {
            let mut watcher = net::Watcher::default();
            watcher.sample();
            std::thread::sleep(Duration::from_millis(1500));
            app.net_using = watcher.sample();
        }
        let mut h = harness(app);
        let path = dir.join(format!("{name}.png"));
        h.save_png(&path, 1.0).expect("write png");
        println!("wrote {}", path.display());
    }

    // The detail view, for the readable process with the most threads.
    let mut app = Monitor::new();
    app.desktop.appearance.scheme = neo_desktop::SchemePref::Dark;
    app.selected = app.reading.procs.iter().filter(|p| inspect::threads(p.pid.as_u32()).is_ok()).max_by_key(|p| p.threads).map(|p| p.pid);
    let mut h = harness(app);
    h.app_mut().send(Msg::Inspect);
    // Two samples give each thread a processor share; the swap figure arrives from a worker.
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(250));
        h.app_mut().send(Msg::Sample);
        h.advance(Duration::from_millis(250));
    }
    let path = dir.join("monitor-threads.png");
    h.save_png(&path, 1.0).expect("write png");
    println!("wrote {}", path.display());

    // The Energy page: as this computer reads it, then with made-up readings
    // of a laptop on battery and of a desktop with a graphics card, since a
    // virtual machine has no meters to show.
    let made_up = |laptop: bool| {
        use meters::{Battery, Charge, Part, Source};
        let s = |part, name: &str, origin: &str, watts, counted| Source { part, name: name.into(), origin: origin.into(), watts, measured: true, counted };
        if laptop {
            meters::Reading {
                sources: vec![s(Part::Processor, "Processor package 0", "RAPL", 9.3, true), s(Part::Cores, "Processor cores", "RAPL", 6.1, false), s(Part::Graphics, "Built-in graphics", "RAPL", 1.2, false), s(Part::Memory, "Memory", "RAPL", 0.8, true)],
                battery: Some(Battery { percent: Some(71.0), charge: Charge::Discharging, watts: Some(14.6), minutes_left: Some(192) }),
                missing: vec![],
                secs: 2.0,
            }
        } else {
            meters::Reading { sources: vec![s(Part::Processor, "Processor package 0", "RAPL", 48.2, true), s(Part::Graphics, "NVIDIA GeForce RTX 5070", "nvidia-smi", 118.4, true)], battery: None, missing: vec![], secs: 2.0 }
        }
    };
    for (name, scheme, size, reading) in [
        ("monitor-energy-this-computer", neo_desktop::SchemePref::Light, START, None),
        ("monitor-energy-laptop-made-up", neo_desktop::SchemePref::Light, START, Some(made_up(true))),
        ("monitor-energy-desktop-made-up", neo_desktop::SchemePref::Dark, START, Some(made_up(false))),
        ("monitor-tile-energy-made-up", neo_desktop::SchemePref::Dark, Size::new(480.0, 460.0), Some(made_up(true))),
    ] {
        let mut app = Monitor::new();
        app.desktop.appearance.scheme = scheme;
        app.size = size;
        // The processor's figure shared out among the apps, as the meters' thread gives it.
        if let Some(r) = &reading {
            *app.probe.processor.lock().unwrap() = r.processor().map(|w| (w, Instant::now()));
        }
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(400));
            app.sample();
        }
        let mut h = harness(app);
        h.app_mut().send(Msg::Page(Page::Energy));
        let mut reader = meters::Reader::new();
        for i in 0..30 {
            let mut r = reading.clone().unwrap_or_else(|| reader.read(true));
            // A little of the up and down a real meter shows.
            let wobble = 1.0 + 0.18 * ((i as f32) * 0.7).sin();
            for s in &mut r.sources {
                s.watts *= wobble;
            }
            if let Some(w) = r.battery.as_mut().and_then(|b| b.watts.as_mut()) {
                *w *= wobble;
            }
            h.app_mut().send(Msg::Power(r));
        }
        // Not advanced: the meters' own thread would say what this computer reads.
        h.render(1.0);
        let path = dir.join(format!("{name}.png"));
        h.save_png(&path, 1.0).expect("write png");
        println!("wrote {}", path.display());
    }

    // The Sensors page, once the sensor thread has answered a few times.
    let mut app = Monitor::new();
    app.desktop.appearance.scheme = neo_desktop::SchemePref::Light;
    let mut h = harness(app);
    h.app_mut().send(Msg::Page(Page::Sensors));
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(250));
        h.advance(Duration::from_millis(250));
    }
    let path = dir.join("monitor-sensors.png");
    h.save_png(&path, 1.0).expect("write png");
    println!("wrote {}", path.display());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(h: &neo::testing::ReactiveHarness<Monitor>) -> &Running {
        h.app().handle()
    }

    /// NeoToolbox's Restart button runs this. Nothing holds it: System
    /// Monitor has no work under way that a restart would cut short.
    #[test]
    fn can_be_restarted_from_neo_toolbox() {
        assert!(commands().commands().any(|c| c.name == "monitor.updates.restart"));
    }

    #[test]
    fn every_command_is_a_message() {
        use neo_desktop::control::Invocation;
        let commands = commands();
        for info in commands.commands().filter(|i| i.args.is_empty()) {
            assert!(commands.resolve(&Invocation::new(&info.name)).is_ok(), "{} runs", info.name);
        }
        let run = |name: &str, arg: serde_json::Value| commands.resolve(&Invocation { name: name.into(), args: vec![arg] });
        assert!(matches!(run("monitor.page", "network".into()), Ok(Msg::Page(Page::Network))));
        assert!(matches!(run("monitor.sort", "memory".into()), Ok(Msg::Sort(SortBy::Memory))));
        assert!(matches!(run("monitor.select", 42.into()), Ok(Msg::Select(pid)) if pid.as_u32() == 42));
        assert!(run("monitor.sort", "colour".into()).is_err(), "a column there is not");
    }

    #[test]
    fn a_typed_command_refuses_a_bad_argument() {
        use neo_desktop::control::{Effect, Invocation};
        let commands = commands();
        let refused = |name: &str, arg: serde_json::Value| commands.resolve(&Invocation { name: name.into(), args: vec![arg] }).err();
        let why = refused("monitor.select", "firefox".into()).expect("a PID is a whole number");
        assert!(why.contains("(pid) should be a whole number"), "{why}");
        let why = refused("monitor.page", "kitchen".into()).expect("there is no such page");
        assert!(why.contains("one of processes, resources"), "{why}");
        for info in commands.commands() {
            assert!(info.params.is_some() && info.effect.is_some(), "{} has types and says what it does", info.name);
        }
        assert_eq!(commands.info("monitor.end.confirm").and_then(|i| i.effect), Some(Effect::Outward), "ending a process can't be undone");
        assert_eq!(commands.info("monitor.end").and_then(|i| i.effect), Some(Effect::Outward), "it only asks, but for that");
        assert_eq!(commands.info("monitor.processes").and_then(|i| i.effect), Some(Effect::Read));
    }

    /// Runs a query as `neo run` does, and waits for its answer.
    fn ask(h: &mut neo::testing::ReactiveHarness<Monitor>, name: &str, args: Vec<serde_json::Value>) -> Result<serde_json::Value, String> {
        use neo_desktop::control::Invocation;
        let (m, answer) = running(h).shared.control.with(|c| c.commands().resolve_asking(&Invocation { name: name.into(), args }))?;
        h.app_mut().send(m);
        answer.expect("a query").wait()
    }

    #[test]
    fn the_processes_query_answers_with_the_list_as_filtered_and_sorted() {
        let mut h = harness(Monitor::new());
        h.app_mut().send(Msg::Sort(SortBy::Pid));
        let shown: Vec<u32> = running(&h).list.sample().order().iter().map(|p| p.as_u32()).collect();
        let got = ask(&mut h, "monitor.processes", vec![]).unwrap();
        let pids: Vec<u32> = got.as_array().unwrap().iter().map(|p| p["pid"].as_u64().unwrap() as u32).collect();
        assert_eq!(pids, shown);
        assert!(got[0]["name"].is_string() && got[0]["memory"].is_u64() && got[0]["cpu"].is_number(), "{}", got[0]);
        // Filtered by a PID, only that one.
        let me = std::process::id();
        h.app_mut().send(Msg::Query(me.to_string()));
        let got = ask(&mut h, "monitor.processes", vec![]).unwrap();
        assert!(got.as_array().unwrap().iter().any(|p| p["pid"] == me), "{got}");
    }

    /// A reading of a laptop on battery, with its processor metered.
    fn laptop() -> meters::Reading {
        use meters::{Battery, Charge, Part, Source};
        meters::Reading {
            sources: vec![Source { part: Part::Processor, name: "Processor package 0".into(), origin: "RAPL".into(), watts: 6.5, measured: true, counted: true }, Source { part: Part::Cores, name: "Processor cores".into(), origin: "RAPL".into(), watts: 4.0, measured: true, counted: false }],
            battery: Some(Battery { percent: Some(64.0), charge: Charge::Discharging, watts: Some(11.2), minutes_left: Some(205) }),
            missing: vec![],
            secs: 2.0,
        }
    }

    #[test]
    fn the_energy_query_answers_with_the_power_meters_once_they_are_read() {
        let mut h = harness(Monitor::new());
        let why = ask(&mut h, "monitor.energy", vec![]).unwrap_err();
        assert!(why.contains("not read the power meters yet"), "{why}");
        h.app_mut().send(Msg::Power(laptop()));
        let got = ask(&mut h, "monitor.energy", vec![]).unwrap();
        assert_eq!((got["total"].as_f64().map(|w| (w * 10.0).round() / 10.0), got["whole"].as_bool(), got["battery"].as_str()), (Some(11.2), Some(true), Some("discharging")), "on battery, the battery's discharge is the whole computer: {got}");
        assert_eq!(got["sources"][0]["part"], "processor");
        assert_eq!(got["sources"][0]["measured"], true);
        assert_eq!(got["battery_percent"], 64.0);
        use neo_desktop::control::{Effect, Invocation};
        assert_eq!(commands().info("monitor.energy").and_then(|i| i.effect), Some(Effect::Read));
        assert!(matches!(commands().resolve(&Invocation { name: "monitor.page".into(), args: vec!["energy".into()] }), Ok(Msg::Page(Page::Energy))));
    }

    #[test]
    fn the_energy_page_shows_the_meters_and_says_when_there_are_none() {
        let mut h = harness(Monitor::new());
        h.app_mut().send(Msg::Page(Page::Energy));
        h.render(1.0);
        // Nothing read, and then nothing there to read: each says so, and neither fails.
        h.app_mut().send(Msg::Power(meters::Reading { missing: vec!["No processor energy meter (RAPL) was found.".into()], secs: 2.0, ..Default::default() }));
        h.render(1.0);
        for _ in 0..3 {
            h.app_mut().send(Msg::Power(laptop()));
        }
        h.render(1.0);
        assert_eq!(running(&h).page.sample(), Page::Energy);
    }

    #[test]
    fn the_process_query_answers_for_one_process_or_says_there_is_none() {
        let mut h = harness(Monitor::new());
        let me = std::process::id();
        let got = ask(&mut h, "monitor.process", vec![me.into()]).unwrap();
        assert_eq!(got["pid"], me);
        assert!(got["name"].as_str().is_some_and(|n| !n.is_empty()), "{got}");
        let why = ask(&mut h, "monitor.process", vec![4_000_000_000u32.into()]).unwrap_err();
        assert!(why.contains("no process 4000000000"), "{why}");
    }

    /// What is found out about a real process, to look at by hand:
    /// `NEO_ASK_PID=123 cargo test -p neo-monitor found_out -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn found_out() {
        let pid: u32 = std::env::var("NEO_ASK_PID").expect("NEO_ASK_PID").parse().expect("a number");
        let mut probe = Probe::new();
        let reading = probe.read();
        let chosen: Vec<Proc> = reading.procs.iter().filter(|p| p.pid.as_u32() == pid).cloned().collect();
        let about = probe.asked_about(&chosen);
        let process = probe.sys.process(Pid::from_u32(pid)).expect("a process");
        let parents = process.parent().and_then(|p| probe.sys.process(p)).map(|p| vec![p.name().to_string_lossy().into_owned()]).unwrap_or_default();
        let facts = evidence::gather(&evidence::Subject { about: &about[0], parents, command: process.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect(), running: process.run_time(), threads: None }, true);
        println!("{}\n\n{}", ask::question(&about).unwrap(), ask::set_out(&[facts]));
    }

    #[test]
    fn a_small_tile_keeps_the_name_cpu_and_memory() {
        let kept = |room: f32| process_columns(room, false).into_iter().map(|(by, ..)| by).collect::<Vec<_>>();
        assert_eq!(kept(290.0), [SortBy::Cpu], "the name, and how busy it is");
        assert_eq!(kept(350.0), [SortBy::Cpu, SortBy::Memory]);
        assert_eq!(kept(450.0), [SortBy::Cpu, SortBy::Memory, SortBy::Pid]);
        assert_eq!(process_columns(836.0, true).len(), if inspect::QUICK_SWAP { 7 } else { 6 }, "a full window has the room for them all");
        let cpu = |room| process_columns(room, false).into_iter().find(|(by, ..)| *by == SortBy::Cpu).unwrap().2;
        assert!(cpu(500.0) < cpu(836.0), "without its bar, where it is tight");
    }

    #[test]
    fn in_a_small_tile_the_sidebar_is_a_rail_with_every_page() {
        use armature::App as _;
        let mut h = harness(Monitor::new());
        h.render(1.0);
        // The window is made as small as it can be.
        let size = Size::new(320.0, 280.0);
        let frame = neo::Rect::new(0.0, 0.0, size.w, size.h);
        let _ = h.app().on_window_geometry(neo::WindowGeometry { frame, screen: frame, scale: 1.0 });
        h.resize(size);
        h.advance(Duration::from_millis(50));
        // The rail's pages are buttons, one under another, under the title bar.
        for (i, page) in Page::ALL.into_iter().enumerate().rev() {
            h.render(1.0);
            h.click(neo::Point::new(28.0, 66.0 + 36.0 * i as f32));
            assert_eq!(running(&h).page.sample(), page);
        }
        h.render(1.0);
    }

    #[test]
    fn several_processes_are_selected_with_shift_and_asked_about_together() {
        let mut h = harness(Monitor::new());
        h.app_mut().send(Msg::Sort(SortBy::Pid));
        let pids: Vec<Pid> = running(&h).list.sample().order();
        assert!(pids.len() >= 4, "this computer is running something");
        let chosen = |h: &neo::testing::ReactiveHarness<Monitor>| -> Vec<Proc> { h.app().handle().list.sample().chosen(h.app().handle().selection.sample()) };
        let asked = |h: &neo::testing::ReactiveHarness<Monitor>| h.app().handle().probe.borrow().asked_about(&chosen(h));
        assert!(chosen(&h).is_empty() && ask::question(&asked(&h)).is_none(), "nothing is selected to begin with");
        h.app_mut().send(Msg::AskApollo);
        assert_eq!(running(&h).status.sample(), None, "with nothing to ask about, nothing is said");
        h.app_mut().send(Msg::Select(pids[1]));
        let pids_of = |v: Vec<Proc>| v.iter().map(|p| p.pid).collect::<Vec<_>>();
        assert_eq!(pids_of(chosen(&h)), [pids[1]]);
        // Shift with an arrow takes in the next, and the next; back again lets one go.
        let shift = |key| KeyEvent { key, pressed: true, repeat: false, modifiers: neo::Modifiers { shift: true, ..Default::default() }, text: None };
        assert!(matches!(keys(&shift(Key::Down), false, true), Some(Msg::Extend(1))) && matches!(keys(&shift(Key::Up), false, true), Some(Msg::Extend(-1))));
        h.app_mut().send(Msg::Extend(1));
        h.app_mut().send(Msg::Extend(1));
        assert_eq!(pids_of(chosen(&h)), pids[1..=3]);
        let about = asked(&h);
        assert_eq!((about.len(), about[0].pid, ask::question(&about).is_some()), (3, pids[1].as_u32(), true));
        h.app_mut().send(Msg::Extend(-1));
        assert_eq!(chosen(&h).len(), 2);
        // Above where it began, the same; back to where it began, the one.
        h.app_mut().send(Msg::Extend(-1));
        h.app_mut().send(Msg::Extend(-1));
        assert_eq!(pids_of(chosen(&h)), pids[0..=1]);
        h.app_mut().send(Msg::Extend(1));
        assert_eq!((chosen(&h).len(), running(&h).selection.sample().anchor), (1, None));
        // An arrow alone, or a click, selects one again; asking leaves no complaint.
        h.app_mut().send(Msg::Extend(1));
        h.app_mut().send(Msg::Move(1));
        assert_eq!(chosen(&h).len(), 1);
        h.app_mut().send(Msg::Extend(1));
        h.app_mut().send(Msg::Select(pids[0]));
        assert_eq!((chosen(&h).len(), running(&h).selection.sample().anchor), (1, None));
        h.app_mut().send(Msg::AskApollo);
        assert!(running(&h).status.sample().is_some_and(|(_, words)| words.starts_with("Looking")), "looked into off the main thread");
        // What was found out comes back through the proxy, and Apollo is asked.
        for _ in 0..100 {
            if running(&h).status.sample().is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            h.advance(Duration::from_millis(50));
        }
        assert!(running(&h).status.sample().is_none());
    }

    #[test]
    fn readings_are_held_and_the_charts_are_a_fold_over_them() {
        let mut h = harness(Monitor::new());
        let first = running(&h).reading.sample();
        assert_eq!(running(&h).history.sample().cpu.back(), Some(&first.cpu), "the first reading is on the chart");
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(30));
            h.app_mut().send(Msg::Sample);
        }
        let (latest, history) = (running(&h).reading.sample(), running(&h).history.sample());
        assert!(!Rc::ptr_eq(&first, &latest), "a reading was taken");
        assert_eq!(history.cpu.len(), HISTORY, "the charts keep the last {HISTORY}");
        assert_eq!((history.cpu.back(), history.memory.back()), (Some(&latest.cpu), Some(&latest.memory)));
        // A page is a held choice, said to have been gone to.
        let (tx, rx) = std::sync::mpsc::channel();
        running(&h).shared.control.with(|c| c.watch(tx));
        h.app_mut().send(Msg::Page(Page::Storage));
        assert_eq!(running(&h).page.sample(), Page::Storage);
        assert!(rx.try_iter().any(|e| e.contains("\"monitor.page\"") && e.contains("storage")));
    }
}
