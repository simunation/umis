//! The lab engine: one lattice Boltzmann world on an in-process network ([`umis_simnet`]) whose
//! full nodes are the provers, run one zone slot at a time, recorded frame by frame, with
//! attacks injected between steps. Deterministic: a rewind rebuilds the network from genesis and
//! replays the logged commands (proofs come from the bounded prove cache).

use crate::attacks::{self, Attack, AttackState, Cmd};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use task_stencil::{StencilParams, decode_state};
use umis_core::NodeId;
use umis_protocol::beacon::state::{CommitStatus, RollbackReason};
use umis_simnet::net::{NetLog, ProveCacheInner};
use umis_simnet::{Sim, SimConfig};
use umis_stencil::lbm::{Lbm, U};
use umis_stencil::{Grid, Rule};

/// What the lab runs. Changing it starts a new world.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LabConfig {
    /// Genesis zones `[x, y]` (at most 8 × 8).
    pub region: [i32; 2],
    /// Cells per zone side.
    pub n: u32,
    /// `mock` (no STARKs), `test` (STARK, fast insecure FRI preset), `p100` (STARK, ≥ 100 proven bits).
    pub proof: String,
    /// Full nodes: every one follows every zone, mints, proves and validates.
    pub provers: usize,
    /// Worker threads for proving and share checks (the event loop is one more thread).
    pub threads: usize,
    /// Generations of the scene evolved natively before genesis.
    pub preroll: u32,
    /// Genesis `L` (beacon slots a commitment may stay unproven).
    pub proof_lag: u64,
    pub seed: u64,
    /// Prove cache budget (GB) for rewinds.
    pub cache_gb: f64,
    /// Zone slots (generations) per commitment = slots per leaf proof (2, 4 or 8; zone slot 4 ticks,
    /// beacon slot `4 × this`).
    #[serde(default = "default_spc")]
    pub slots_per_commit: u64,
}

fn default_spc() -> u64 {
    8
}

impl Default for LabConfig {
    fn default() -> Self {
        Self {
            region: [6, 4],
            n: 32,
            proof: "test".into(),
            provers: 8,
            threads: 8,
            preroll: 300,
            proof_lag: 2,
            seed: 7,
            cache_gb: 6.0,
            slots_per_commit: 8,
        }
    }
}

impl LabConfig {
    fn sim_config(&self) -> SimConfig {
        let mut c = SimConfig::stencil(self.seed, "lbm");
        c.region = Some(self.region);
        c.n_loc = self.n;
        c.members_per_zone = 0;
        c.full_nodes = self.provers.max(2);
        // 4-tick zone slots (1 s, minting windows of 250 ms); the beacon slot sets the commitment
        // period: 2-tick zone slots made fallback races and cross-link rollbacks routine.
        c.slot_ticks = vec![4];
        c.beacon_slot_ticks = 4 * self.slots_per_commit;
        c.proof_lag = self.proof_lag;
        c.pattern = 2 | (self.preroll.min(task_stencil::lab::MAX_PREROLL) << 8);
        match self.proof.as_str() {
            "mock" => {}
            p => {
                c.proof_backend = task_water3d::air::BACKEND_ID.into();
                c.stark_config = Some(if p == "p100" { "koalabear".into() } else { "koalabear-test".into() });
            }
        }
        c
    }

    pub fn validate(&self) -> Result<(), String> {
        let [x, y] = self.region;
        if !(1..=8).contains(&x) || !(1..=8).contains(&y) {
            return Err("region must be within 8 × 8 zones".into());
        }
        if !(8..=128).contains(&self.n) {
            return Err("zone size n must be in 8..=128".into());
        }
        if !["mock", "test", "p100"].contains(&self.proof.as_str()) {
            return Err("proof must be mock, test or p100".into());
        }
        if !(2..=16).contains(&self.provers) || !(1..=8).contains(&self.threads) {
            return Err("2–16 provers and 1–8 worker threads".into());
        }
        if ![2, 4, 8].contains(&self.slots_per_commit) {
            return Err("slots per commitment must be 2, 4 or 8".into());
        }
        if self.proof_lag == 0 || self.proof_lag > 8 {
            return Err("proof lag must be 1–8 beacon slots".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ZoneFrame {
    pub id: u32,
    pub point: [i32; 2],
    /// Zone slot of the live tip (the observer's best block) and its generation.
    pub tip_slot: u64,
    pub generation: u64,
    /// Highest zone slot end covered by a commitment / a proven one / a settled one.
    pub committed_to: u64,
    pub proven_to: u64,
    pub settled_to: u64,
    /// Cells of the tip board that differ from the monolithic reference at its generation.
    pub divergence: u32,
    /// Node index that minted the tip block.
    pub minter: Option<usize>,
    /// A prover is working on this zone.
    pub proving: bool,
    /// An adversary's claimed board differs from the observer's (shown as a ghost).
    pub ghost: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeFrame {
    pub idx: usize,
    pub label: String,
    pub id: String,
    pub online: bool,
    pub observer: bool,
    pub adversary: Vec<String>,
    /// `(zone, from slot, to slot, aggregate, ms busy)` of the jobs in flight.
    pub jobs: Vec<(u32, u64, u64, bool, u64)>,
    pub proved: u64,
    pub failed: u64,
    pub minted: u64,
    pub proof_mb: f64,
    pub last_ms: u64,
    pub avg_ms: u64,
    pub stake: u64,
    pub balance: u64,
    pub invalid_blocks: u64,
    pub faults_reported: u64,
    pub group: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct LabEvent {
    pub frame: usize,
    pub generation: u64,
    pub kind: String,
    /// `info`, `good`, `warn`, `bad`.
    pub sev: &'static str,
    pub zone: Option<u32>,
    pub node: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Frame {
    pub idx: usize,
    pub step: u64,
    pub sim_ms: u64,
    pub wall_ms: u64,
    pub beacon_slot: u64,
    pub head_slot: u64,
    pub finalized_slot: u64,
    pub zones: Vec<ZoneFrame>,
    pub nodes: Vec<NodeFrame>,
    pub events: Vec<LabEvent>,
    pub attacks: Vec<AttackState>,
    pub rss_mb: u64,
    pub step_ms: u64,
    #[serde(skip)]
    pub field: Arc<Vec<u8>>,
    #[serde(skip)]
    pub diff: Option<Arc<Vec<u8>>>,
    #[serde(skip)]
    pub ghost: Option<Arc<Vec<u8>>>,
    #[serde(skip)]
    pub boards: Vec<Arc<Grid>>,
}

/// Static facts of the current world.
#[derive(Debug, Clone, Serialize)]
pub struct Meta {
    pub config: LabConfig,
    pub world: [usize; 2],
    pub n: usize,
    pub zones: Vec<(u32, [i32; 2])>,
    pub nodes: Vec<(usize, String, String)>,
    pub omega: f64,
    pub viscosity: f64,
    pub beacon_slot_ms: u64,
    pub zone_slot_ms: u64,
    pub slots_per_beacon: u64,
    pub catalogue: Vec<attacks::AttackInfo>,
    pub scenarios: Vec<attacks::ScenarioInfo>,
    pub proof_preset: String,
    pub generation0: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Status {
    pub playing: bool,
    pub busy: Option<String>,
    pub frames: usize,
    pub speed_ms: u64,
    pub world_id: u64,
    pub cache_mb: u64,
    pub cache_hits: u64,
    pub error: Option<String>,
}

/// Shared between the engine thread and the HTTP server.
#[derive(Default)]
pub struct Shared {
    pub meta: Option<Meta>,
    pub frames: Vec<Arc<Frame>>,
    pub status: Status,
}

pub type SharedRef = Arc<RwLock<Shared>>;

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Control {
    Play,
    Pause,
    Step { count: Option<u64> },
    Speed { ms: u64 },
    Rewind { frame: usize },
    Reset { config: LabConfig },
    Inject { attack: Attack },
    Scenario { name: String },
}

struct JobRun {
    zone: u32,
    from: u64,
    to: u64,
    aggregate: bool,
    since: Instant,
}

#[derive(Default)]
struct NodeTally {
    jobs: HashMap<u64, JobRun>,
    proved: u64,
    failed: u64,
    bytes: u64,
    last_ms: u64,
    total_ms: u64,
}

pub struct Engine {
    pub cfg: LabConfig,
    sim: Sim,
    params: Vec<StencilParams>,
    points: Vec<[i32; 2]>,
    world: [usize; 2],
    pub step: u64,
    /// `(step, command)` applied before that step, in order.
    log: Vec<(u64, Cmd)>,
    /// Commands scheduled for a future step (scenarios).
    pub scheduled: Vec<(u64, Cmd)>,
    attacks: Vec<AttackState>,
    tallies: Vec<NodeTally>,
    reference: BTreeMap<u64, Arc<Grid>>,
    seen_rollbacks: usize,
    seen_slashes: usize,
    last_invalid: Vec<u64>,
    last_boards: Vec<(umis_core::Hash, Arc<Grid>)>,
    status_cache: BTreeMap<(u32, u64), u8>,
    started: Instant,
    rule: Lbm,
    boundary: Vec<u32>,
    gen0: u64,
}

pub const OBSERVER: usize = 0;

impl Engine {
    pub fn new(cfg: LabConfig, reuse: Option<&Engine>) -> Self {
        let sc = cfg.sim_config();
        let ctx = reuse.filter(|e| e.cfg == cfg).map(|e| e.sim.ctx.clone());
        let cache = reuse.filter(|e| e.cfg == cfg).and_then(|e| e.sim.net.prove_cache.clone()).unwrap_or_else(|| {
            Arc::new(Mutex::new(ProveCacheInner::new((cfg.cache_gb * (1u64 << 30) as f64) as usize)))
        });
        let mut sim = Sim::new_with_ctx(sc, ctx);
        sim.net.workers = Some(Arc::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(cfg.threads)
                .thread_name(|i| format!("lab-prover-{i}"))
                // wide traces (126² zones: 21,528 columns) overflow rayon's default 2 MB stacks
                .stack_size(64 << 20)
                .build()
                .expect("pool"),
        ));
        sim.net.prove_cache = Some(cache);
        // P100 jobs hold several GB each: one at a time (it still uses every worker thread)
        sim.net.job_lanes = if cfg.proof == "p100" { 1 } else { (cfg.threads / 3).clamp(1, 3) };
        sim.net.log = Some(Vec::new());
        sim.net.prove_delay_ms = 100;
        for n in sim.net.nodes.iter_mut() {
            n.node.cfg.keep_blocks = false;
            n.node.cfg.body_keep_slots = Some(1);
            n.node.cfg.body_from_head = true;
            n.node.cfg.zone_keep_slots = 16;
        }
        sim.net.nodes[OBSERVER].label = "p0".into();
        for i in 1..sim.net.nodes.len() {
            sim.net.nodes[i].label = format!("p{i}");
        }
        let mut params = Vec::new();
        let mut points = Vec::new();
        for gz in &sim.genesis.zones {
            let p: StencilParams = serde_json::from_value(gz.params.clone()).expect("stencil params");
            points.push([gz.point[0], gz.point[1]]);
            params.push(p);
        }
        let n = cfg.n as usize;
        let world = [cfg.region[0] as usize * n, cfg.region[1] as usize * n];
        let rule = match params[0].rule {
            task_stencil::RuleId::Lbm { a, t } => Lbm::new(a as i64, t as usize),
            _ => unreachable!("lab worlds are LBM"),
        };
        let boundary = rule.boundary();
        let nodes = sim.net.nodes.len();
        let mut reference = BTreeMap::new();
        let w0 = task_stencil::lab::lab_world(&sim.genesis.seed, &params[0]);
        reference.insert(0, w0);
        Self {
            cfg,
            sim,
            params,
            points,
            world,
            step: 0,
            log: Vec::new(),
            scheduled: Vec::new(),
            attacks: Vec::new(),
            tallies: (0..nodes).map(|_| NodeTally::default()).collect(),
            reference,
            seen_rollbacks: 0,
            seen_slashes: 0,
            last_invalid: vec![0; nodes],
            last_boards: Vec::new(),
            status_cache: BTreeMap::new(),
            started: Instant::now(),
            rule,
            boundary,
            gen0: 0,
        }
    }

    pub fn meta(&self) -> Meta {
        let p = &self.sim.ctx.p;
        let zone_ms = 4 * p.tick_ms;
        let omega = self.rule.a as f64 / (1u64 << self.rule.t) as f64;
        Meta {
            config: self.cfg.clone(),
            world: self.world,
            n: self.cfg.n as usize,
            zones: self.points.iter().enumerate().map(|(i, p)| (i as u32, *p)).collect(),
            nodes: self
                .sim
                .net
                .nodes
                .iter()
                .enumerate()
                .map(|(i, n)| (i, n.label.clone(), n.node.me.short()))
                .collect(),
            omega,
            viscosity: (1.0 / omega - 0.5) / 3.0,
            beacon_slot_ms: p.beacon_slot_ticks * p.tick_ms,
            zone_slot_ms: zone_ms,
            slots_per_beacon: self.cfg.slots_per_commit,
            catalogue: attacks::catalogue(),
            scenarios: attacks::scenarios(),
            proof_preset: match self.cfg.proof.as_str() {
                "mock" => "mock proofs (no STARK; the protocol still checks everything else)".into(),
                "p100" => "STARK P100: ≥ 100 proven bits (KoalaBear, FRI lb2, 128 queries)".into(),
                _ => "STARK test preset: real AIR and lookups, fast insecure FRI".into(),
            },
            generation0: self.gen0,
        }
    }

    pub fn nodes(&self) -> usize {
        self.sim.net.nodes.len()
    }

    pub fn zones(&self) -> usize {
        self.points.len()
    }

    pub fn sim(&self) -> &Sim {
        &self.sim
    }

    pub fn sim_mut(&mut self) -> &mut Sim {
        &mut self.sim
    }

    pub fn params(&self, z: u32) -> &StencilParams {
        &self.params[z as usize]
    }

    pub fn now_gen(&self) -> u64 {
        self.step
    }

    /// Queues a command before the next step (and logs it for replays).
    pub fn command(&mut self, c: Cmd) -> Result<(), String> {
        attacks::check(self, &c)?;
        self.log.push((self.step, c.clone()));
        let st = attacks::apply(self, c);
        self.attacks.push(st);
        Ok(())
    }

    /// One zone slot of simulated time; returns the frame.
    pub fn advance(&mut self, frame_idx: usize, record: bool) -> Option<Frame> {
        // scheduled commands due now
        let due: Vec<Cmd> = {
            let (now, rest): (Vec<_>, Vec<_>) = self.scheduled.drain(..).partition(|(s, _)| *s <= self.step);
            self.scheduled = rest;
            now.into_iter().map(|(_, c)| c).collect()
        };
        for c in due {
            let _ = self.command(c);
        }
        attacks::retry_armed(self);
        let t0 = Instant::now();
        let zone_ms = 4 * self.sim.ctx.p.tick_ms;
        self.step += 1;
        let t_end = self.sim.slot_start(0) + self.step * zone_ms;
        self.sim.net.run_until(t_end);
        // Nodes prune zone history (blocks, states, stored proof shares) every 8 beacon heights;
        // with 8-slot commitments of 126² zones that is ~20 GB of shares across the in-process
        // nodes. Prune every step instead (the same rule, just more often).
        for n in self.sim.net.nodes.iter_mut() {
            let st = n.node.chain.head_state().clone();
            let keep = n.node.cfg.zone_keep_slots;
            for eng in n.node.engines.values_mut() {
                eng.prune(&st, keep);
            }
        }
        let step_ms = t0.elapsed().as_millis() as u64;
        let logs = self.sim.net.log.as_mut().map(std::mem::take).unwrap_or_default();
        let mut events = Vec::new();
        self.tally(logs, frame_idx, &mut events);
        if !record {
            self.observe_logs_only(&mut events, frame_idx);
            return None;
        }
        Some(self.capture(frame_idx, step_ms, events))
    }

    fn tally(&mut self, logs: Vec<NetLog>, frame: usize, events: &mut Vec<LabEvent>) {
        let mut faults: BTreeMap<(u32, u64, u8, String), Vec<usize>> = BTreeMap::new();
        for l in logs {
            match l {
                NetLog::JobStart { node, id, zone, from, to, aggregate, .. } => {
                    self.tallies[node].jobs.insert(id, JobRun { zone, from, to, aggregate, since: Instant::now() });
                }
                NetLog::JobDone { node, id, ok, wall, bytes, cached, .. } => {
                    let t = &mut self.tallies[node];
                    let run = t.jobs.remove(&id);
                    if ok {
                        t.proved += 1;
                        t.bytes += bytes as u64;
                        if !cached {
                            t.last_ms = wall.as_millis() as u64;
                            t.total_ms += t.last_ms;
                        }
                    } else {
                        t.failed += 1;
                        if let Some(r) = run {
                            events.push(LabEvent {
                                frame,
                                generation: self.step,
                                kind: "proof_failed".into(),
                                sev: "bad",
                                zone: Some(r.zone),
                                node: Some(node),
                                text: format!(
                                    "p{node} could not prove zone {} slots {}–{}: the claimed board is not the rule's output",
                                    r.zone,
                                    r.from,
                                    r.to.saturating_sub(1)
                                ),
                            });
                        }
                    }
                }
                NetLog::Ui { node, ev, .. } => {
                    if let umis_protocol::UiEvent::Fault { kind, zone, slot, minter } = ev {
                        faults.entry((zone, slot, kind, minter)).or_default().push(node);
                    }
                }
            }
        }
        for ((zone, slot, kind, minter), mut who) in faults {
            who.sort();
            let what = match kind {
                0 => "an invalid transition",
                1 => "a non-causal input",
                2 => "a double-signed slot",
                _ => "a fault",
            };
            let culprit = self
                .sim
                .net
                .nodes
                .iter()
                .position(|n| n.node.me.short() == minter)
                .map(|i| format!("p{i}"))
                .unwrap_or(minter);
            events.push(LabEvent {
                frame,
                generation: self.step,
                kind: "fault".into(),
                sev: "warn",
                zone: Some(zone),
                node: who.first().copied(),
                text: format!(
                    "{} re-executed zone {zone} slot {slot} and report {what} by {culprit}: fraud evidence goes to the beacon",
                    who.iter().map(|i| format!("p{i}")).collect::<Vec<_>>().join(", ")
                ),
            });
        }
    }

    fn observe_logs_only(&mut self, events: &mut Vec<LabEvent>, frame: usize) {
        let st = self.sim.node(OBSERVER).chain.head_state().clone();
        self.chain_events(&st, frame, events);
    }

    fn chain_events(&mut self, st: &umis_protocol::beacon::state::BeaconState, frame: usize, ev: &mut Vec<LabEvent>) {
        let g_now = self.step;
        if st.rollback_log.len() < self.seen_rollbacks {
            self.seen_rollbacks = 0;
        }
        for r in &st.rollback_log[self.seen_rollbacks..] {
            let why = match r.reason {
                RollbackReason::Fault => "a proven fault: the bad block and everything built on it are discarded",
                RollbackReason::CrossLink => "it consumed an input that was rolled back",
                RollbackReason::MissingProof => "no valid proof arrived within the proof lag L",
                RollbackReason::Synchronized => "keeps lockstep with a rolled-back neighbour",
            };
            ev.push(LabEvent {
                frame,
                generation: g_now,
                kind: "rollback".into(),
                sev: if r.reason == RollbackReason::Synchronized { "warn" } else { "bad" },
                zone: Some(r.zone),
                node: None,
                text: format!("zone {} rolls back to slot {} ({:?}): {why}", r.zone, r.j_r, r.reason),
            });
        }
        self.seen_rollbacks = st.rollback_log.len();
        if st.slash_log.len() < self.seen_slashes {
            self.seen_slashes = 0;
        }
        for s in &st.slash_log[self.seen_slashes..] {
            let who = self.sim.index_of(&s.minter);
            ev.push(LabEvent {
                frame,
                generation: g_now,
                kind: "slash".into(),
                sev: "good",
                zone: Some(s.zone),
                node: who,
                text: format!(
                    "{} slashed {} stake for zone {} slot {} (reporter earns {})",
                    who.map(|i| format!("p{i}")).unwrap_or_else(|| s.minter.short()),
                    s.slashed,
                    s.zone,
                    s.zone_slot,
                    s.reward
                ),
            });
        }
        self.seen_slashes = st.slash_log.len();
        for i in 0..self.sim.net.nodes.len() {
            let inv = self.sim.node(i).stats.invalid_blocks;
            if inv > self.last_invalid[i] && i == OBSERVER {
                ev.push(LabEvent {
                    frame,
                    generation: g_now,
                    kind: "rejected".into(),
                    sev: "warn",
                    zone: None,
                    node: Some(i),
                    text: format!(
                        "the observer rejected {} invalid zone block(s) on re-execution",
                        inv - self.last_invalid[i]
                    ),
                });
            }
            self.last_invalid[i] = inv;
        }
    }

    /// The reference world at generation `g` (computed forward and cached).
    fn reference_at(&mut self, g: u64) -> Option<Arc<Grid>> {
        if let Some(w) = self.reference.get(&g) {
            return Some(w.clone());
        }
        let (&g0, w0) = self.reference.range(..g).next_back()?;
        if g - g0 > 4096 {
            return None;
        }
        let mut w = (**w0).clone();
        for k in g0 + 1..=g {
            w = task_stencil::lab::step_world(&self.rule, &w, &self.boundary);
            self.reference.insert(k, Arc::new(w.clone()));
        }
        // keep a window
        while self.reference.len() > 256 {
            let first = *self.reference.keys().next().expect("non-empty");
            self.reference.remove(&first);
        }
        self.reference.get(&g).cloned()
    }

    fn zone_tip(&self, node: usize, z: u32) -> Option<(u64, umis_core::Hash, Arc<Vec<u8>>, Option<NodeId>)> {
        let n = self.sim.node(node);
        let st = n.chain.head_state();
        let zone = st.zones.get(&z)?;
        let e = self.sim.ctx.grid.beacon_slot_at(self.sim.net.now).unwrap_or(0);
        let (_, a) = n.chain.anchor(e).or_else(|| n.chain.anchor(e.saturating_sub(1)))?;
        let eng = n.engines.get(&z)?;
        let tip = eng.best_tip(&a, &n.chain)?;
        let _ = zone;
        let state = tip.state.clone()?;
        let minter = tip.block.as_ref().map(|b| b.header().minter);
        Some((tip.end.saturating_sub(1), tip.hash, state, minter))
    }

    fn capture(&mut self, idx: usize, step_ms: u64, mut events: Vec<LabEvent>) -> Frame {
        let st = self.sim.node(OBSERVER).chain.head_state().clone();
        self.chain_events(&st, idx, &mut events);
        let n = self.cfg.n as usize;
        let [ww, wh] = self.world;
        let mut field = vec![0u8; ww * wh * 6];
        let mut diff = vec![0u8; ww * wh];
        let mut ghost_field: Option<Vec<u8>> = None;
        let mut any_diff = false;
        let mut zones = Vec::new();
        let mut boards = Vec::new();
        if self.last_boards.len() != self.points.len() {
            self.last_boards = self
                .points
                .iter()
                .map(|_| (umis_core::Hash::default(), Arc::new(Grid::filled(n, n, &self.boundary))))
                .collect();
        }
        // forgers: nodes a forgery was armed on (their own fork shows as a ghost while it lives)
        let adversaries: Vec<usize> = {
            let mut v: Vec<usize> = self
                .attacks
                .iter()
                .filter(|a| a.kind == "fake_vortex" && a.node.is_some())
                .filter_map(|a| a.node)
                .collect();
            v.sort();
            v.dedup();
            v
        };
        let proving: Vec<u32> = self.tallies.iter().flat_map(|t| t.jobs.values().map(|j| j.zone)).collect();
        for z in 0..self.points.len() as u32 {
            let p = self.params[z as usize].clone();
            let p = &p;
            let tip = self.zone_tip(OBSERVER, z);
            let tip_hash = tip.as_ref().map(|t| t.1);
            let (tip_slot, generation, board, minter) = match tip {
                Some((slot, hash, state, minter)) => {
                    let board = if self.last_boards[z as usize].0 == hash {
                        self.last_boards[z as usize].1.clone()
                    } else {
                        let g = decode_state(p, &state)
                            .map(|s| Arc::new(s.grid))
                            .unwrap_or_else(|| self.last_boards[z as usize].1.clone());
                        self.last_boards[z as usize] = (hash, g.clone());
                        g
                    };
                    let generation = decode_state(p, &state).map(|s| s.generation).unwrap_or(0);
                    (slot, generation, board, minter.and_then(|m| self.sim.index_of(&m)))
                }
                None => (0, 0, self.last_boards[z as usize].1.clone(), None),
            };
            let [px, py] = self.points[z as usize];
            let (x0, y0) = (px as usize * n, py as usize * n);
            // physics field
            for y in 0..n {
                for x in 0..n {
                    put(&mut field, (y0 + y) * ww + x0 + x, cell_field(board.cell(x, y)));
                }
            }
            // divergence from the monolithic reference
            let mut divergence = 0u32;
            // a zone without a live block yet has nothing to compare
            if tip_hash.is_some()
                && let Some(refw) = self.reference_at(generation)
            {
                for y in 0..n {
                    for x in 0..n {
                        if refw.cell(x0 + x, y0 + y) != board.cell(x, y) {
                            divergence += 1;
                            diff[(y0 + y) * ww + x0 + x] = 255;
                        }
                    }
                }
            }
            any_diff |= divergence > 0;
            // an adversary's own (claimed) tip, if it differs
            let mut ghost = false;
            for &a in &adversaries {
                if let Some((aslot, h, state, _)) = self.zone_tip(a, z)
                    && Some(h) != tip_hash
                    && aslot == tip_slot
                    && let Some(s) = decode_state(p, &state)
                    && s.grid.data != board.data
                {
                    ghost = true;
                    let gf = ghost_field.get_or_insert_with(|| vec![0u8; ww * wh * 6]);
                    for y in 0..n {
                        for x in 0..n {
                            put(gf, (y0 + y) * ww + x0 + x, cell_field(s.grid.cell(x, y)));
                        }
                    }
                }
            }
            let commits = st.commits.get(&z);
            let upto = |f: &dyn Fn(&umis_protocol::beacon::state::CommitInfo) -> bool| {
                commits.map(|l| l.iter().filter(|c| f(c)).map(|c| c.to_slot).max().unwrap_or(0)).unwrap_or(0)
            };
            let committed_to = upto(&|c| c.status != CommitStatus::Invalid);
            let proven_to = upto(&|c| matches!(c.status, CommitStatus::Proven | CommitStatus::Settled));
            let settled_to = upto(&|c| c.status == CommitStatus::Settled);
            for (to, code, what, sev) in [(proven_to, 2u8, "proven", "good"), (settled_to, 3u8, "settled", "info")] {
                let key = (z, to);
                if to > 0 && self.status_cache.get(&key).copied().unwrap_or(0) < code {
                    self.status_cache.insert(key, code);
                    if code == 2 {
                        events.push(LabEvent {
                            frame: idx,
                            generation: self.step,
                            kind: what.into(),
                            sev,
                            zone: Some(z),
                            node: None,
                            text: format!("zone {z}: slots up to {} {what}", to - 1),
                        });
                    }
                }
            }
            zones.push(ZoneFrame {
                id: z,
                point: [px, py],
                tip_slot,
                generation,
                committed_to,
                proven_to,
                settled_to,
                divergence,
                minter,
                proving: proving.contains(&z),
                ghost,
            });
            boards.push(board);
        }
        if self.status_cache.len() > 50_000 {
            self.status_cache.clear();
        }
        let nodes = self.node_frames(&st);
        attacks::update_states(self, &zones, &events, idx);
        let head = self.sim.node(OBSERVER).chain.head();
        Frame {
            idx,
            step: self.step,
            sim_ms: self.sim.net.now,
            wall_ms: self.started.elapsed().as_millis() as u64,
            beacon_slot: self.sim.ctx.grid.beacon_slot_at(self.sim.net.now).unwrap_or(0),
            head_slot: head.slot.unwrap_or(0),
            finalized_slot: self.sim.node(OBSERVER).chain.finalized().slot.unwrap_or(0),
            zones,
            nodes,
            events,
            attacks: self.attacks.clone(),
            rss_mb: rss_mb(),
            step_ms,
            field: Arc::new(field),
            diff: any_diff.then(|| Arc::new(diff)),
            ghost: ghost_field.map(Arc::new),
            boards,
        }
    }

    fn node_frames(&self, st: &umis_protocol::beacon::state::BeaconState) -> Vec<NodeFrame> {
        (0..self.sim.net.nodes.len())
            .map(|i| {
                let sn = &self.sim.net.nodes[i];
                let t = &self.tallies[i];
                let me = sn.node.me;
                let real = t.proved.saturating_sub(0);
                NodeFrame {
                    idx: i,
                    label: sn.label.clone(),
                    id: me.short(),
                    online: sn.online,
                    observer: i == OBSERVER,
                    adversary: attacks::describe(&sn.node.cfg.adversary),
                    jobs: t
                        .jobs
                        .values()
                        .map(|j| (j.zone, j.from, j.to, j.aggregate, j.since.elapsed().as_millis() as u64))
                        .collect(),
                    proved: real,
                    failed: t.failed,
                    minted: sn.node.stats.minted,
                    proof_mb: t.bytes as f64 / 1e6,
                    last_ms: t.last_ms,
                    avg_ms: t.total_ms.checked_div(t.proved).unwrap_or(0),
                    stake: st.nodes.get(&me).map(|e| e.stake).unwrap_or(0),
                    balance: st.balances.get(&me).copied().unwrap_or(0),
                    invalid_blocks: sn.node.stats.invalid_blocks,
                    faults_reported: sn.node.stats.faults_reported,
                    group: sn.group,
                }
            })
            .collect()
    }

    pub fn attacks_mut(&mut self) -> &mut Vec<AttackState> {
        &mut self.attacks
    }

    pub fn log(&self) -> &[(u64, Cmd)] {
        &self.log
    }

    pub fn cache_stats(&self) -> (u64, u64) {
        self.sim
            .net
            .prove_cache
            .as_ref()
            .map(|c| {
                let c = c.lock().expect("cache");
                (c.bytes as u64 >> 20, c.hits)
            })
            .unwrap_or((0, 0))
    }

    /// Replays a logged command list from genesis up to `step` (rewind).
    pub fn replay(cfg: LabConfig, prev: &Engine, log: Vec<(u64, Cmd)>, until: u64, progress: impl Fn(u64)) -> Engine {
        let mut e = Engine::new(cfg, Some(prev));
        let mut log = log.into_iter().peekable();
        while e.step < until {
            while let Some((s, _)) = log.peek() {
                if *s > e.step {
                    break;
                }
                let (_, c) = log.next().expect("peeked");
                let _ = e.command(c);
            }
            e.advance(0, false);
            progress(e.step);
        }
        e
    }
}

/// `(ρ − 1, u_x, u_y)` of an LBM cell as i16 (LE in the field): ρ − 1 in units of 2^−15 (±1),
/// u in units of 2^−15 lattice units.
fn cell_field(c: &[u32]) -> [i16; 3] {
    let (rho, mx, my) = Lbm::moments(c);
    let r = rho.max(1) as f64;
    let q = |v: f64| (v * 32768.0).round().clamp(-32767.0, 32767.0) as i16;
    [q((r - U as f64) / U as f64), q(mx as f64 / r), q(my as f64 / r)]
}

fn put(field: &mut [u8], k: usize, v: [i16; 3]) {
    for (j, x) in v.iter().enumerate() {
        field[6 * k + 2 * j..6 * k + 2 * j + 2].copy_from_slice(&x.to_le_bytes());
    }
}

pub fn rss_mb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS"))
                .and_then(|l| l.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()))
        })
        .map(|kb| kb / 1024)
        .unwrap_or(0)
}

/// Runs the engine thread: applies controls, steps, publishes frames.
pub fn run(shared: SharedRef, rx: std::sync::mpsc::Receiver<Control>, cfg: LabConfig) {
    let mut world_id = 1;
    let mut engine = build(&shared, cfg, None, world_id);
    let mut pending_steps: u64 = 0;
    loop {
        let playing = shared.read().expect("shared").status.playing;
        let ctl = if playing || pending_steps > 0 {
            rx.try_recv().ok()
        } else {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(c) => Some(c),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => return,
            }
        };
        if let Some(c) = ctl {
            match c {
                Control::Play => shared.write().expect("shared").status.playing = true,
                Control::Pause => {
                    shared.write().expect("shared").status.playing = false;
                    pending_steps = 0;
                }
                Control::Step { count } => pending_steps += count.unwrap_or(1).min(10_000),
                Control::Speed { ms } => shared.write().expect("shared").status.speed_ms = ms.min(10_000),
                Control::Inject { attack } => {
                    let r = engine.command(Cmd::Attack(attack));
                    shared.write().expect("shared").status.error = r.err();
                }
                Control::Scenario { name } => {
                    let r = attacks::schedule_scenario(&mut engine, &name);
                    shared.write().expect("shared").status.error = r.err();
                }
                Control::Reset { config } => {
                    if let Err(e) = config.validate() {
                        shared.write().expect("shared").status.error = Some(e);
                        continue;
                    }
                    world_id += 1;
                    pending_steps = 0;
                    engine = build(&shared, config, None, world_id);
                }
                Control::Rewind { frame } => {
                    let target = {
                        let s = shared.read().expect("shared");
                        s.frames.get(frame).map(|f| f.step)
                    };
                    let Some(target) = target else { continue };
                    pending_steps = 0;
                    {
                        let mut s = shared.write().expect("shared");
                        s.status.playing = false;
                        s.status.busy = Some(format!("rewinding: replaying 0 / {target} zone slots"));
                    }
                    let log: Vec<(u64, Cmd)> = engine.log().iter().filter(|(s, _)| *s < target).cloned().collect();
                    let sh = shared.clone();
                    let scheduled: Vec<(u64, Cmd)> = engine.scheduled.clone();
                    let mut next = Engine::replay(engine.cfg.clone(), &engine, log, target, |s| {
                        if s % 4 == 0 {
                            sh.write().expect("shared").status.busy =
                                Some(format!("rewinding: replaying {s} / {target} zone slots"));
                        }
                    });
                    // scenario steps not yet reached stay scheduled
                    next.scheduled = scheduled.into_iter().filter(|(s, _)| *s >= target).collect();
                    // the attack ledger keeps the entries injected before the target
                    let keep: Vec<AttackState> =
                        engine.attacks_mut().iter().filter(|a| a.step < target).cloned().collect();
                    *next.attacks_mut() = keep;
                    engine = next;
                    let mut s = shared.write().expect("shared");
                    s.frames.truncate(frame + 1);
                    s.status.busy = None;
                    s.status.frames = s.frames.len();
                }
            }
            continue;
        }
        if !(playing || pending_steps > 0) {
            continue;
        }
        pending_steps = pending_steps.saturating_sub(1);
        let idx = shared.read().expect("shared").frames.len();
        let t0 = Instant::now();
        let frame = engine.advance(idx, true).expect("recorded");
        let (cache_mb, hits) = engine.cache_stats();
        {
            let mut s = shared.write().expect("shared");
            s.frames.push(Arc::new(frame));
            s.status.frames = s.frames.len();
            s.status.cache_mb = cache_mb;
            s.status.cache_hits = hits;
            // keep memory bounded: old frames drop their full boards (fields stay); ~1.5 GB of boards
            let len = s.frames.len();
            let per = s.frames.last().map(|f| f.boards.iter().map(|b| b.data.len() * 4).sum::<usize>()).unwrap_or(1);
            let keep = (1_500_000_000 / per.max(1)).clamp(50, 1500);
            if len > keep && len % 25 == 0 {
                for f in s.frames.iter_mut().take(len - keep) {
                    if !f.boards.is_empty() {
                        let mut g = (**f).clone();
                        g.boards.clear();
                        *f = Arc::new(g);
                    }
                }
            }
        }
        let speed = shared.read().expect("shared").status.speed_ms;
        let spent = t0.elapsed().as_millis() as u64;
        if speed > spent {
            std::thread::sleep(Duration::from_millis(speed - spent));
        }
        // the engine keeps the latest frame's boards for the lens
        let _ = &engine;
    }
}

fn build(shared: &SharedRef, cfg: LabConfig, prev: Option<&Engine>, world_id: u64) -> Engine {
    {
        let mut s = shared.write().expect("shared");
        s.status.busy = Some(format!(
            "building the world: {}×{} zones of {}², {} generations of pre-roll, {} provers",
            cfg.region[0], cfg.region[1], cfg.n, cfg.preroll, cfg.provers
        ));
        s.status.playing = false;
    }
    let mut e = Engine::new(cfg, prev);
    let first = e.advance(0, true).expect("frame");
    let mut s = shared.write().expect("shared");
    s.meta = Some(e.meta());
    s.frames = vec![Arc::new(first)];
    s.status = Status { world_id, frames: 1, speed_ms: s.status.speed_ms, ..Default::default() };
    e.gen0 = 0;
    e
}

/// The 9 distributions and moments of world cell `(x, y)` in a frame (if it still has boards).
pub fn cell_info(meta: &Meta, f: &Frame, x: usize, y: usize) -> Option<serde_json::Value> {
    let n = meta.n;
    let z = meta.zones.iter().position(|(_, p)| p[0] as usize == x / n && p[1] as usize == y / n)?;
    let b = f.boards.get(z)?;
    let c = b.cell(x % n, y % n);
    let (rho, mx, my) = Lbm::moments(c);
    let zf = &f.zones[z];
    Some(serde_json::json!({
        "zone": z, "local": [x % n, y % n], "g": c,
        "rho": rho as f64 / U as f64,
        "u": [mx as f64 / rho.max(1) as f64, my as f64 / rho.max(1) as f64],
        "generation": zf.generation,
        "tip_slot": zf.tip_slot,
        "diverged": f.diff.as_ref().map(|d| d[y * meta.world[0] + x] != 0).unwrap_or(false),
    }))
}
