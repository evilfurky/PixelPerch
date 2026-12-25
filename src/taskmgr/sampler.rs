//! The sampling thread. Started when the task manager panel opens and
//! stopped when it closes, so it costs nothing the rest of the time.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use super::calc::{AppRow, ProcId, display_fallback, find_rows, group, top_n};
use super::sys::{self, Names, Pdh, ProcReader};
use crate::config::SortBy;
use crate::events::{AppEvent, EventSender};

const SAMPLE_MS: u64 = 1000;
/// The first sample comes sooner so the panel fills almost at once.
const FIRST_SAMPLE_MS: u64 = 300;
/// The tab stays open this long before anything is read, so turning past it
/// costs nothing.
const SETTLE: Duration = Duration::from_millis(150);

#[derive(Clone, Debug, Default)]
pub struct SystemSample {
    pub cpu: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub gpu: Option<f32>,
    pub gpu_temp_c: Option<u32>,
    /// Busiest NPU engine; None without an NPU.
    pub npu: Option<f32>,
    pub disk_bps: u64,
    pub net_bps: u64,
    pub apps: Vec<AppRow>,
    /// A new timed reading; false for rows sent again after a sort or a
    /// search, which must not move the graphs (#39).
    pub reading: bool,
}

enum Cmd {
    Sort(SortBy),
    /// Rows for what was typed, from every app; empty: the top ones again.
    Find(String),
    Stop,
}

pub struct Sampler {
    cmd: Sender<Cmd>,
}

impl Sampler {
    pub fn start(tx: EventSender, rows: usize, sort: SortBy) -> Sampler {
        let (cmd, rx) = channel();
        let spawned = std::thread::Builder::new().name("taskmgr-sampler".into()).spawn(move || {
            let Some((sort, query)) = settled(&rx, SETTLE, sort) else { return };
            let mut st = State { query, ..State::new(rows, sort) };
            st.prime();
            let mut wait = FIRST_SAMPLE_MS;
            loop {
                match rx.recv_timeout(Duration::from_millis(wait)) {
                    Ok(Cmd::Sort(s)) => {
                        st.sort = s;
                        tx.send(AppEvent::TaskSample(st.resend()));
                        continue;
                    }
                    Ok(Cmd::Find(q)) => {
                        st.query = q;
                        tx.send(AppEvent::TaskSample(st.resend()));
                        continue;
                    }
                    Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                tx.send(AppEvent::TaskSample(st.sample()));
                wait = SAMPLE_MS;
            }
        });
        if let Err(e) = spawned {
            crate::log::debug(&format!("task manager sampler failed to start: {e}"));
        }
        Sampler { cmd }
    }

    pub fn set_sort(&self, s: SortBy) {
        let _ = self.cmd.send(Cmd::Sort(s));
    }

    pub fn find(&self, typed: &str) {
        let _ = self.cmd.send(Cmd::Find(typed.to_string()));
    }

    /// Signals the thread and returns at once; it exits within one wait.
    pub fn stop(self) {
        let _ = self.cmd.send(Cmd::Stop);
    }
}

/// Waits until the tab has been open for `time`: what is asked for by then
/// (how to sort, what was typed), or None when it closed again.
fn settled(rx: &Receiver<Cmd>, time: Duration, mut sort: SortBy) -> Option<(SortBy, String)> {
    let until = Instant::now() + time;
    let mut query = String::new();
    loop {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(Cmd::Sort(s)) => sort = s,
            Ok(Cmd::Find(q)) => query = q,
            Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => return Some((sort, query)),
        }
    }
}

struct State {
    rows: usize,
    sort: SortBy,
    /// What was typed in the search box.
    query: String,
    procs: ProcReader,
    names: Names,
    pdh: Option<Pdh>,
    npu_luids: Vec<u32>,
    nvidia: Option<windows::Win32::Foundation::LUID>,
    prev_cpu: HashMap<ProcId, u64>,
    prev_sys: Option<(u64, u64)>,
    prev_net: u64,
    prev_at: Instant,
    cpus: u32,
    last: SystemSample,
    all_rows: Vec<AppRow>,
}

impl State {
    fn new(rows: usize, sort: SortBy) -> State {
        State {
            rows,
            sort,
            query: String::new(),
            procs: ProcReader::default(),
            names: Names::default(),
            pdh: Pdh::open(),
            npu_luids: sys::npu_luids(),
            nvidia: sys::nvidia_luid(),
            prev_cpu: HashMap::new(),
            prev_sys: None,
            prev_net: 0,
            prev_at: Instant::now(),
            cpus: std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
            last: SystemSample::default(),
            all_rows: Vec::new(),
        }
    }

    /// Baseline counters so the first real sample has deltas.
    fn prime(&mut self) {
        self.prev_cpu = self.procs.read().into_iter().map(|p| (p.id, p.cpu_100ns)).collect();
        self.prev_sys = sys::system_times();
        self.prev_net = sys::net_octets();
        if let Some(p) = &self.pdh {
            p.collect();
        }
        self.prev_at = Instant::now();
    }

    fn sample(&mut self) -> SystemSample {
        let now = Instant::now();
        let elapsed_100ns = (now - self.prev_at).as_nanos() as u64 / 100;
        let secs = (now - self.prev_at).as_secs_f64().max(0.001);
        self.prev_at = now;

        let raw = self.procs.read();
        self.all_rows = group(&self.prev_cpu, &raw, elapsed_100ns, self.cpus);
        self.prev_cpu = raw.iter().map(|p| (p.id, p.cpu_100ns)).collect();
        let alive: HashSet<ProcId> = self.prev_cpu.keys().copied().collect();
        self.names.retain(&alive);

        let sys_now = sys::system_times();
        let cpu = match (self.prev_sys, sys_now) {
            (Some(a), Some(b)) => sys::system_cpu(a, b),
            _ => 0.0,
        };
        self.prev_sys = sys_now;

        let net = sys::net_octets();
        let net_bps = (net.saturating_sub(self.prev_net) as f64 / secs) as u64;
        self.prev_net = net;

        let (gpu, gpu_temp_c, npu, disk_bps) = self.gpu_and_disk();
        let (mem_used, mem_total) = sys::memory();
        self.last = SystemSample { cpu, mem_used, mem_total, gpu, gpu_temp_c, npu, disk_bps, net_bps, apps: Vec::new(), reading: false };
        SystemSample { reading: true, ..self.resend() }
    }

    /// The last machine totals with the rows re-sorted (after a sort change).
    fn resend(&mut self) -> SystemSample {
        let searching = !self.query.trim().is_empty();
        // A search looks through every app, by the names people know them by.
        let mut rows = if searching { self.all_rows.clone() } else { top_n(self.all_rows.clone(), self.sort, self.rows) };
        for row in &mut rows {
            let (path, desc) = self.names.resolve(&row.key, &row.procs);
            row.display = desc.unwrap_or_else(|| display_fallback(&row.display));
            row.exe_path = path;
            row.admin = !row.protected && row.procs.iter().any(|&id| self.names.admin(id));
        }
        if searching {
            rows = find_rows(rows, &self.query, self.rows);
        }
        SystemSample { apps: rows, ..self.last.clone() }
    }

    fn gpu_and_disk(&mut self) -> (Option<f32>, Option<u32>, Option<f32>, u64) {
        let Some(pdh) = &self.pdh else { return (None, None, None, 0) };
        pdh.collect();
        let inst = pdh.gpu_instances();
        let disk = pdh.disk_bps();
        // NPU engines count as Compute engines of their own adapter: they
        // belong in their own figure, not in the GPU's.
        let npu = super::calc::engines_percent(&inst, |low| low.is_some_and(|l| self.npu_luids.contains(&l)));
        let gpu = super::calc::engines_percent(&inst, |low| low.is_none_or(|l| !self.npu_luids.contains(&l)));
        // Only ask for the temperature while the NVIDIA GPU is already awake: querying a
        // sleeping laptop dGPU would wake it and cost battery.
        let awake = self.nvidia.filter(|luid| super::calc::luid_busy(&inst, luid.LowPart));
        let temp = awake.and_then(sys::gpu_temperature);
        (gpu, temp, npu, disk)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_only_turned_past_reads_nothing() {
        let (tx, rx) = channel();
        tx.send(Cmd::Stop).unwrap();
        assert!(settled(&rx, Duration::from_secs(5), SortBy::Cpu).is_none());
        // Gone without a word is the same.
        let (tx, rx) = channel();
        drop(tx);
        assert!(settled(&rx, Duration::from_secs(5), SortBy::Cpu).is_none());
    }

    #[test]
    fn what_was_asked_for_meanwhile_is_kept() {
        let (tx, rx) = channel();
        tx.send(Cmd::Sort(SortBy::Memory)).unwrap();
        tx.send(Cmd::Find("note".into())).unwrap();
        let (sort, query) = settled(&rx, Duration::from_millis(20), SortBy::Cpu).unwrap();
        assert!(sort == SortBy::Memory && query == "note");
    }
}
