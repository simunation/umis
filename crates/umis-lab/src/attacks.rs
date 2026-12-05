//! Attacks, faults and scenario playlists, and the attack ledger (what was injected, what the
//! network did about it).

use crate::engine::{Engine, LabEvent, OBSERVER, ZoneFrame};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use umis_protocol::{Adversary, TamperFn, Topic, ranks};
use umis_simnet::net::DelayRule;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Attack {
    pub kind: String,
    #[serde(default)]
    pub zone: Option<u32>,
    #[serde(default)]
    pub node: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    Attack(Attack),
}

#[derive(Debug, Clone, Serialize)]
pub struct AttackInfo {
    pub kind: &'static str,
    pub title: &'static str,
    /// `zone`, `node` or `none`.
    pub target: &'static str,
    pub group: &'static str,
    pub what: &'static str,
    pub expect: &'static str,
}

pub fn catalogue() -> Vec<AttackInfo> {
    vec![
        AttackInfo {
            kind: "fake_vortex",
            title: "Fake physics",
            target: "zone",
            group: "forgery",
            what: "The prover that mints the zone's next block paints a strong vortex into the board and re-derives every root, summary and border output from it: a perfectly consistent lie.",
            expect: "Its own prover cannot produce a STARK for a board the rule did not compute; other provers re-execute, reject the block and report the fault; the beacon rolls the zone back and slashes the minter. The world never finalizes the fake vortex.",
        },
        AttackInfo {
            kind: "corrupt_root",
            title: "Garbled state root",
            target: "zone",
            group: "forgery",
            what: "The next minter claims a state root that no execution produces.",
            expect: "Re-execution mismatch → fault evidence → rollback and slash.",
        },
        AttackInfo {
            kind: "forge_input",
            title: "Non-causal input",
            target: "zone",
            group: "forgery",
            what: "The next minter records a neighbour input from a slot that has not happened yet.",
            expect: "Validators reject the InputRef (causality check) and the block is a provable fault.",
        },
        AttackInfo {
            kind: "equivocate",
            title: "Equivocation",
            target: "zone",
            group: "forgery",
            what: "The next minter signs two different blocks for the same zone slot.",
            expect: "Both headers are evidence of double-signing: the minter is slashed; the zone continues on one branch.",
        },
        AttackInfo {
            kind: "withhold",
            title: "Withhold proofs",
            target: "zone",
            group: "liveness",
            what: "Every prover refuses to prove the zone's commitments for L + 2 beacon slots.",
            expect: "The commitment stays optimistic; after the proof lag L it is rolled back (MissingProof) and recomputed — optimism never becomes finality without a proof.",
        },
        AttackInfo {
            kind: "junk_proofs",
            title: "Junk proof flood",
            target: "node",
            group: "spam",
            what: "A prover races every commitment with junk proof commitments and junk shares.",
            expect: "Every junk proof fails verification and never holds a pool slot: no rollback, honest proofs win.",
        },
        AttackInfo {
            kind: "corrupt_shares",
            title: "Corrupted proof shares",
            target: "node",
            group: "spam",
            what: "A prover gossips its proof shares with one byte flipped.",
            expect: "Receivers verify shares off the event loop and drop them; nobody trusts a bad share.",
        },
        AttackInfo {
            kind: "slow_link",
            title: "Slow prover link",
            target: "node",
            group: "network",
            what: "A prover's commitments and proofs reach the others two beacon slots late (for 32 generations).",
            expect: "Fallback provers and minters take over; at worst a late commitment is rolled back.",
        },
        AttackInfo {
            kind: "crash",
            title: "Crash prover",
            target: "node",
            group: "network",
            what: "Take a prover offline.",
            expect: "Its zone slots fall to fallback minters and provers; with too few provers proofs lag and commitments roll back.",
        },
        AttackInfo {
            kind: "restore",
            title: "Restore prover",
            target: "node",
            group: "network",
            what: "Bring a crashed prover back.",
            expect: "It reconnects and catches up from its peers.",
        },
        AttackInfo {
            kind: "partition",
            title: "Network split",
            target: "none",
            group: "network",
            what: "Split the provers into two halves that cannot hear each other (the observer stays with the first half).",
            expect: "Each side sees half the stake; beacon finality stalls and zones may fork until the split heals.",
        },
        AttackInfo {
            kind: "heal",
            title: "Heal split",
            target: "none",
            group: "network",
            what: "Reconnect everyone.",
            expect: "Fork choice converges on one chain; orphaned work is recomputed.",
        },
    ]
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenarioInfo {
    pub name: &'static str,
    pub title: &'static str,
    pub what: &'static str,
}

pub fn scenarios() -> Vec<ScenarioInfo> {
    vec![
        ScenarioInfo {
            name: "tour",
            title: "Guided tour",
            what: "Fake physics in the middle of the jet, then withheld proofs, a junk flood, a prover crash and an equivocation, 12–16 generations apart.",
        },
        ScenarioInfo {
            name: "forgeries",
            title: "Forgery gauntlet",
            what: "Fake physics, garbled root, non-causal input and equivocation in four different zones.",
        },
        ScenarioInfo {
            name: "outage",
            title: "Prover outage",
            what: "Crash half the provers for 24 generations, then restore them.",
        },
        ScenarioInfo {
            name: "split",
            title: "Network split",
            what: "Partition the network for 16 generations, then heal it.",
        },
        ScenarioInfo {
            name: "spam",
            title: "Spam storm",
            what: "Two provers flood junk proofs and corrupted shares while a third goes slow.",
        },
    ]
}

/// One entry of the attack ledger.
#[derive(Debug, Clone, Serialize)]
pub struct AttackState {
    pub id: usize,
    pub step: u64,
    pub kind: String,
    pub title: String,
    pub zone: Option<u32>,
    pub node: Option<usize>,
    /// The zone slot it targets (forgeries, withholding), once armed.
    pub slot: Option<u64>,
    /// The withheld commitment's beacon slot.
    pub commit: Option<u64>,
    /// `armed` (waiting for the target to mint), `active`, `detected`, `recovered`, `absorbed`, `done`, `failed`.
    pub status: String,
    pub expect: String,
    /// `(generation, note)`.
    pub notes: Vec<(u64, String)>,
}

pub fn describe(a: &Adversary) -> Vec<String> {
    let mut v = Vec::new();
    if let Some((z, j)) = a.tamper_at {
        v.push(format!("fake physics z{z}@{j}"));
    }
    if let Some((z, j)) = a.corrupt_at {
        v.push(format!("garbled root z{z}@{j}"));
    }
    if let Some((z, j)) = a.forge_input_at {
        v.push(format!("forged input z{z}@{j}"));
    }
    if let Some((z, j)) = a.equivocate_at {
        v.push(format!("equivocates z{z}@{j}"));
    }
    if let Some((z, e)) = a.withhold_proofs {
        v.push(format!("withholds z{z} commit {e}"));
    }
    if let Some((z, f, t)) = a.withhold_range {
        v.push(format!("withholds z{z} commits {f}–{t}"));
    }
    if a.junk_proofs {
        v.push("junk proofs".into());
    }
    if a.corrupt_shares {
        v.push("corrupt shares".into());
    }
    v
}

fn info(kind: &str) -> Option<AttackInfo> {
    catalogue().into_iter().find(|a| a.kind == kind)
}

pub fn check(e: &Engine, c: &Cmd) -> Result<(), String> {
    let Cmd::Attack(a) = c;
    let i = info(&a.kind).ok_or_else(|| format!("unknown attack {}", a.kind))?;
    if e.step < WARMUP && i.group == "forgery" {
        return Err(format!("the network is still starting (forgeries from generation {WARMUP})"));
    }
    match i.target {
        "zone" => {
            let z = a.zone.ok_or("pick a zone")?;
            if z as usize >= e.zones() {
                return Err(format!("no zone {z}"));
            }
        }
        "node" => {
            let n = a.node.ok_or("pick a prover")?;
            if n >= e.nodes() {
                return Err(format!("no prover {n}"));
            }
            if n == OBSERVER && a.kind != "restore" {
                return Err("p0 is the observer the dashboard reads; pick another prover".into());
            }
        }
        _ => {}
    }
    Ok(())
}

/// The next slot of zone `z` (beyond its tip) whose anchor is known and whose rank-0 minter is an
/// online prover other than the observer.
fn pick(e: &Engine, z: u32) -> Option<(u64, usize)> {
    let sim = e.sim();
    let n = sim.node(OBSERVER);
    let zone = n.chain.head_state().zones.get(&z)?.clone();
    let t = sim.ctx.timing(zone.slot_ticks);
    let head = n.chain.head().slot.unwrap_or(0);
    let tip = n.engines.get(&z).map(|eng| eng.entries.values().map(|x| x.end).max().unwrap_or(0)).unwrap_or(0);
    for eb in head + 1..=head + sim.ctx.p.anchor_depth {
        let (j0, j1) = (t.first_slot_at_or_after(eb), t.first_slot_at_or_after(eb + 1));
        for j in j0..j1.max(j0 + 1) {
            if j <= tip {
                continue;
            }
            let Some((_, a)) = n.chain.anchor(t.beacon_slot_of(j)) else { continue };
            let list = ranks::zone_ranks(&a, z, j);
            let Some(who) = list.first() else { continue };
            let Some(i) = sim.index_of(who) else { continue };
            // the minter must be in sync with the zone (its own tip at most one slot behind)
            let synced = sim
                .node(i)
                .engines
                .get(&z)
                .is_some_and(|eng| eng.entries.values().map(|x| x.end).max().unwrap_or(0) + 1 >= tip);
            if i != OBSERVER && sim.net.nodes[i].online && synced {
                return Some((j, i));
            }
        }
    }
    None
}

fn arm(e: &mut Engine, st: &mut AttackState) -> bool {
    let Some(z) = st.zone else { return false };
    let Some((j, i)) = pick(e, z) else { return false };
    let adv = &mut e.sim_mut().net.nodes[i].node.cfg.adversary;
    match st.kind.as_str() {
        "fake_vortex" => {
            adv.tamper_at = Some((z, j));
            let p = e.params(z).clone();
            let n = p.n() as i64;
            // a vortex off-centre, so it straddles the jet when the zone is on it
            adv_set_tamper(
                e,
                i,
                TamperFn(Arc::new(move |s: &[u8]| {
                    task_stencil::lab::paint(&p, s, n / 2 + n / 8, n / 2 - n / 8, (n / 4).max(3))
                })),
            );
        }
        "corrupt_root" => adv.corrupt_at = Some((z, j)),
        "forge_input" => adv.forge_input_at = Some((z, j)),
        "equivocate" => adv.equivocate_at = Some((z, j)),
        _ => return false,
    }
    st.node = Some(i);
    st.slot = Some(j);
    st.status = "active".into();
    let g = e.now_gen();
    st.notes.push((g, format!("armed: p{i} mints zone {z} slot {j}")));
    true
}

fn adv_set_tamper(e: &mut Engine, i: usize, f: TamperFn) {
    e.sim_mut().net.nodes[i].node.cfg.adversary.tamper = Some(f);
}

/// Applies a command (logged by the caller) and returns its ledger entry.
pub fn apply(e: &mut Engine, c: Cmd) -> AttackState {
    let Cmd::Attack(a) = c;
    let i = info(&a.kind).expect("checked");
    let id = e.attacks_mut().len();
    let mut st = AttackState {
        id,
        step: e.step,
        kind: a.kind.clone(),
        title: i.title.into(),
        zone: a.zone,
        node: a.node,
        slot: None,
        commit: None,
        status: "active".into(),
        expect: i.expect.into(),
        notes: Vec::new(),
    };
    let g = e.now_gen();
    match a.kind.as_str() {
        "fake_vortex" | "corrupt_root" | "forge_input" | "equivocate" => {
            st.status = "armed".into();
            arm(e, &mut st);
        }
        "withhold" => {
            let z = a.zone.expect("checked");
            let sim = e.sim();
            let n = sim.node(OBSERVER);
            let zone = n.chain.head_state().zones.get(&z).cloned();
            if let Some(zone) = zone {
                let t = sim.ctx.timing(zone.slot_ticks);
                let head = n.chain.head().slot.unwrap_or(0);
                // a commitment not made yet (three beacon slots ahead, as SimNet `faults`)
                let ce = head + 3;
                // the last zone slot the withheld commitment covers
                let j = t.j_star(ce).saturating_sub(1);
                let last = ce + e.sim().ctx.p.proof_lag + 1;
                for k in 0..e.nodes() {
                    e.sim_mut().net.nodes[k].node.cfg.adversary.withhold_range = Some((z, ce, last));
                }
                st.slot = Some(j);
                st.commit = Some(ce);
                st.notes.push((
                    g,
                    format!("every prover withholds zone {z}'s proofs for commitments at beacon slots {ce}–{last}"),
                ));
            } else {
                st.status = "failed".into();
            }
        }
        "junk_proofs" => {
            let n = a.node.expect("checked");
            e.sim_mut().net.nodes[n].node.cfg.adversary.junk_proofs = true;
            st.notes.push((g, format!("p{n} floods junk proofs")));
        }
        "corrupt_shares" => {
            let n = a.node.expect("checked");
            e.sim_mut().net.nodes[n].node.cfg.adversary.corrupt_shares = true;
            st.notes.push((g, format!("p{n} corrupts its shares")));
        }
        "slow_link" => {
            let n = a.node.expect("checked");
            let sim = e.sim_mut();
            let me = sim.net.nodes[n].node.me;
            let beacon_ms = sim.ctx.p.beacon_slot_ticks * sim.ctx.p.tick_ms;
            let until = sim.net.now + 32 * 4 * sim.ctx.p.tick_ms;
            let zones: Vec<u32> = sim.node(OBSERVER).chain.head_state().zones.keys().copied().collect();
            let mut topics = vec![Topic::Commit];
            for z in zones {
                topics.push(Topic::ZoneBlock(z));
                topics.push(Topic::ZoneOut(z));
                topics.push(Topic::ZoneProof(z));
            }
            for topic in topics {
                sim.net.delays.push(DelayRule { from: me, topic, extra_ms: 2 * beacon_ms, until_ms: until });
            }
            st.notes.push((g, format!("p{n}'s messages arrive two beacon slots late")));
        }
        "crash" => {
            let n = a.node.expect("checked");
            e.sim_mut().net.set_online(n, false);
            st.notes.push((g, format!("p{n} is offline")));
        }
        "restore" => {
            let n = a.node.expect("checked");
            e.sim_mut().net.set_online(n, true);
            for c in
                e.attacks_mut().iter_mut().filter(|c| c.kind == "crash" && c.node == Some(n) && c.status == "active")
            {
                c.status = "done".into();
                c.notes.push((g, format!("p{n} restored")));
            }
            st.status = "done".into();
            st.notes.push((g, format!("p{n} is back online")));
        }
        "partition" => {
            let total = e.nodes();
            let groups: std::collections::BTreeMap<usize, u32> =
                (0..total).map(|k| (k, if k < total.div_ceil(2) { 0 } else { 1 })).collect();
            e.sim_mut().net.partition(&groups);
            st.notes.push((g, format!("split: p0–p{} | p{}–p{}", total.div_ceil(2) - 1, total.div_ceil(2), total - 1)));
        }
        "heal" => {
            let total = e.nodes();
            let groups: std::collections::BTreeMap<usize, u32> = (0..total).map(|k| (k, 0)).collect();
            e.sim_mut().net.partition(&groups);
            for c in e.attacks_mut().iter_mut().filter(|c| c.kind == "partition" && c.status == "active") {
                c.status = "done".into();
                c.notes.push((g, "healed".into()));
            }
            st.status = "done".into();
            st.notes.push((g, "the network is whole again".into()));
        }
        _ => st.status = "failed".into(),
    }
    st
}

fn disarm(e: &mut Engine, st: &AttackState) {
    let (Some(i), Some(z)) = (st.node, st.zone) else { return };
    let adv = &mut e.sim_mut().net.nodes[i].node.cfg.adversary;
    let mine = |x: Option<(u32, u64)>| x.is_some_and(|(tz, _)| tz == z);
    if mine(adv.tamper_at) {
        adv.tamper_at = None;
    }
    if mine(adv.corrupt_at) {
        adv.corrupt_at = None;
    }
    if mine(adv.forge_input_at) {
        adv.forge_input_at = None;
    }
    if mine(adv.equivocate_at) {
        adv.equivocate_at = None;
    }
}

/// Zone slots before forgeries can be armed (every prover in sync).
pub const WARMUP: u64 = 8;

const FORGERIES: [&str; 4] = ["fake_vortex", "corrupt_root", "forge_input", "equivocate"];

/// Arms forgeries still waiting for their target to mint, and retargets those whose minter did
/// not mint the slot (another prover's fallback block took it).
pub fn retry_armed(e: &mut Engine) {
    let mut list = std::mem::take(e.attacks_mut());
    for st in list.iter_mut().filter(|s| s.status == "active" && FORGERIES.contains(&s.kind.as_str())) {
        let (Some(z), Some(j), Some(i)) = (st.zone, st.slot, st.node) else { continue };
        let fired = match st.kind.as_str() {
            "fake_vortex" => e.sim().node(i).cfg.adversary.tamper_at.is_none(),
            _ => false,
        };
        let tip = e
            .sim()
            .node(OBSERVER)
            .engines
            .get(&z)
            .map(|eng| eng.entries.values().map(|x| x.end).max().unwrap_or(0))
            .unwrap_or(0);
        if !fired && tip > j + 3 && st.notes.len() < 8 {
            disarm(e, st);
            st.status = "armed".into();
            let g = e.now_gen();
            st.notes.push((g, format!("p{i} did not get to mint slot {j}; retargeting")));
        }
    }
    for st in list.iter_mut().filter(|s| s.status == "armed") {
        if !arm(e, st) && e.step > st.step + 24 {
            st.status = "failed".into();
            st.notes.push((e.now_gen(), "no slot to arm in 24 generations".into()));
        }
    }
    let new = std::mem::take(e.attacks_mut());
    list.extend(new);
    *e.attacks_mut() = list;
}

/// Follows each ledger entry from the frame's zones and events.
pub fn update_states(e: &mut Engine, zones: &[ZoneFrame], events: &[LabEvent], _frame: usize) {
    let g = e.now_gen();
    let mut list = std::mem::take(e.attacks_mut());
    for st in list.iter_mut() {
        if matches!(st.status.as_str(), "done" | "failed" | "recovered" | "absorbed") {
            continue;
        }
        let related = |ev: &&LabEvent| {
            (st.zone.is_some() && ev.zone == st.zone)
                || (st.node.is_some() && ev.node == st.node && ev.kind != "proven")
        };
        for ev in events.iter().filter(related) {
            if matches!(ev.kind.as_str(), "rollback" | "fault" | "slash" | "proof_failed" | "rejected") {
                st.notes.push((g, ev.text.clone()));
                if st.status == "active" {
                    st.status = "detected".into();
                }
            }
        }
        let age = e.step.saturating_sub(st.step);
        let head = e.sim().node(OBSERVER).chain.head().slot.unwrap_or(0);
        let lag = e.sim().ctx.p.proof_lag;
        if st.kind == "withhold"
            && let (Some(z), Some(ce)) = (st.zone, st.commit)
            && head > ce + 2 * lag + 3
        {
            for k in 0..e.nodes() {
                let a = &mut e.sim_mut().net.nodes[k].node.cfg.adversary;
                if a.withhold_range.is_some_and(|(wz, _, _)| wz == z) {
                    a.withhold_range = None;
                }
            }
        }
        match st.kind.as_str() {
            "fake_vortex" | "corrupt_root" | "forge_input" | "equivocate" | "withhold" => {
                if let (Some(z), Some(j)) = (st.zone, st.slot) {
                    let zf = &zones[z as usize];
                    if st.status == "detected" && zf.divergence == 0 && zf.proven_to > j + 1 {
                        st.status = "recovered".into();
                        st.notes
                            .push((g, format!("zone {z} is proven past slot {j} and bit-exact with the reference")));
                    } else if st.status == "active" && zf.divergence == 0 && zf.proven_to > j + 1 && age > 8 {
                        st.status = "absorbed".into();
                        st.notes.push((g, format!("zone {z} is proven past slot {j}; the attempt left no trace")));
                    }
                }
            }
            "junk_proofs" | "corrupt_shares" | "slow_link" => {
                if age >= 32 && st.status != "detected" {
                    st.status = "absorbed".into();
                    st.notes.push((g, "32 generations later: no effect on the finalized world".into()));
                }
            }
            "crash" | "partition" if age >= 1 && st.status == "active" && st.notes.len() < 2 => {
                st.notes.push((g, "in effect".into()));
            }
            _ => {}
        }
    }
    let new = std::mem::take(e.attacks_mut());
    list.extend(new);
    *e.attacks_mut() = list;
}

fn central_zones(e: &Engine) -> Vec<u32> {
    // zones ordered by distance from the world's centre line (the jet)
    let meta = e.meta();
    let [w, h] = [meta.config.region[0] as f64, meta.config.region[1] as f64];
    let mut v: Vec<(f64, u32)> = meta
        .zones
        .iter()
        .map(|(z, p)| {
            let (dx, dy) = (p[0] as f64 + 0.5 - w / 2.0, p[1] as f64 + 0.5 - h / 2.0);
            (dx * dx * 0.3 + dy * dy, *z)
        })
        .collect();
    v.sort_by(|a, b| a.0.partial_cmp(&b.0).expect("finite"));
    v.into_iter().map(|x| x.1).collect()
}

pub fn schedule_scenario(e: &mut Engine, name: &str) -> Result<(), String> {
    let zs = central_zones(e);
    let z = |k: usize| zs[k % zs.len()];
    let provers = e.nodes();
    let p = |k: usize| 1 + (k % (provers - 1));
    let at = |o: u64| o;
    let a = |kind: &str, zone: Option<u32>, node: Option<usize>| Cmd::Attack(Attack { kind: kind.into(), zone, node });
    let plan: Vec<(u64, Cmd)> = match name {
        "tour" => vec![
            (at(0), a("fake_vortex", Some(z(0)), None)),
            (at(14), a("withhold", Some(z(3)), None)),
            (at(28), a("junk_proofs", None, Some(p(2)))),
            (at(40), a("crash", None, Some(p(4)))),
            (at(52), a("equivocate", Some(z(1)), None)),
            (at(64), a("restore", None, Some(p(4)))),
        ],
        "forgeries" => vec![
            (at(0), a("fake_vortex", Some(z(0)), None)),
            (at(10), a("corrupt_root", Some(z(2)), None)),
            (at(20), a("forge_input", Some(z(4)), None)),
            (at(30), a("equivocate", Some(z(6)), None)),
        ],
        "outage" => {
            let mut v: Vec<(u64, Cmd)> = (1..=provers / 2).map(|k| (at(0), a("crash", None, Some(k)))).collect();
            v.extend((1..=provers / 2).map(|k| (at(24), a("restore", None, Some(k)))));
            v
        }
        "split" => vec![(at(0), a("partition", None, None)), (at(16), a("heal", None, None))],
        "spam" => vec![
            (at(0), a("junk_proofs", None, Some(p(1)))),
            (at(0), a("corrupt_shares", None, Some(p(2)))),
            (at(4), a("slow_link", None, Some(p(3)))),
        ],
        _ => return Err(format!("unknown scenario {name}")),
    };
    let base = e.step.max(WARMUP);
    for (o, c) in plan {
        e.scheduled.push((base + o, c));
    }
    Ok(())
}
