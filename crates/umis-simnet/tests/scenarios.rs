//! Every SimNet scenario on one seed (the full sweep is
//! `cargo run --release -p umis-simnet -- --seeds 100 --scenario all`).

use umis_simnet::scenarios::{self, Scenario};

fn ok(name: &str, slots: u64) {
    let s: Scenario = name.parse().unwrap();
    let o = scenarios::run(s, 1, slots);
    assert!(o.report.ok(), "{name}: {:?}", o.report.violations);
}

#[test]
fn basic() {
    ok("basic", 40);
}
#[test]
fn churn() {
    ok("churn", 60);
}
#[test]
fn partition() {
    ok("partition", 60);
}
#[test]
fn adversary() {
    ok("adversary", 40);
}
#[test]
fn faults() {
    ok("faults", 60);
}
#[test]
fn zone_create() {
    ok("zone-create", 50);
}
#[test]
fn zone_reject() {
    ok("zone-reject", 40);
}
#[test]
fn zone_expire() {
    ok("zone-expire", 40);
}
#[test]
fn zone_layers() {
    ok("zone-layers", 50);
}
#[test]
fn zone_sparse() {
    ok("zone-sparse", 50);
}

#[test]
fn junk_proofs() {
    ok("junk-proofs", 30);
}

#[test]
fn junk_proofs_l0() {
    ok("junk-proofs-l0", 30);
}

#[test]
fn same_seed_same_trace() {
    let a = scenarios::run(Scenario::Basic, 7, 15);
    let b = scenarios::run(Scenario::Basic, 7, 15);
    assert_eq!(a.trace, b.trace);
    let c = scenarios::run(Scenario::Basic, 8, 15);
    assert_ne!(a.trace, c.trace);
}

// Real Plonky3 proofs (test FRI preset). Each scenario proves every advancing slot, so they
// are the slowest here; `slots` is the minimum each scenario clamps to.
#[test]
fn stark() {
    ok("stark", 20);
}

/// B8: shares are checked off the event loop; corrupted ones are rejected, never trusted.
#[test]
fn stark_bad_shares() {
    ok("stark-bad-shares", 20);
}

/// INV-STENCIL-AGG-4: a separate aggregator role (genesis `agg_lag`); junk and replayed
/// "upgrades" are rejected. Recursive aggregation, so release only.
#[test]
#[cfg_attr(debug_assertions, ignore = "release only")]
fn stencil_agg_deferred() {
    ok("stencil-agg-deferred", 20);
    ok("stencil-agg-deferred-junk", 20);
    ok("stencil-agg-checkpoints", 20);
}

#[test]
fn life_stark_keccak() {
    ok("life-stark-keccak", 20);
}

#[test]
fn life_stark_junk() {
    ok("life-stark-junk", 20);
}

#[test]
fn life_stark_l0() {
    ok("life-stark-l0", 20);
}

// Recursive aggregation (koalabear-agg-test): about 100 s each in release, far longer in
// debug, so release only (`cargo test --release -p umis-simnet`).
#[test]
#[cfg_attr(debug_assertions, ignore = "release only")]
fn life_agg() {
    ok("life-agg", 20);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release only")]
fn life_agg_junk() {
    ok("life-agg-junk", 20);
}

// The generic local-rule task (task-stencil).
#[test]
fn stencil_life() {
    ok("stencil-life", 30);
}

#[test]
fn stencil_lbm() {
    ok("stencil-lbm", 30);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release only")]
fn stencil_heat() {
    ok("stencil-heat", 30);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release only")]
fn stencil_life_stark() {
    ok("stencil-life-stark", 20);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release only")]
fn stencil_lbm_stark() {
    ok("stencil-lbm-stark", 20);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release only")]
fn stencil_lbm_junk() {
    ok("stencil-lbm-junk", 20);
}

// Stencil commitments aggregated recursively (S4, koalabear-agg-test).
#[test]
#[cfg_attr(debug_assertions, ignore = "release only")]
fn stencil_agg() {
    ok("stencil-agg", 20);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release only")]
fn stencil_agg_lbm() {
    ok("stencil-agg-lbm", 20);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release only")]
fn stencil_agg_junk() {
    ok("stencil-agg-junk", 20);
}

// Gray–Scott (toy 4).
#[test]
fn stencil_gs() {
    ok("stencil-gs", 30);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release only")]
fn stencil_gs_stark() {
    ok("stencil-gs-stark", 20);
}

// Shallow water (toy 5).
#[test]
fn stencil_sw() {
    ok("stencil-sw", 30);
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release only")]
fn stencil_sw_stark() {
    ok("stencil-sw-stark", 20);
}

/// Full nodes mint every zone (no members): a node often mints a zone and its neighbour, and
/// gossip never returns to its sender. Before minters kept their own output bundles, the next
/// block consumed a stale neighbour input and held: zones advanced about every other slot.
/// Now an honest lockstep world advances every zone slot (mutation-checked: without
/// `self.inputs.insert(bundle)` in `Node::mint` the ratio is ~0.5).
#[test]
fn full_node_minters_advance_every_slot() {
    let mut cfg = umis_simnet::SimConfig::stencil(1, "lbm");
    cfg.region = Some([3, 2]);
    cfg.members_per_zone = 0;
    cfg.full_nodes = 4;
    cfg.slot_ticks = vec![4];
    let mut sim = umis_simnet::Sim::new(cfg);
    sim.run_to_slot(10);
    let a = sim.node(0);
    let st = a.chain.head_state();
    let e = sim.ctx.grid.beacon_slot_at(sim.net.now).unwrap_or(0);
    let (_, anchor) = a.chain.anchor(e).expect("anchor");
    for (z, zone) in st.zones.iter() {
        let p: task_stencil::StencilParams = borsh::from_slice(&zone.params).expect("params");
        let tip = a.engines[z].best_tip(&anchor, &a.chain).expect("tip");
        let s = task_stencil::decode_state(&p, tip.state.as_ref().expect("state")).expect("state");
        let slots = tip.end;
        assert!(
            s.generation + 3 >= slots,
            "zone {z}: generation {} after {slots} slots (holds on stale own outputs)",
            s.generation
        );
    }
}
