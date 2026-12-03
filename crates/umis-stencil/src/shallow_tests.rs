//! Shallow water (toy 5): rest is a fixed point, a bump spreads as waves with its mass, honest
//! batch proofs verify, and the **release-mode verifier** rejects a velocity rounded either way
//! past its variable divisor and a face flux rounded the other way (INV-STENCIL-RULE-2).

use crate::batch::{StencilBatch, statement};
use crate::shallow::{Shallow, U, cell};
use crate::{Grid, Rule, Val};
use p3_field::PrimeCharacteristicRing;
use p3_matrix::Matrix;
use p3_matrix::dense::RowMajorMatrix;
use umis_stark::config::FriPreset;

fn accepted<R: Rule + Clone>(b: &StencilBatch<R>, traces: Vec<RowMajorMatrix<Val>>, claim: &[Val]) -> bool {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let proof = b.prove(&traces, claim)?;
        b.verify(&proof, claim)
    }));
    matches!(r, Ok(Ok(())))
}

/// Water at rest with a raised bump (+U/4 at the centre) and a gentle current in it.
fn bump(w: usize) -> Grid {
    let mut g = Grid::filled(w, w, &Shallow.boundary());
    let c = w as i64 / 2;
    for y in 0..w as i64 {
        for x in 0..w as i64 {
            let d2 = (x - c) * (x - c) + (y - c) * (y - c);
            if d2 <= 16 {
                let h = U + (U / 4) * (16 - d2) / 16;
                g.cell_mut(x as usize, y as usize).copy_from_slice(&cell(h, h / 8, -h / 16));
            }
        }
    }
    g
}

/// One generation with the frame kept at rest.
fn step_framed(g: &Grid) -> Grid {
    let next = g.evolve(&Shallow, 1);
    let mut e = Grid::filled(g.w, g.h, &Shallow.boundary());
    for y in 0..g.h - 2 {
        for x in 0..g.w - 2 {
            e.cell_mut(x + 1, y + 1).copy_from_slice(next.cell(x, y));
        }
    }
    e
}

#[test]
fn rest_is_fixed_and_a_bump_spreads_with_its_mass() {
    let rest = Grid::filled(12, 12, &Shallow.boundary());
    assert_eq!(rest.evolve(&Shallow, 1), Grid::filled(10, 10, &Shallow.boundary()));
    let mut g = bump(48);
    let mass = |g: &Grid| g.data.chunks(5).map(|c| c[0] as i64 - U).sum::<i64>();
    let peak = |g: &Grid| g.data.chunks(5).map(|c| c[0]).max().unwrap();
    let (m0, p0) = (mass(&g), peak(&g));
    for _ in 0..30 {
        assert!(Shallow.provable(&g));
        g = step_framed(&g);
    }
    let (m1, p1) = (mass(&g), peak(&g));
    assert!(p1 < p0, "the bump flattens: peak {p0} → {p1}");
    // Flux form: mass is exact up to what crossed the frame (kept at rest).
    assert!((m1 - m0).abs() * 1000 < m0, "mass {m0} → {m1}");
    // The current moved the water: some cell outside the initial bump is now raised.
    let raised = g.data.chunks(5).filter(|c| c[0] as i64 > U + 8).count();
    assert!(raised > 49, "the wave spreads: {raised} raised cells");
}

#[test]
fn honest_shallow_water_batch_proofs_verify() {
    for (n, k, rpr) in [(8, 1, 2), (12, 2, 2)] {
        let b = StencilBatch::new(Shallow, n, k, rpr, FriPreset::Test).unwrap();
        let ext = bump(b.shape.we);
        assert!(Shallow.provable(&ext));
        let (t, public, next) = b.generate(&ext);
        assert_eq!(next, ext.evolve(&Shallow, k));
        assert_eq!(public, statement(&b.shape, &ext, &next));
        assert!(accepted(&b, t, &public), "{n},{k},{rpr}");
    }
}

/// The batch leaf of a 12×12 bump board, the cells trace, its row and the column of the
/// generation-1 cell at slot 1, zone column 6 (inside the bump, moving water).
fn forge_site() -> (StencilBatch<Shallow>, RowMajorMatrix<Val>, usize, usize) {
    let b = StencilBatch::new(Shallow, 12, 1, 2, FriPreset::Test).unwrap();
    let ext = bump(b.shape.we);
    let (t, ..) = b.generate(&ext);
    let c = b.cells_only(&t[0]);
    let s = b.shape;
    (b, c, 3, s.col(1, 1, s.halo() + 6, 0))
}

/// Index of `ru` among a computed cell's helpers (`rv` follows).
const RU: usize = 10;

fn get(c: &RowMajorMatrix<Val>, r: usize, col: usize) -> i64 {
    crate::air::to_u32(c.values[r * c.width() + col]) as i64
}

/// Moves the velocity `u'` by `du` and its remainder by `−du·h'`: the division equation
/// still holds, the claim follows the forged state.
fn forge_velocity(du: i64) -> bool {
    let (b, mut c, r, col) = forge_site();
    let w = c.width();
    let h2 = get(&c, r, col);
    assert!(h2 > U, "the site is inside the bump");
    c.values[r * w + col + 3] += Val::from_i64(du);
    c.values[r * w + col + 5 + RU] -= Val::from_i64(du * h2);
    let (forged, claim) = b.assemble(&c);
    accepted(&b, forged, &claim)
}

#[test]
fn the_velocity_cannot_round_down_past_its_divisor() {
    // u' − 1, ru + h': only `h' − 1 − ru ≥ 0` stops it.
    assert!(!forge_velocity(-1));
}

#[test]
fn the_velocity_cannot_round_up() {
    // u' + 1, ru − h': `ru ≥ 0` stops it.
    assert!(!forge_velocity(1));
}

#[test]
fn a_face_flux_cannot_round_the_other_way() {
    // Φ(c → E) + 1 with rΦ − 32: the face equation holds, the depth h' drops by one, and the
    // velocity equations take ru + u', rv + v' (both still in range at this site): only rΦ's
    // range stops it.
    let (b, mut c, r, col) = forge_site();
    let w = c.width();
    let (u, v) = (get(&c, r, col + 3) - (1 << 10), get(&c, r, col + 4) - (1 << 10));
    let (ru, rv, h2) = (get(&c, r, col + 5 + RU), get(&c, r, col + 5 + RU + 1), get(&c, r, col));
    assert!(ru + u >= 0 && ru + u < h2 - 1 && rv + v >= 0 && rv + v < h2 - 1, "site keeps ru, rv in range");
    c.values[r * w + col + 5] += Val::ONE;
    c.values[r * w + col + 5 + 1] -= Val::from_i64(32);
    c.values[r * w + col] -= Val::ONE;
    c.values[r * w + col + 5 + RU] += Val::from_i64(u);
    c.values[r * w + col + 5 + RU + 1] += Val::from_i64(v);
    let (forged, claim) = b.assemble(&c);
    assert!(!accepted(&b, forged, &claim));
}

#[test]
fn out_of_regime_states_are_not_provable() {
    let mut g = Grid::filled(10, 10, &Shallow.boundary());
    g.cell_mut(5, 5)[0] = 0; // dry cell: depth 0
    assert!(!Shallow.provable(&g));
    let b = StencilBatch::new(Shallow, 8, 1, 2, FriPreset::Test).unwrap();
    let (t, public, _) = b.generate(&g);
    assert!(!accepted(&b, t, &public));
}

#[test]
fn shallow_water_clears_the_target_at_p100() {
    use umis_stark::security::{TARGET_BITS, proven_udr_bits};
    let b = StencilBatch::new(Shallow, 32, 1, 2, FriPreset::P100).unwrap();
    let ext = bump(b.shape.we);
    let (t, public, _) = b.generate(&ext);
    let proof = b.prove(&t, &public).unwrap();
    b.verify(&proof, &public).unwrap();
    let bits = umis_stark::security::worst_bits(&StencilBatch::<Shallow>::security_shapes(&proof), |s| {
        proven_udr_bits(FriPreset::P100, s)
    });
    assert!(bits >= TARGET_BITS, "{bits:.1}");
}
