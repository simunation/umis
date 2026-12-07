//! Throughput probe for the lab: `REGION=6,4 N=32 MEMBERS=2 CONFIG=koalabear-test THREADS=8 SLOTS=6
//! cargo run --release -p umis-simnet --example lab_probe`.
use std::sync::Arc;
use std::time::Instant;
use umis_simnet::{Sim, SimConfig};

fn env<T: std::str::FromStr>(k: &str, d: T) -> T {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}

fn rss_mb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS"))
                .map(|l| l.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap() / 1024)
        })
        .unwrap_or(0)
}

fn main() {
    let region: Vec<i32> = env::<String>("REGION", "6,4".into()).split(',').map(|x| x.parse().unwrap()).collect();
    let mut cfg = SimConfig::stencil(1, "lbm");
    cfg.region = Some([region[0], region[1]]);
    cfg.n_loc = env("N", 32);
    cfg.members_per_zone = env("MEMBERS", 2);
    cfg.full_nodes = env("FULL", 3);
    cfg.slot_ticks = vec![env("TICKS", 4)];
    cfg.proof_lag = env("LAG", 2);
    let conf: String = env("CONFIG", "koalabear-test".into());
    if conf != "mock" {
        cfg.proof_backend = task_water3d::air::BACKEND_ID.into();
        cfg.stark_config = Some(conf);
    }
    let threads = env("THREADS", 8);
    let mut sim = Sim::new(cfg);
    if env("KEEP", 1) == 0 {
        for i in 0..sim.net.nodes.len() {
            sim.net.nodes[i].node.cfg.keep_blocks = false;
            sim.net.nodes[i].node.cfg.body_keep_slots = Some(env("BODY", 1));
        }
    }
    sim.net.workers = Some(Arc::new(rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap()));
    sim.net.prove_delay_ms = env("DELAY", 500);
    let slots: u64 = env("SLOTS", 6);
    for e in 1..=slots {
        let t = Instant::now();
        sim.run_to_slot(e);
        let st = sim.node(0).chain.head_state();
        let proven = st.commits.values().flatten().filter(|c| c.proven_at > 0).count();
        println!(
            "slot {e}: {:.2?} rss {} MB head {:?} fin {:?} proven {proven} rollbacks {}",
            t.elapsed(),
            rss_mb(),
            sim.node(0).chain.head().slot,
            sim.node(0).chain.finalized().slot,
            st.rollback_log.len()
        );
    }
    let mut c: Vec<_> = sim.net.cost.iter().collect();
    c.sort_by_key(|x| std::cmp::Reverse(x.1.1));
    for (k, (n, d)) in c.iter().take(8) {
        println!("{k}: {n} events {d:.2?}");
    }
}
