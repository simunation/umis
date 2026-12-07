//! The sans-IO node: `handle(now_ms, Event) -> Vec<Action>`.
//!
//! Every call processes the event, then runs the node's duties for the
//! current time (beacon proposals, zone minting, commitments, proofs,
//! heartbeats, votes, sync) and ends with a `WakeAt` action naming the next
//! time something is due.

use crate::beacon::BeaconChain;
use crate::beacon::state::{BeaconState, CommitStatus, NodeKind};
use crate::ctx::Ctx;
use crate::exec;
use crate::ranks;
use crate::types::*;
use crate::zone::{BlockOutcome, InputStore, MintVariant, ZoneEngine, check_vote};
use borsh::BorshDeserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use umis_core::records::*;
use umis_core::{Hash, NodeId, SecretKey, SegRecord, bmt};

mod duties;
pub mod snapshot;
mod sync;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VotePolicy {
    Auto,
    Manual,
    RejectAll,
}

/// Rewrites a zone state (adversary tests: "fake physics" with re-derived roots).
#[derive(Clone)]
pub struct TamperFn(pub Arc<dyn Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync>);

impl std::fmt::Debug for TamperFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TamperFn")
    }
}

/// Misbehaviour for adversary and fault scenarios.
#[derive(Debug, Clone, Default)]
pub struct Adversary {
    /// Mint the next block of `zone` at or after `slot` with the honest state rewritten by `tamper`
    /// and every root and output re-derived from it (a consistent but false transition); once.
    pub tamper_at: Option<(ZoneId, u64)>,
    pub tamper: Option<TamperFn>,
    /// Mint a block with a wrong state root at `(zone, slot)`.
    pub corrupt_at: Option<(ZoneId, u64)>,
    /// Mint two different blocks at `(zone, slot)`.
    pub equivocate_at: Option<(ZoneId, u64)>,
    /// Record a non-causal InputRef at `(zone, slot)`.
    pub forge_input_at: Option<(ZoneId, u64)>,
    /// Never prove or submit proof commitments for `(zone, commit slot)`.
    pub withhold_proofs: Option<(ZoneId, u64)>,
    /// Never prove or submit proof commitments for `zone`'s commit slots in `[from, to]`.
    pub withhold_range: Option<(ZoneId, u64, u64)>,
    /// Send a junk proof commitment and junk shares for every zone commitment as soon as
    /// it is pooled, instead of real ones.
    pub junk_proofs: bool,
    /// Gossip this node's own proof shares with one proof byte flipped (and the leaf's proof
    /// address re-derived, so receivers must verify them: B8 tests).
    pub corrupt_shares: bool,
    /// As an aggregator, gossip aggregates with one proof byte flipped (INV-STENCIL-AGG-4 tests).
    pub junk_aggregates: bool,
}

#[derive(Debug, Clone)]
pub struct NodeConfig {
    pub key: SecretKey,
    pub vote_policy: VotePolicy,
    /// The devnet faucet key, if this node serves grants.
    pub faucet: Option<SecretKey>,
    pub adversary: Adversary,
    /// Keep old beacon blocks to serve syncing peers.
    pub keep_blocks: bool,
    pub send_heartbeats: bool,
    /// Zone slots of history kept behind the oldest retained commitment.
    pub zone_keep_slots: u64,
    /// Follow (validate) every zone even without being a member or full
    /// node — for observers such as the bootstrap serving the 3D view.
    pub follow_all: bool,
    /// Proving jobs handed to the executor at once; the rest wait in a
    /// queue that runs the most urgent first and drops stale ones.
    pub max_jobs: usize,
    /// Aggregator role (genesis `agg_lag > 0`, INV-STENCIL-AGG-4): build aggregate proof
    /// commitments for proven commitments of the zones this node follows.
    pub aggregator: bool,
    /// Beacon slots an aggregator waits after a commitment is proven (to batch work; tests
    /// aggregate after settlement with it).
    pub agg_min_age: u64,
    /// Replace archived leaf proofs of aggregated, final commitments by the aggregate
    /// (INV-STENCIL-AGG-5).
    pub prune_aggregated: bool,
    /// Drop block bodies (with their proofs) this many slots behind finality, every beacon
    /// height (needs `keep_blocks = false`; for in-process labs, not real nodes).
    pub body_keep_slots: Option<u64>,
    /// Count `body_keep_slots` from the head instead of finality (states are kept either way).
    pub body_from_head: bool,
}

impl NodeConfig {
    pub fn new(key: SecretKey) -> Self {
        Self {
            key,
            vote_policy: VotePolicy::Auto,
            faucet: None,
            adversary: Adversary::default(),
            keep_blocks: true,
            send_heartbeats: true,
            zone_keep_slots: 64,
            follow_all: false,
            max_jobs: usize::MAX,
            aggregator: false,
            agg_min_age: 0,
            prune_aggregated: true,
            body_keep_slots: None,
            body_from_head: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Lock `stake` and join as a zone member or a full node.
    Join {
        stake: u64,
        full_node: bool,
    },
    Leave,
    /// Faucet only: credit test stake.
    Grant {
        to: NodeId,
        amount: u64,
    },
    Propose(Box<ProposeZoneTx>),
    Vote {
        proposal_id: Hash,
        accept: bool,
    },
    /// Submit a tx signed elsewhere (e.g. a proposal built by the CLI).
    SubmitTx(Box<SignedTx>),
}

#[derive(Debug, Clone)]
pub enum Event {
    Tick,
    Gossip {
        topic: Topic,
        data: Vec<u8>,
        from: NodeId,
        msg_id: Vec<u8>,
    },
    Request {
        peer: NodeId,
        id: u64,
        req: SyncRequest,
    },
    Response {
        peer: NodeId,
        id: u64,
        resp: SyncResponse,
    },
    RequestFailed {
        peer: NodeId,
        id: u64,
    },
    PeerConnected(NodeId),
    PeerDisconnected(NodeId),
    Command(Command),
    /// A proving job finished (`Action::Compute`).
    ComputeDone {
        id: u64,
        result: Result<Bytes, String>,
    },
    /// A share check finished (`Action::Verify`): whether the proof verifies.
    VerifyDone {
        id: u64,
        ok: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Validation {
    Accept,
    Ignore,
    Reject,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum UiEvent {
    BeaconHead { slot: u64, height: u64, hash: String },
    Minted { zone: ZoneId, slot: u64 },
    Fault { kind: u8, zone: ZoneId, slot: u64, minter: String },
    Log(String),
}

#[derive(Debug, Clone)]
pub enum Action {
    Publish {
        topic: Topic,
        data: Vec<u8>,
    },
    Validate {
        msg_id: Vec<u8>,
        from: NodeId,
        result: Validation,
    },
    Request {
        peer: NodeId,
        id: u64,
        req: SyncRequest,
    },
    Respond {
        id: u64,
        resp: SyncResponse,
    },
    Subscribe(Topic),
    Unsubscribe(Topic),
    /// Rendezvous/peering hints: zones we serve and zones we consume from.
    Peering {
        zones: Vec<ZoneId>,
        consume: Vec<ZoneId>,
    },
    WakeAt(u64),
    Ui(UiEvent),
    /// Run a proving job off the event loop and report `Event::ComputeDone`.
    Compute(Box<umis_proof::ProveJob>),
    /// Run a share check off the event loop (`ShareCheck::run` with this node's `ctx`) and
    /// report `Event::VerifyDone` (B8). The share's gossip validation waits for the result.
    Verify {
        id: u64,
        job: Box<crate::zone::ShareCheck>,
    },
}

/// Share checks in flight at most; further verifiable shares are ignored (not forwarded)
/// until some finish.
const MAX_CHECKS: usize = 256;

/// A share whose check runs off the event loop: its zone and its gossip message.
#[derive(Debug, Clone)]
struct PendingCheck {
    zone: ZoneId,
    share: ProofShare,
    msg_id: Vec<u8>,
    from: NodeId,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub minted: u64,
    pub proposed: u64,
    pub faults_reported: u64,
    pub invalid_blocks: u64,
    pub rejected_beacon: u64,
    pub zone_blocks_accepted: u64,
    pub input_staleness_sum: u64,
    pub input_staleness_n: u64,
    /// Blocks accepted for a zone slot that already had one (fallback races).
    pub forks: u64,
    /// Slot proofs this node made (async backends) and queued jobs dropped
    /// because their block went stale.
    pub proved: u64,
    pub jobs_dropped: u64,
    /// Aggregate proof commitments this node built (aggregator role).
    pub aggregates_made: u64,
    /// Aggregated commitments whose archived leaf proofs this node replaced by the aggregate
    /// (INV-STENCIL-AGG-5), and the bytes that saved.
    pub proofs_pruned: u64,
    pub proof_bytes_pruned: u64,
    /// Shares checked off the event loop (B8), and those that failed.
    pub shares_checked: u64,
    pub shares_bad: u64,
    /// Proof addresses of the shares this (adversarial) node corrupted (B8 tests).
    pub corrupted_shares: BTreeSet<Hash>,
    /// Gossip received per topic (diagnostics).
    pub gossip_in: BTreeMap<String, u64>,
}

#[derive(Debug, Clone)]
struct PendingReq {
    req: SyncRequest,
    at: u64,
}

pub struct Node {
    pub ctx: Arc<Ctx>,
    pub cfg: NodeConfig,
    pub me: NodeId,
    pub chain: BeaconChain,
    pub engines: BTreeMap<ZoneId, ZoneEngine>,
    pub inputs: InputStore,
    pub stats: Stats,
    beacon_orphans: BTreeMap<Hash, Vec<BeaconBlock>>,
    tx_pool: BTreeMap<Hash, (u64, SignedTx)>,
    zc_pool: BTreeMap<(ZoneId, u64), ZoneCommitEnvelope>,
    pc_pool: BTreeMap<(ZoneId, u64), ProofCommitEnvelope>,
    /// Pooled proof commitments that verified against the head state or that this node
    /// built itself. Others are candidates: replaced by a trusted one, evicted when they
    /// fail a check (proof-pool DoS fix: no junk item can hold a slot until `MissingProof`).
    pc_trusted: BTreeSet<(ZoneId, u64)>,
    /// Further unchecked candidates per key, at most one per signer: when the pooled
    /// candidate is evicted the next one takes its place.
    pc_alts: BTreeMap<(ZoneId, u64), Vec<ProofCommitEnvelope>>,
    /// Zone commitments already on chain whose proof commitment is still missing: a
    /// member can still build one (e.g. after a pooled one failed, or its signer left).
    zc_awaiting: BTreeMap<(ZoneId, u64), ZoneCommitEnvelope>,
    junk_sent: BTreeSet<(ZoneId, u64)>,
    vote_pool: BTreeMap<ZoneId, BTreeMap<(Hash, NodeId), SignedVote>>,
    voted: BTreeSet<Hash>,
    reported: BTreeSet<(NodeId, ZoneId, u64)>,
    pending_faults: Vec<FaultBody>,
    jobs: BTreeMap<u64, (ZoneId, umis_proof::ProveJob)>,
    job_queue: Vec<(ZoneId, umis_proof::ProveJob)>,
    next_job: u64,
    checks: BTreeMap<u64, PendingCheck>,
    next_check: u64,
    /// Aggregate proof commitments for proven commitments (INV-STENCIL-AGG-4), checked.
    agg_pool: BTreeMap<(ZoneId, u64), ProofCommitEnvelope>,
    /// Aggregator jobs in flight: zone, commit slot, its zone commitment, the job.
    agg_jobs: BTreeMap<u64, (ZoneId, u64, ZoneCommitEnvelope, umis_proof::ProveJob)>,
    agg_sent: BTreeSet<(ZoneId, u64)>,
    /// INV-STENCIL-AGG-5: the first final proof envelope of each recent commitment (block,
    /// index), and the next final height to scan.
    prune_originals: BTreeMap<(ZoneId, u64), (Hash, usize)>,
    prune_scanned: u64,
    subscribed: BTreeSet<Topic>,
    peering: (Vec<ZoneId>, Vec<ZoneId>),
    proposed: BTreeSet<u64>,
    heartbeat_sent: BTreeSet<u64>,
    peers: BTreeMap<NodeId, Option<StatusInfo>>,
    next_req: u64,
    pending: BTreeMap<u64, PendingReq>,
    zone_retry: Vec<(ZoneId, Arc<ZoneBlock>, u64)>,
    nonce: u64,
    last_head: Hash,
    last_status_poll: u64,
    started: bool,
}

const MAX_BATCH: u32 = 32;
/// Unchecked proof-commitment candidates kept per key besides the pooled one.
const MAX_PC_ALTS: usize = 8;

impl Node {
    pub fn new(ctx: Arc<Ctx>, cfg: NodeConfig) -> Result<Self, String> {
        let chain = BeaconChain::new(&ctx)?;
        let me = cfg.key.node_id();
        Ok(Self {
            last_head: chain.head().hash,
            ctx,
            cfg,
            me,
            chain,
            engines: BTreeMap::new(),
            inputs: InputStore::default(),
            stats: Stats::default(),
            beacon_orphans: BTreeMap::new(),
            tx_pool: BTreeMap::new(),
            zc_pool: BTreeMap::new(),
            pc_pool: BTreeMap::new(),
            pc_trusted: BTreeSet::new(),
            pc_alts: BTreeMap::new(),
            zc_awaiting: BTreeMap::new(),
            junk_sent: BTreeSet::new(),
            vote_pool: BTreeMap::new(),
            voted: BTreeSet::new(),
            reported: BTreeSet::new(),
            pending_faults: Vec::new(),
            jobs: BTreeMap::new(),
            job_queue: Vec::new(),
            next_job: 0,
            checks: BTreeMap::new(),
            next_check: 0,
            agg_pool: BTreeMap::new(),
            agg_jobs: BTreeMap::new(),
            agg_sent: BTreeSet::new(),
            prune_originals: BTreeMap::new(),
            prune_scanned: 0,
            subscribed: BTreeSet::new(),
            peering: (Vec::new(), Vec::new()),
            proposed: BTreeSet::new(),
            heartbeat_sent: BTreeSet::new(),
            peers: BTreeMap::new(),
            next_req: 1,
            pending: BTreeMap::new(),
            zone_retry: Vec::new(),
            nonce: 0,
            last_status_poll: 0,
            started: false,
        })
    }

    pub fn head_state(&self) -> &Arc<BeaconState> {
        self.chain.head_state()
    }

    pub fn is_full_node(&self) -> bool {
        self.head_state()
            .nodes
            .get(&self.me)
            .is_some_and(|n| n.kind == NodeKind::FullNode && self.head_state().is_active(&self.me))
    }

    pub fn my_zone(&self) -> Option<ZoneId> {
        let s = self.head_state();
        s.nodes.get(&self.me).filter(|_| s.is_active(&self.me)).and_then(|n| n.zone)
    }

    /// Pooled zone / proof commitments (debugging and UI).
    pub fn zc_pool_keys(&self) -> Vec<(ZoneId, u64, bool)> {
        self.zc_pool.keys().map(|k| (k.0, k.1, self.pc_pool.contains_key(k))).collect()
    }

    pub fn tx_pool_len(&self) -> usize {
        self.tx_pool.len()
    }

    pub fn status_info(&self) -> StatusInfo {
        let h = self.chain.head();
        let f = self.chain.finalized();
        StatusInfo {
            head_slot: h.slot,
            head_hash: h.hash,
            finalized_slot: f.slot,
            finalized_hash: f.hash,
            zone: self.my_zone(),
            full_node: self.is_full_node(),
        }
    }

    fn e_now(&self, now: u64) -> Option<u64> {
        self.ctx.grid.beacon_slot_at(now)
    }

    // ------------------------------------------------------------ entry point

    pub fn handle(&mut self, now: u64, ev: Event) -> Vec<Action> {
        let mut out = Vec::new();
        if !self.started {
            self.started = true;
            self.refresh_following(now, &mut out);
        }
        match ev {
            Event::Tick => {}
            Event::Gossip { topic, data, from, msg_id } => {
                if let Some(result) = self.on_gossip(now, topic, &data, from, &msg_id, &mut out) {
                    out.push(Action::Validate { msg_id, from, result });
                }
            }
            Event::Request { peer, id, req } => {
                let resp = self.on_request(now, peer, req);
                out.push(Action::Respond { id, resp });
            }
            Event::Response { peer, id, resp } => self.on_response(now, peer, id, resp, &mut out),
            Event::RequestFailed { id, .. } => {
                self.pending.remove(&id);
            }
            Event::PeerConnected(p) => {
                self.peers.insert(p, None);
                self.request(now, p, SyncRequest::Status, &mut out);
            }
            Event::PeerDisconnected(p) => {
                self.peers.remove(&p);
            }
            Event::Command(c) => self.on_command(now, c, &mut out),
            Event::ComputeDone { id, result } => self.on_compute_done(id, result, &mut out),
            Event::VerifyDone { id, ok } => self.on_verify_done(id, ok, &mut out),
        }
        self.duties(now, &mut out);
        out.push(Action::WakeAt(self.next_wake(now)));
        out
    }

    fn publish(&self, topic: Topic, g: &Gossip, out: &mut Vec<Action>) {
        out.push(Action::Publish { topic, data: borsh::to_vec(g).expect("borsh gossip") });
    }

    fn request(&mut self, now: u64, peer: NodeId, req: SyncRequest, out: &mut Vec<Action>) {
        let id = self.next_req;
        self.next_req += 1;
        self.pending.insert(id, PendingReq { req: req.clone(), at: now });
        out.push(Action::Request { peer, id, req });
    }

    fn sign_tx(&self, tx: Tx) -> SignedTx {
        let sig = self.cfg.key.sign(&tx.address());
        SignedTx { tx, sig }
    }

    fn submit_tx(&mut self, now: u64, t: SignedTx, out: &mut Vec<Action>) {
        let e = self.e_now(now).unwrap_or(0);
        self.tx_pool.insert(t.tx.address(), (e, t.clone()));
        self.publish(Topic::BeaconTx, &Gossip::Tx(Box::new(t)), out);
    }

    // ------------------------------------------------------------ commands

    fn on_command(&mut self, now: u64, c: Command, out: &mut Vec<Action>) {
        match c {
            Command::Join { stake, full_node } => {
                self.nonce += 1;
                let tx = Tx::Join(Join { stake, kind: full_node as u8, nonce: self.nonce, node: self.me });
                let t = self.sign_tx(tx);
                self.submit_tx(now, t, out);
            }
            Command::Leave => {
                self.nonce += 1;
                let t = self.sign_tx(Tx::Leave(Leave { nonce: self.nonce, node: self.me }));
                self.submit_tx(now, t, out);
            }
            Command::Grant { to, amount } => {
                let Some(f) = self.cfg.faucet.clone() else { return };
                self.nonce += 1;
                let tx = Tx::Grant(Grant { amount, nonce: now * 1000 + self.nonce, to });
                let sig = f.sign(&tx.address());
                self.submit_tx(now, SignedTx { tx, sig }, out);
            }
            Command::Propose(p) => {
                let t = self.sign_tx(Tx::ProposeZone(*p));
                if self.on_tx(now, t.clone()) == Validation::Accept {
                    self.publish(Topic::BeaconTx, &Gossip::Tx(Box::new(t)), out);
                } else {
                    out.push(Action::Ui(UiEvent::Log("zone proposal refused".into())));
                }
            }
            Command::SubmitTx(t) => {
                if self.on_tx(now, (*t).clone()) == Validation::Accept {
                    self.publish(Topic::BeaconTx, &Gossip::Tx(t), out);
                } else {
                    out.push(Action::Ui(UiEvent::Log("submitted tx refused".into())));
                }
            }
            Command::Vote { proposal_id, accept } => {
                if let Some(z) = self.my_zone() {
                    self.cast_vote(z, proposal_id, accept, out);
                }
            }
        }
    }

    fn cast_vote(&mut self, z: ZoneId, proposal_id: Hash, accept: bool, out: &mut Vec<Action>) {
        if !self.voted.insert(proposal_id) {
            return;
        }
        let vote = ZoneVote { zone: z, accept, proposal_id, voter: self.me };
        let sv = SignedVote { sig: self.cfg.key.sign(&vote.address()), vote };
        self.vote_pool.entry(z).or_default().insert((proposal_id, self.me), sv.clone());
        self.publish(Topic::ZoneVote(z), &Gossip::Vote(Box::new(sv)), out);
    }

    // ------------------------------------------------------------ gossip

    /// The gossip validation of a message, or `None` when it is decided later (a share
    /// checked off the event loop, [`Node::on_verify_done`]).
    fn on_gossip(
        &mut self,
        now: u64,
        topic: Topic,
        data: &[u8],
        from: NodeId,
        msg_id: &[u8],
        out: &mut Vec<Action>,
    ) -> Option<Validation> {
        *self.stats.gossip_in.entry(topic.path()).or_default() += 1;
        let Ok(g) = Gossip::try_from_slice(data) else { return Some(Validation::Reject) };
        if let (Topic::ZoneProof(z), Gossip::ProofShare(s)) = (topic, &g)
            && s.leaf.zone == z
        {
            let Some(e) = self.engines.get_mut(&z) else { return Some(Validation::Accept) };
            return match e.on_share(&self.ctx, &self.chain, (**s).clone()) {
                crate::zone::ShareVerdict::Stored => Some(Validation::Accept),
                crate::zone::ShareVerdict::Ignored => Some(Validation::Ignore),
                crate::zone::ShareVerdict::Bad => Some(Validation::Reject),
                crate::zone::ShareVerdict::Check(_) if self.checks.len() >= MAX_CHECKS => Some(Validation::Ignore),
                crate::zone::ShareVerdict::Check(job) => {
                    let id = self.next_check;
                    self.next_check += 1;
                    let share = job.share.clone();
                    self.checks.insert(id, PendingCheck { zone: z, share, msg_id: msg_id.to_vec(), from });
                    out.push(Action::Verify { id, job });
                    None
                }
            };
        }
        Some(match (topic, g) {
            (Topic::BeaconBlock, Gossip::BeaconBlock(b)) => self.on_beacon_block(now, *b, Some(from), out),
            (Topic::BeaconTx, Gossip::Tx(t)) => self.on_tx(now, *t),
            (Topic::Commit, Gossip::ZoneCommit(zc, _cp)) => self.on_zone_commit(*zc),
            (Topic::Commit, Gossip::ProofCommit(pc)) => self.on_proof_commit(*pc),
            (Topic::ZoneBlock(z), Gossip::ZoneBlock(b)) if b.header().zone == z => {
                self.on_zone_block(now, Arc::new(*b), Some(from), out)
            }
            // Shares travel on the zone's proof topic only; consumers never used them here.
            (Topic::ZoneOut(_), Gossip::ProofShare(_)) => Validation::Ignore,
            (Topic::ZoneOut(z), Gossip::Output(b)) if b.producer.header.zone == z => self.on_output(*b),
            (Topic::ZoneVote(z), Gossip::Vote(v)) if v.vote.zone == z => {
                if !v.verify_sig() {
                    return Some(Validation::Reject);
                }
                self.vote_pool.entry(z).or_default().insert((v.vote.proposal_id, v.vote.voter), *v);
                Validation::Accept
            }
            _ => Validation::Reject,
        })
    }

    /// A share check finished: store or drop the share, then release its gossip validation
    /// (a bad share is rejected and not forwarded).
    fn on_verify_done(&mut self, id: u64, ok: bool, out: &mut Vec<Action>) {
        let Some(c) = self.checks.remove(&id) else { return };
        self.stats.shares_checked += 1;
        self.stats.shares_bad += u64::from(!ok);
        let result = match self.engines.get_mut(&c.zone).map(|e| e.share_checked(c.share, ok)) {
            Some(crate::zone::ShareVerdict::Stored) => Validation::Accept,
            Some(crate::zone::ShareVerdict::Bad) => Validation::Reject,
            _ => {
                if ok {
                    Validation::Ignore
                } else {
                    Validation::Reject
                }
            }
        };
        out.push(Action::Validate { msg_id: c.msg_id, from: c.from, result });
    }

    fn on_tx(&mut self, now: u64, t: SignedTx) -> Validation {
        let signer = t.tx.signer(&self.ctx.genesis.faucet);
        if !self.ctx.verify(&signer, &t.tx.address(), &t.sig) {
            return Validation::Reject;
        }
        if matches!(t.tx, Tx::ProposeZone(_)) {
            // A refused proposal stays refused: check it now, never pool it.
            let head = self.chain.head();
            let e_next = head.slot.map(|s| s + 1).unwrap_or(0).max(self.e_now(now).unwrap_or(0));
            let body = BeaconBody { txs: vec![t.clone()], ..Default::default() };
            let st = self.head_state().clone();
            if st.apply_body(&self.ctx, &self.chain.view(), e_next, st.seed, &body).is_err() {
                return Validation::Reject;
            }
        }
        let e = self.e_now(now).unwrap_or(0);
        if self.tx_pool.insert(t.tx.address(), (e, t)).is_some() {
            return Validation::Ignore;
        }
        Validation::Accept
    }

    fn on_zone_commit(&mut self, zc: ZoneCommitEnvelope) -> Validation {
        let c = &zc.commitment;
        if !self.ctx.verify(&c.signer, &zc.address(), &zc.sig) {
            return Validation::Reject;
        }
        let key = (c.zone, c.beacon_slot);
        if self.zc_pool.contains_key(&key) {
            return Validation::Ignore;
        }
        self.zc_pool.insert(key, zc);
        // A proof commitment that arrived first is checkable now.
        if self.pc_pool.contains_key(&key) && !self.pc_trusted.contains(&key) {
            self.check_pc_candidates();
        }
        Validation::Accept
    }

    /// A received proof commitment. It is checked like the beacon chain will check it as soon
    /// as its zone commitment is on chain: one that fails is never pooled, one that passes
    /// replaces an unchecked candidate. Before that it is only a candidate, and a node's
    /// own build replaces it (see `zone_duties`).
    fn on_proof_commit(&mut self, pc: ProofCommitEnvelope) -> Validation {
        if !self.ctx.verify(&pc.pc.signer, &pc.pc.address(), &pc.sig) {
            return Validation::Reject;
        }
        let key = (pc.pc.zone, pc.pc.beacon_slot);
        // INV-STENCIL-AGG-4: an aggregate for a proven commitment (checked before pooling).
        let e_next = self.chain.head().slot.map_or(0, |s| s + 1);
        if self.head_state().awaits_aggregate(&self.ctx, key.0, key.1, e_next) {
            if self.agg_pool.contains_key(&key) {
                return Validation::Ignore;
            }
            let view = self.chain.view();
            return match self.head_state().check_proof_commitment(&self.ctx, &view, e_next, &pc) {
                Ok(_) => {
                    self.agg_pool.insert(key, pc);
                    Validation::Accept
                }
                Err(e) => {
                    tracing::debug!(zone = key.0, ce = key.1, "aggregate rejected: {e}");
                    Validation::Ignore
                }
            };
        }
        if self.pc_trusted.contains(&key) {
            return Validation::Ignore;
        }
        if !self.chain.head_state().can_act_for(key.0, &pc.pc.signer) {
            // The beacon chain refuses proof commitments from non-members.
            return Validation::Ignore;
        }
        match self.check_pc(&pc) {
            // Not relayed. (Not `Reject`: a peer on another fork may hold a different
            // commitment for this key.)
            Some(false) => return Validation::Ignore,
            Some(true) => {
                self.pc_pool.insert(key, pc);
                self.pc_trusted.insert(key);
                self.pc_alts.remove(&key);
                return Validation::Accept;
            }
            None => {}
        }
        match self.pc_pool.get(&key) {
            None => {
                self.pc_pool.insert(key, pc);
                Validation::Accept
            }
            Some(p) if p.pc.signer == pc.pc.signer => Validation::Ignore,
            Some(_) => {
                // Keep it (and relay it): the pooled candidate may be junk.
                let alts = self.pc_alts.entry(key).or_default();
                if alts.len() >= MAX_PC_ALTS || alts.iter().any(|a| a.pc.signer == pc.pc.signer) {
                    return Validation::Ignore;
                }
                alts.push(pc);
                Validation::Accept
            }
        }
    }

    /// Checks a proof commitment as the next beacon block would: against the head state, or,
    /// while its zone commitment is still pooled, against the head with the zone's pending
    /// zone commitments applied (what the committer built on). `None`: not checkable yet.
    fn check_pc(&self, pc: &ProofCommitEnvelope) -> Option<bool> {
        let (z, ce) = (pc.pc.zone, pc.pc.beacon_slot);
        let head = self.chain.head_state();
        let view = self.chain.view();
        let e_next = self.chain.head().slot.map_or(0, |s| s + 1);
        if head.awaits_proof(z, ce) {
            let r = head.check_proof_commitment(&self.ctx, &view, e_next, pc);
            if let Err(e) = &r {
                tracing::debug!(zone = z, ce, "proof commitment check failed: {e}");
            }
            return Some(r.is_ok());
        }
        if !self.zc_pool.contains_key(&(z, ce)) {
            return None;
        }
        // Any proof lag: with L = 0 the zone commitment is optimistic only inside the block
        // that also carries its proofs, which is what this projection models.
        let pending: Vec<&ZoneCommitEnvelope> =
            self.zc_pool.iter().filter(|((zz, e), _)| *zz == z && *e <= ce).map(|(_, v)| v).collect();
        let e_next = self.chain.head().slot.map(|s| s + 1).unwrap_or(0).max(ce + 1);
        let projected = head.with_zone_commitments(&self.ctx, &view, e_next, &pending);
        if !projected.awaits_proof(z, ce) {
            return None;
        }
        Some(projected.check_proof_commitment(&self.ctx, &view, e_next, pc).is_ok())
    }

    /// Checks the pooled candidates that are checkable now: trusted if they pass, evicted
    /// if they fail (the next candidate takes the slot; members build their own).
    fn check_pc_candidates(&mut self) {
        loop {
            let mut bad = Vec::new();
            let mut good = Vec::new();
            for (k, pc) in &self.pc_pool {
                if self.pc_trusted.contains(k) {
                    continue;
                }
                match self.check_pc(pc) {
                    Some(true) => good.push(*k),
                    Some(false) => {
                        tracing::debug!(zone = k.0, ce = k.1, "evicting proof commitment");
                        bad.push(*k);
                    }
                    None => {}
                }
            }
            for k in &good {
                self.pc_alts.remove(k);
            }
            self.pc_trusted.extend(good);
            if bad.is_empty() {
                return;
            }
            // Evicting promotes the next candidate, which is checked in the next round.
            for k in bad {
                self.evict_pc(k);
            }
        }
    }

    /// Drops a pooled proof commitment that failed a check, so a valid one can take its
    /// place (this node's zone engine may build and send its own again).
    fn evict_pc(&mut self, k: (ZoneId, u64)) {
        self.pc_pool.remove(&k);
        self.pc_trusted.remove(&k);
        if let Some(eng) = self.engines.get_mut(&k.0) {
            eng.sent_proof.remove(&k.1);
        }
        if let Some(alts) = self.pc_alts.get_mut(&k) {
            if !alts.is_empty() {
                self.pc_pool.insert(k, alts.remove(0));
            }
            if alts.is_empty() {
                self.pc_alts.remove(&k);
            }
        }
    }

    fn on_output(&mut self, b: OutputBundle) -> Validation {
        let h = &b.producer.header;
        let head = self.head_state().clone();
        if crate::beacon::state::check_producer(&self.ctx, &self.chain.view(), &head, &b.producer).is_err() {
            return Validation::Ignore;
        }
        for (i, p) in b.ports.iter().enumerate() {
            if !p.proof.verify(&h.outputs_root, &bmt::file_address(&p.payload).0, i) {
                return Validation::Reject;
            }
        }
        if exec::inputs_commitment(&b.inputs) != h.inputs_commitment {
            return Validation::Reject;
        }
        if let Some(e) = self.engines.get_mut(&h.zone)
            && let Some(prev) = e.note_header(&b.producer)
        {
            let body = FaultBody::Equivocation { a: prev, b: b.producer.clone() };
            self.pending_faults.push(body);
        }
        if self.inputs.insert(b) { Validation::Accept } else { Validation::Ignore }
    }
}
