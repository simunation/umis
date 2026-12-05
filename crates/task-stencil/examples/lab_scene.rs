//! Renders the LBM lab scene (`pattern 2`) natively: `cargo run --release -p task-stencil --example
//! lab_scene -- out_dir [region_x region_y n gens_per_frame frames]`.
use task_stencil::devnet::default_rule;
use task_stencil::{StencilParams, render};
use umis_stencil::Rule;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(a.get(1).cloned().unwrap_or("out/lab".into()));
    let num = |i: usize, d: usize| a.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
    let (rx, ry, n, per, frames) = (num(2, 6), num(3, 4), num(4, 32), num(5, 100), num(6, 8));
    let rule = default_rule("lbm").unwrap();
    let p = StencilParams {
        point: [0, 0, 0],
        rule,
        n: n as u32,
        gens: 1,
        slot_ticks: 4,
        genesis_region: [rx as i32, ry as i32],
        rows_per_trace_row: 2,
        pattern: 2,
    };
    let seed = umis_core::keccak256(b"lab");
    let mut w = (*task_stencil::lab::lab_world(&seed, &p)).clone();
    let r = rule.rule();
    let b = r.boundary();
    std::fs::create_dir_all(&dir).unwrap();
    let t = std::time::Instant::now();
    for f in 0..frames {
        let (iw, ih, px) = render::rgb(&rule, &w, 4);
        render::write_ppm(&dir.join(format!("f{f:03}.ppm")), iw, ih, &px).unwrap();
        println!("frame {f} gen {} {}", f * per, render::summary(&rule, &w));
        for _ in 0..per {
            w = task_stencil::lab::step_world(&r, &w, &b);
        }
    }
    println!("{:.2?}", t.elapsed());
}
