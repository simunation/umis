//! Lab helpers (never used by the proofs): the LBM "lab scene" genesis pattern and the vortex
//! painter the lab's "fake physics" adversary uses.
//!
//! **Pattern 2 (LBM only):** `pattern = 2 | (preroll << 8)`. A horizontal jet through the middle of
//! the genesis world (a sech² profile with a sinuous wave that makes it meander and shed
//! vortices) and two vortex dipoles that travel diagonally into it from opposite corners. The
//! world is then evolved `preroll` generations natively (one boundary ring re-added every
//! generation, exactly as the zones' missing neighbours are filled), so the network starts from a
//! developed flow. The result is a function of the genesis seed and params only; it is
//! computed once per process and cached.

use crate::{RuleId, StencilParams, decode_state, encode_state};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use umis_core::Hash;
use umis_stencil::lbm::{Lbm, U};
use umis_stencil::{Grid, Rule};

/// Largest pre-roll accepted by `validate_params`.
pub const MAX_PREROLL: u32 = 4096;

pub fn is_lab_pattern(p: &StencilParams) -> bool {
    p.pattern & 0xff == 2
}

pub fn preroll(p: &StencilParams) -> u32 {
    p.pattern >> 8
}

/// Velocity of the scene at global cell `(x, y)` in lattice units (before the cap).
fn scene_velocity(w: f64, h: f64, x: f64, y: f64) -> (f64, f64) {
    let u0 = 0.17;
    let yc = h / 2.0;
    // Feature sizes in cells are fixed (the 192×128 scene's): scaling them with the world would
    // raise the Reynolds number at this low viscosity until the explicit scheme goes unstable
    // (378×252 blew up within 50 generations). Bigger worlds get more waves, not bigger ones.
    let delta = (h / 18.0).clamp(2.5, 7.0);
    let s = 1.0 / ((y - yc) / delta).cosh().powi(2);
    let lambda = (w / 4.0).clamp(16.0, 48.0);
    let mut ux = u0 * s;
    let mut uy = 0.12 * u0 * (2.0 * std::f64::consts::PI * x / lambda).sin() * s;
    // Two dipoles (Lamb–Oseen pairs) moving diagonally into the jet.
    let r0 = (h / 26.0).clamp(3.0, 5.0);
    let d = 2.4 * r0;
    for (cx, cy, dir) in [(w * 0.22, h * 0.2, (1.0f64, 1.0f64)), (w * 0.78, h * 0.8, (-1.0, -1.0))] {
        let n = (dir.0 * dir.0 + dir.1 * dir.1).sqrt();
        let (tx, ty) = (dir.0 / n, dir.1 / n);
        // vortices on either side of the travel direction, opposite circulation
        let (nx, ny) = (-ty, tx);
        for (sgn, off) in [(1.0, 0.5 * d), (-1.0, -0.5 * d)] {
            let (vx, vy) = (cx + nx * off, cy + ny * off);
            let (dx, dy) = (x - vx, y - vy);
            let r2 = dx * dx + dy * dy;
            // u_θ = Γ/(2πr)(1 − e^{−r²/r0²}), peak ≈ 0.16 at r ≈ 1.12 r0
            let gamma = 0.16 * 2.0 * std::f64::consts::PI * 1.12 * r0 / 0.638;
            let ut = if r2 < 1e-9 {
                0.0
            } else {
                gamma / (2.0 * std::f64::consts::PI * r2) * (1.0 - (-r2 / (r0 * r0)).exp())
            };
            // anticlockwise for sgn > 0 (y down: the sign flips in screen space, which is fine)
            ux += -sgn * ut * dy;
            uy += sgn * ut * dx;
        }
    }
    let m = (ux * ux + uy * uy).sqrt();
    let cap = 0.3;
    if m > cap {
        ux *= cap / m;
        uy *= cap / m;
    }
    (ux, uy)
}

fn equilibrium_at(ux: f64, uy: f64) -> [u32; 9] {
    let f = U as f64;
    Lbm::equilibrium(U, ((ux * f).round() as i64, (uy * f).round() as i64))
}

/// One generation of `rule` on a whole world whose outside is `boundary`.
pub fn step_world<R: Rule>(rule: &R, world: &Grid, boundary: &[u32]) -> Grid {
    let r = rule.spec().radius;
    let mut ext = Grid::filled(world.w + 2 * r, world.h + 2 * r, boundary);
    for y in 0..world.h {
        for x in 0..world.w {
            ext.cell_mut(x + r, y + r).copy_from_slice(world.cell(x, y));
        }
    }
    ext.evolve(rule, 1)
}

type SceneKey = (Hash, u32, u32, [i32; 2], u32);

fn scenes() -> &'static Mutex<HashMap<SceneKey, Arc<Grid>>> {
    static S: OnceLock<Mutex<HashMap<SceneKey, Arc<Grid>>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// The whole genesis world of the lab scene (after the pre-roll).
pub fn lab_world(seed: &Hash, p: &StencilParams) -> Arc<Grid> {
    let RuleId::Lbm { a, t } = p.rule else { panic!("the lab scene is an LBM pattern") };
    let key = (*seed, p.n, p.pattern, p.genesis_region, (a << 8) | t);
    let m = scenes();
    if let Some(g) = m.lock().expect("scenes").get(&key) {
        return g.clone();
    }
    let n = p.n();
    let (w, h) = (p.genesis_region[0].max(1) as usize * n, p.genesis_region[1].max(1) as usize * n);
    let mut world = Grid::filled(w, h, &Lbm::equilibrium(U, (0, 0)));
    for y in 0..h {
        for x in 0..w {
            let (ux, uy) = scene_velocity(w as f64, h as f64, x as f64 + 0.5, y as f64 + 0.5);
            world.cell_mut(x, y).copy_from_slice(&equilibrium_at(ux, uy));
        }
    }
    let rule = p.rule.rule();
    let boundary = rule.boundary();
    for _ in 0..preroll(p) {
        world = step_world(&rule, &world, &boundary);
    }
    let g = Arc::new(world);
    m.lock().expect("scenes").insert(key, g.clone());
    g
}

/// The zone at `point` cut from [`lab_world`].
pub fn lab_board(seed: &Hash, p: &StencilParams, point: [i32; 3]) -> Grid {
    let world = lab_world(seed, p);
    let n = p.n();
    let (x0, y0) = (point[0].max(0) as usize * n, point[1].max(0) as usize * n);
    let mut g = Grid::filled(n, n, &Lbm::equilibrium(U, (0, 0)));
    for y in 0..n {
        for x in 0..n {
            if x0 + x < world.w && y0 + y < world.h {
                g.cell_mut(x, y).copy_from_slice(world.cell(x0 + x, y0 + y));
            }
        }
    }
    g
}

/// Rewrites a zone state with a painted disc centred at zone cell `(cx, cy)` of radius `r`:
/// LBM gets a strong vortex (peak speed `0.3`), the other rules a disc at their extreme value.
/// The state's header (generation, slots) is kept, so its summary and every root follow the new
/// board: a consistent but false transition, as an adversarial minter would claim it.
pub fn paint(p: &StencilParams, state: &[u8], cx: i64, cy: i64, r: i64) -> Option<Vec<u8>> {
    let mut s = decode_state(p, state)?;
    let n = p.n() as i64;
    for y in 0..n {
        for x in 0..n {
            let (dx, dy) = ((x - cx) as f64, (y - cy) as f64);
            let r2 = dx * dx + dy * dy;
            if r2 > (r * r) as f64 {
                continue;
            }
            let c = s.grid.cell_mut(x as usize, y as usize);
            match p.rule {
                RuleId::Lbm { .. } => {
                    let rr = r as f64 / 2.0;
                    let ut = 0.3 * (r2.sqrt() / rr) * (0.5 * (1.0 - r2 / (rr * rr))).exp();
                    let rad = r2.sqrt().max(1e-9);
                    let (ux, uy) = (-ut * dy / rad, ut * dx / rad);
                    c.copy_from_slice(&equilibrium_at(ux.clamp(-0.45, 0.45), uy.clamp(-0.45, 0.45)));
                }
                RuleId::Life => c[0] = ((x + y) % 2) as u32,
                RuleId::Heat { .. } => c[0] = 65_000,
                _ => {
                    for v in c.iter_mut() {
                        *v /= 2;
                    }
                }
            }
        }
    }
    Some(encode_state(p, &s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::State;

    fn params() -> StencilParams {
        StencilParams {
            point: [0, 0, 0],
            rule: crate::devnet::default_rule("lbm").expect("lbm"),
            n: 16,
            gens: 1,
            slot_ticks: 4,
            genesis_region: [2, 2],
            rows_per_trace_row: 2,
            pattern: 2,
        }
    }

    #[test]
    fn paint_rewrites_the_board_and_keeps_the_header() {
        let p = params();
        let g = lab_board(&Hash::default(), &p, [1, 1, 0]);
        let s = State { born: true, generation: 4, birth: 0, next_slot: 4, start_slot: 0, grid: g.clone(), prev: g };
        let b = encode_state(&p, &s);
        let fake = paint(&p, &b, 8, 8, 4).expect("paints");
        assert_ne!(fake, b);
        let d = decode_state(&p, &fake).expect("canonical");
        assert_eq!(d.generation, 4);
        assert_ne!(d.grid.data, s.grid.data);
    }

    #[test]
    fn the_lab_scene_is_valid_params_and_cached() {
        let mut p = params();
        p.pattern = 2 | (5 << 8);
        let a = lab_world(&Hash::default(), &p);
        let b = lab_world(&Hash::default(), &p);
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!((a.w, a.h), (32, 32));
    }
}

#[cfg(test)]
mod regime_probe {
    use super::*;
    #[test]
    #[ignore = "diagnostic"]
    fn big_world_stays_in_range() {
        let rule = crate::devnet::default_rule("lbm").expect("lbm");
        for (n, region, pre) in [(126u32, [3, 2], 1500u32), (126, [4, 2], 1500), (32, [6, 4], 1500), (62, [4, 3], 1500)]
        {
            let p = StencilParams {
                point: [0, 0, 0],
                rule,
                n,
                gens: 1,
                slot_ticks: 2,
                genesis_region: region,
                rows_per_trace_row: 2,
                pattern: 2 | (pre << 8),
            };
            let w = lab_world(&Hash::default(), &p);
            let max = w.data.iter().max().copied().unwrap_or(0);
            let mut worst = (0i64, 0i64);
            for c in w.data.chunks(9) {
                let (rho, mx, my) = Lbm::moments(c);
                worst = (worst.0.max(rho), worst.1.max(mx.abs().max(my.abs())));
            }
            println!("n {n} region {region:?} preroll {pre}: max g {max}, max rho {}, max |m| {}", worst.0, worst.1);
            assert!(max < 1 << 16 && worst.0 < 1 << 13 && worst.1 < 512, "left the LBM regime");
        }
    }
}
