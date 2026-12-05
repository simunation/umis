//! The simulated network: virtual clock, message queue with seeded
//! latencies and drops, partitions, offline nodes. Gossip goes from the
//! publisher to every reachable subscriber (an idealized mesh).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use umis_core::{Hash, NodeId};
use umis_protocol::types::{SyncRequest, SyncResponse};
use umis_protocol::{Action, Event, Node, Topic, UiEvent};

/// xorshift64*: tiny, deterministic.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next_u64() % (hi - lo + 1)
    }
}

#[derive(Debug, Clone)]
pub struct NetModel {
    pub latency_ms: (u64, u64),
    /// Per-delivery drop probability in per mille.
    pub drop_permille: u64,
}

impl Default for NetModel {
    fn default() -> Self {
        Self { latency_ms: (20, 120), drop_permille: 0 }
    }
}

#[derive(Debug, Clone)]
enum Msg {
    Gossip {
        topic: Topic,
        data: Arc<Vec<u8>>,
        from: NodeId,
        id: u64,
    },
    Request {
        from: usize,
        gid: u64,
        req: SyncRequest,
    },
    Response {
        from: NodeId,
        local_id: u64,
        resp: SyncResponse,
    },
    Failed {
        peer: NodeId,
        local_id: u64,
    },
    Computed {
        id: u64,
        result: Result<Vec<u8>, String>,
    },
    Verified {
        id: u64,
        ok: bool,
    },
    /// A job running on [`SimNet::workers`]: its result is awaited when the message is due,
    /// so delivery times (and the whole run) stay deterministic.
    PendingCompute {
        id: u64,
        ticket: u64,
    },
    PendingVerify {
        id: u64,
        ticket: u64,
    },
}

/// What happened, for observers such as the lab dashboard (recorded when [`SimNet::log`] is on).
#[derive(Debug, Clone)]
pub enum NetLog {
    JobStart { node: usize, id: u64, zone: u32, from: u64, to: u64, aggregate: bool, at: u64 },
    JobDone { node: usize, id: u64, ok: bool, wall: Duration, bytes: usize, cached: bool, at: u64 },
    Ui { node: usize, ev: UiEvent, at: u64 },
}

/// Proving results by job content (`keccak(signer ‖ borsh(job without id))`): a replay of the
/// same run (the lab's rewind) reuses them instead of proving again. Bounded: the oldest
/// results go first once `cap` bytes are held.
#[derive(Default)]
pub struct ProveCacheInner {
    map: HashMap<Hash, Result<Vec<u8>, String>>,
    order: std::collections::VecDeque<Hash>,
    pub bytes: usize,
    pub cap: usize,
    pub hits: u64,
}

impl ProveCacheInner {
    pub fn new(cap: usize) -> Self {
        Self { cap, ..Default::default() }
    }
    pub fn get(&mut self, k: &Hash) -> Option<Result<Vec<u8>, String>> {
        let r = self.map.get(k).cloned();
        if r.is_some() {
            self.hits += 1;
        }
        r
    }
    pub fn insert(&mut self, k: Hash, r: Result<Vec<u8>, String>) {
        let size = r.as_ref().map(|b| b.len()).unwrap_or(0);
        if size > self.cap || self.map.contains_key(&k) {
            return;
        }
        while self.bytes + size > self.cap {
            let Some(old) = self.order.pop_front() else { break };
            if let Some(Ok(b)) = self.map.remove(&old) {
                self.bytes -= b.len();
            }
        }
        self.bytes += size;
        self.order.push_back(k);
        self.map.insert(k, r);
    }
    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

pub type ProveCache = Arc<Mutex<ProveCacheInner>>;

pub fn job_key(signer: &NodeId, job: &umis_proof::ProveJob) -> Hash {
    let mut j = job.clone();
    j.id = 0;
    let mut bytes = signer.0.to_vec();
    bytes.extend(borsh::to_vec(&j).expect("borsh job"));
    umis_core::keccak256(&bytes)
}

pub struct SimNode {
    pub node: Node,
    pub online: bool,
    pub group: u32,
    pub wake: u64,
    pub subs: BTreeSet<Topic>,
    /// Clock skew (ms) of this node.
    pub skew: i64,
    pub label: String,
}

/// Extra delay for messages matching (sender, topic) — used to stage races.
#[derive(Debug, Clone)]
pub struct DelayRule {
    pub from: NodeId,
    pub topic: Topic,
    pub extra_ms: u64,
    pub until_ms: u64,
}

pub struct SimNet {
    pub now: u64,
    pub nodes: Vec<SimNode>,
    pub index: HashMap<NodeId, usize>,
    pub model: NetModel,
    pub rng: Rng,
    pub delays: Vec<DelayRule>,
    queue: BinaryHeap<Reverse<(u64, u64, usize)>>,
    msgs: HashMap<u64, Msg>,
    seq: u64,
    gid: u64,
    requests: HashMap<u64, (usize, u64)>,
    pub delivered: u64,
    pub events: u64,
    /// Simulated proving time of async backends.
    pub prove_delay_ms: u64,
    /// Simulated time of an off-loop share check (`Action::Verify`, B8).
    pub verify_delay_ms: u64,
    /// Wall time spent per event kind (profiling).
    pub cost: std::collections::BTreeMap<String, (u64, std::time::Duration)>,
    /// Run proving and share checks on this pool, in parallel (results still arrive at their
    /// deterministic simulated times); `None`: inline.
    pub workers: Option<Arc<rayon::ThreadPool>>,
    /// With `workers`: proving jobs run at most this many at a time, each on the whole pool
    /// (`ThreadPool::install`), so memory holds a few proofs at once rather than every queued one.
    pub job_lanes: usize,
    lanes: Option<std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>>,
    pub prove_cache: Option<ProveCache>,
    /// Observer log (drained by the caller); `None`: off.
    pub log: Option<Vec<NetLog>>,
    tickets: HashMap<u64, Receiver<(Result<Vec<u8>, String>, Duration, bool)>>,
    vtickets: HashMap<u64, Receiver<bool>>,
    ticket: u64,
}

impl SimNet {
    pub fn new(seed: u64, model: NetModel) -> Self {
        Self {
            now: 0,
            nodes: Vec::new(),
            index: HashMap::new(),
            model,
            rng: Rng::new(seed),
            delays: Vec::new(),
            queue: BinaryHeap::new(),
            msgs: HashMap::new(),
            seq: 0,
            gid: 0,
            requests: HashMap::new(),
            delivered: 0,
            events: 0,
            prove_delay_ms: 500,
            verify_delay_ms: 50,
            cost: Default::default(),
            workers: None,
            job_lanes: 2,
            lanes: None,
            prove_cache: None,
            log: None,
            tickets: HashMap::new(),
            vtickets: HashMap::new(),
            ticket: 0,
        }
    }

    pub fn add(&mut self, node: Node, label: String) -> usize {
        let i = self.nodes.len();
        self.index.insert(node.me, i);
        let skew = (self.rng.range(0, 60) as i64) - 30;
        self.nodes.push(SimNode { node, online: true, group: 0, wake: 0, subs: BTreeSet::new(), skew, label });
        i
    }

    fn reachable(&self, a: usize, b: usize) -> bool {
        a != b && self.nodes[a].online && self.nodes[b].online && self.nodes[a].group == self.nodes[b].group
    }

    fn local_time(&self, i: usize) -> u64 {
        (self.now as i64 + self.nodes[i].skew).max(0) as u64
    }

    fn enqueue(&mut self, at: u64, to: usize, m: Msg) {
        self.seq += 1;
        self.msgs.insert(self.seq, m);
        self.queue.push(Reverse((at, self.seq, to)));
    }

    fn latency(&mut self) -> u64 {
        let (lo, hi) = self.model.latency_ms;
        self.rng.range(lo, hi)
    }

    /// Connects every pair of reachable nodes (start, partition changes).
    pub fn connect_all(&mut self) {
        let n = self.nodes.len();
        for i in 0..n {
            for j in 0..n {
                if self.reachable(i, j) {
                    let peer = self.nodes[j].node.me;
                    self.deliver(i, Event::PeerConnected(peer));
                }
            }
        }
    }

    pub fn set_online(&mut self, i: usize, online: bool) {
        if self.nodes[i].online == online {
            return;
        }
        let me = self.nodes[i].node.me;
        if !online {
            for j in 0..self.nodes.len() {
                if self.reachable(i, j) {
                    self.deliver(j, Event::PeerDisconnected(me));
                }
            }
            self.nodes[i].online = false;
        } else {
            self.nodes[i].online = true;
            for j in 0..self.nodes.len() {
                if self.reachable(i, j) {
                    let pj = self.nodes[j].node.me;
                    self.deliver(i, Event::PeerConnected(pj));
                    self.deliver(j, Event::PeerConnected(me));
                }
            }
        }
    }

    /// Moves nodes into partition groups; cross-group links drop.
    pub fn partition(&mut self, groups: &BTreeMap<usize, u32>) {
        let n = self.nodes.len();
        let before: Vec<Vec<bool>> = (0..n).map(|i| (0..n).map(|j| self.reachable(i, j)).collect()).collect();
        for (i, g) in groups {
            self.nodes[*i].group = *g;
        }
        for i in 0..n {
            for j in 0..n {
                let now = self.reachable(i, j);
                if before[i][j] && !now && self.nodes[i].online {
                    let pj = self.nodes[j].node.me;
                    self.deliver(i, Event::PeerDisconnected(pj));
                } else if !before[i][j] && now {
                    let pj = self.nodes[j].node.me;
                    self.deliver(i, Event::PeerConnected(pj));
                }
            }
        }
    }

    /// Calls the node and executes its actions.
    pub fn deliver(&mut self, i: usize, ev: Event) {
        if !self.nodes[i].online {
            return;
        }
        self.events += 1;
        let t = self.local_time(i);
        let kind = match &ev {
            Event::Gossip { topic, .. } => format!("gossip {}", topic.path()),
            Event::Tick => "tick".into(),
            Event::Request { .. } => "request".into(),
            Event::Response { .. } => "response".into(),
            _ => "other".into(),
        };
        let t0 = std::time::Instant::now();
        let actions = self.nodes[i].node.handle(t, ev);
        let c = self.cost.entry(kind).or_default();
        c.0 += 1;
        c.1 += t0.elapsed();
        self.run_actions(i, actions);
    }

    fn run_actions(&mut self, i: usize, actions: Vec<Action>) {
        let me = self.nodes[i].node.me;
        for a in actions {
            match a {
                Action::Publish { topic, data } => {
                    let data = Arc::new(data);
                    self.gid += 1;
                    let id = self.gid;
                    let extra: u64 = self
                        .delays
                        .iter()
                        .filter(|d| d.from == me && d.topic == topic && self.now < d.until_ms)
                        .map(|d| d.extra_ms)
                        .sum();
                    for j in 0..self.nodes.len() {
                        if !self.reachable(i, j) || !self.nodes[j].subs.contains(&topic) {
                            continue;
                        }
                        if self.model.drop_permille > 0 && self.rng.range(0, 999) < self.model.drop_permille {
                            continue;
                        }
                        let at = self.now + self.latency() + extra;
                        self.enqueue(at, j, Msg::Gossip { topic, data: data.clone(), from: me, id });
                    }
                }
                Action::Request { peer, id, req } => {
                    let Some(&j) = self.index.get(&peer) else { continue };
                    let at = self.now + self.latency();
                    if self.reachable(i, j) {
                        self.gid += 1;
                        let gid = self.gid;
                        self.requests.insert(gid, (i, id));
                        self.enqueue(at, j, Msg::Request { from: i, gid, req });
                    } else {
                        self.enqueue(at, i, Msg::Failed { peer, local_id: id });
                    }
                }
                Action::Respond { id, resp } => {
                    if let Some((src, local_id)) = self.requests.remove(&id) {
                        let at = self.now + self.latency();
                        if self.reachable(i, src) {
                            self.enqueue(at, src, Msg::Response { from: me, local_id, resp });
                        }
                    }
                }
                Action::Subscribe(t) => {
                    self.nodes[i].subs.insert(t);
                }
                Action::Unsubscribe(t) => {
                    self.nodes[i].subs.remove(&t);
                }
                Action::WakeAt(t) => {
                    // node time → sim time
                    self.nodes[i].wake = (t as i64 - self.nodes[i].skew).max(0) as u64;
                }
                Action::Compute(job) => {
                    let now = self.now;
                    if let Some(log) = &mut self.log {
                        let first = job.members.first().unwrap_or(&job);
                        let last = job.members.last().unwrap_or(&job);
                        log.push(NetLog::JobStart {
                            node: i,
                            id: job.id,
                            zone: first.stmt.zone,
                            from: first.stmt.from_slot,
                            to: last.stmt.to_slot,
                            aggregate: job.aggregate,
                            at: now,
                        });
                    }
                    let jid = job.id;
                    let n = &self.nodes[i].node;
                    let (ctx, key, cache) = (n.ctx.clone(), n.cfg.key.clone(), self.prove_cache.clone());
                    let run = move || {
                        let t0 = Instant::now();
                        let k = cache.as_ref().map(|_| job_key(&key.node_id(), &job));
                        if let (Some(c), Some(k)) = (&cache, &k)
                            && let Some(r) = c.lock().expect("cache").get(k)
                        {
                            return (r.clone(), t0.elapsed(), true);
                        }
                        let r = umis_proof::run_job(&ctx.tasks, ctx.backend.as_ref(), &key, &job)
                            .map_err(|e| e.to_string());
                        if let (Some(c), Some(k)) = (&cache, k) {
                            c.lock().expect("cache").insert(k, r.clone());
                        }
                        (r, t0.elapsed(), false)
                    };
                    let at = self.now + self.prove_delay_ms;
                    if let Some(pool) = self.workers.clone() {
                        let (tx, rx) = std::sync::mpsc::channel();
                        let lanes = self.lanes(&pool);
                        let _ = lanes.send(Box::new(move || {
                            let _ = tx.send(pool.install(run));
                        }));
                        self.ticket += 1;
                        self.tickets.insert(self.ticket, rx);
                        let ticket = self.ticket;
                        self.enqueue(at, i, Msg::PendingCompute { id: jid, ticket });
                    } else {
                        let (result, wall, cached) = run();
                        self.log_done(i, jid, &result, wall, cached);
                        self.enqueue(at, i, Msg::Computed { id: jid, result });
                    }
                }
                Action::Verify { id, job } => {
                    // Checked "in a worker", reported after a delay.
                    let at = self.now + self.verify_delay_ms;
                    if let Some(pool) = &self.workers {
                        let ctx = self.nodes[i].node.ctx.clone();
                        let (tx, rx) = std::sync::mpsc::channel();
                        pool.spawn(move || {
                            let _ = tx.send(job.run(&ctx));
                        });
                        self.ticket += 1;
                        self.vtickets.insert(self.ticket, rx);
                        let ticket = self.ticket;
                        self.enqueue(at, i, Msg::PendingVerify { id, ticket });
                    } else {
                        let ok = job.run(&self.nodes[i].node.ctx);
                        self.enqueue(at, i, Msg::Verified { id, ok });
                    }
                }
                Action::Ui(ev) => {
                    let now = self.now;
                    if let Some(log) = &mut self.log {
                        log.push(NetLog::Ui { node: i, ev, at: now });
                    }
                }
                Action::Validate { .. } | Action::Peering { .. } => {}
            }
        }
    }

    /// The job lanes: `job_lanes` threads taking proving jobs in order.
    fn lanes(&mut self, _pool: &Arc<rayon::ThreadPool>) -> std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>> {
        if let Some(l) = &self.lanes {
            return l.clone();
        }
        let (tx, rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..self.job_lanes.max(1) {
            let rx = rx.clone();
            std::thread::Builder::new()
                .name(format!("simnet-lane-{i}"))
                .spawn(move || {
                    loop {
                        let job = rx.lock().expect("lane").recv();
                        match job {
                            Ok(f) => f(),
                            Err(_) => return,
                        }
                    }
                })
                .expect("lane thread");
        }
        self.lanes = Some(tx.clone());
        tx
    }

    fn log_done(&mut self, node: usize, id: u64, r: &Result<Vec<u8>, String>, wall: Duration, cached: bool) {
        let at = self.now;
        if let Some(log) = &mut self.log {
            let bytes = r.as_ref().map(|b| b.len()).unwrap_or(0);
            log.push(NetLog::JobDone { node, id, ok: r.is_ok(), wall, bytes, cached, at });
        }
    }

    /// Jobs started and not yet delivered.
    pub fn jobs_in_flight(&self) -> usize {
        self.tickets.len()
    }

    /// Runs until simulated time `t_end`.
    pub fn run_until(&mut self, t_end: u64) {
        loop {
            let next_msg = self.queue.peek().map(|Reverse((t, _, _))| *t);
            let next_wake = self.nodes.iter().enumerate().filter(|(_, n)| n.online).map(|(i, n)| (n.wake, i)).min();
            let t_msg = next_msg.unwrap_or(u64::MAX);
            let t_wake = next_wake.map(|w| w.0).unwrap_or(u64::MAX);
            let t = t_msg.min(t_wake);
            if t > t_end {
                self.now = t_end;
                return;
            }
            self.now = self.now.max(t);
            if t_msg <= t_wake {
                let Reverse((_, seq, to)) = self.queue.pop().expect("peeked");
                let m = self.msgs.remove(&seq).expect("message");
                if !self.nodes[to].online {
                    continue;
                }
                self.delivered += 1;
                match m {
                    Msg::Gossip { topic, data, from, id } => {
                        let data = Arc::try_unwrap(data).unwrap_or_else(|a| (*a).clone());
                        self.deliver(to, Event::Gossip { topic, data, from, msg_id: id.to_be_bytes().to_vec() });
                    }
                    Msg::Request { from, gid, req } => {
                        let peer = self.nodes[from].node.me;
                        self.deliver(to, Event::Request { peer, id: gid, req });
                    }
                    Msg::Response { from, local_id, resp } => {
                        self.deliver(to, Event::Response { peer: from, id: local_id, resp })
                    }
                    Msg::Failed { peer, local_id } => self.deliver(to, Event::RequestFailed { peer, id: local_id }),
                    Msg::Computed { id, result } => self.deliver(to, Event::ComputeDone { id, result }),
                    Msg::Verified { id, ok } => self.deliver(to, Event::VerifyDone { id, ok }),
                    Msg::PendingCompute { id, ticket } => {
                        let rx = self.tickets.remove(&ticket).expect("ticket");
                        let (result, wall, cached) =
                            rx.recv().unwrap_or_else(|_| (Err("worker died".into()), Duration::ZERO, false));
                        self.log_done(to, id, &result, wall, cached);
                        self.deliver(to, Event::ComputeDone { id, result })
                    }
                    Msg::PendingVerify { id, ticket } => {
                        let rx = self.vtickets.remove(&ticket).expect("ticket");
                        let ok = rx.recv().unwrap_or(false);
                        self.deliver(to, Event::VerifyDone { id, ok })
                    }
                }
            } else {
                let i = next_wake.expect("wake").1;
                // Guard against a node asking to be woken in the past forever.
                self.nodes[i].wake = u64::MAX;
                self.deliver(i, Event::Tick);
                if self.nodes[i].wake <= self.now {
                    self.nodes[i].wake = self.now + 1;
                }
            }
        }
    }
}
