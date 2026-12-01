//! Toy rule 5: 2D shallow water (Lax–Friedrichs) in exact fixed point, radius 1.
//!
//! The new difficulty over lattice Boltzmann is a division by a **variable**: the velocity
//! `u = hu / h` divides by the cell's depth. Each cell holds five 14-bit-packed values in units
//! of `U = 2^10`:
//!
//! - `h` depth, `1 ≤ h ≤ 2^12` (water at rest has depth `U`, 1 m);
//! - `mx = hu + 2^13`, `my = hv + 2^13`: momentum, offset so that `|hu|, |hv| < 2^13`;
//! - `ux = u + 2^10`, `uy = v + 2^10`: velocity, `|u|, |v| < U` (below 1 lattice unit), kept in
//!   the state so that neighbours can read it.
//!
//! One Lax–Friedrichs step (`λ = Δt/Δx = 1/4`, `g = 2`, wave speed `√(g h) ≈ 1.4`, CFL
//! `λ(|u| + c) ≤ 0.6`; `y` down). The depth is updated in **flux form**, so mass is conserved
//! exactly: each face's flux `Φ(a → b) = (h_a − h_b)/4 + (F_a + F_b)/8` (`F` the face-normal
//! momentum) is rounded once, by a formula of its two cells alone, so both neighbours use the
//! same integer. This is exactly `h' = avg4(h) − (λ/2)·((hu_E − hu_W) + (hv_S − hv_N))`. The
//! momentum uses the 4-neighbour average form (`Σ` over `N, W, E, S`):
//!
//! ```text
//! 8·(h_a − h_b) + 4·(F_a + F_b) + 2^4 = 2^5·Φ + rΦ,  0 ≤ rΦ < 2^5   (faces E, S out; W, N in)
//! h'  = h − Φ(c → E) − Φ(c → S) + Φ(W → c) + Φ(N → c)
//! Nhu = U·8·Σhu − 4·((hu_E·u_E + h_E² − hu_W·u_W − h_W²) + (hv_S·u_S − hv_N·u_N))
//! Nhv = U·8·Σhv − 4·((hv_E·u_E − hv_W·u_W) + (hv_S·v_S + h_S² − hv_N·v_N − h_N²))
//! Nhu + 2^14 + 2^28  = 2^15·mx'         + rhu,  0 ≤ rhu < 2^15     (hu' = mx' − 2^13)
//! Nhv + 2^14 + 2^28  = 2^15·my'         + rhv,  0 ≤ rhv < 2^15
//! hu'·U              = u'·h'            + ru,   0 ≤ ru  < h'       (u' = ux' − 2^10)
//! hv'·U              = v'·h'            + rv,   0 ≤ rv  < h'
//! ```
//!
//! (`U·F = hu·u + g·h²/2` is the momentum flux times `U²`; nearest rounding for fluxes and
//! momentum, floor for the velocity.) A face flux is a helper with a 13-bit offset range
//! (`|Φ| < 2^12`) and its remainder. `0 ≤ r < h'` is two range requests, `r` and
//! `h' − 1 − r`, so the velocity is the unique floor quotient. Magnitudes: `|Nhu|, |Nhv| ≤
//! 2^29`, `|hu'·U| < 2^23`, face numerators `< 2^17`, so every equation is an integer equation
//! (no wrap below `p`) and every result is unique given its ranges (RULE-2). A state that
//! leaves the regime (depth outside `[1, 2^12]`, `|hu| ≥ 2^13`, `|u| ≥ 1`) cannot be proved
//! ([`Shallow::provable`]). Degree 2. Range requests: 5 per generation-0 cell (`h − 1`, `mx`,
//! `my` 12/14/14 bits, `ux`, `uy` 11); 19 per computed cell (4 face fluxes 13 and their
//! remainders 5, `rhu`, `rhv` 15, `ru`, `h' − 1 − ru`, `rv`, `h' − 1 − rv`, `h' − 1` 12,
//! `mx'`, `my'` 14, `ux'`, `uy'` 11).
//!
//! Lax–Friedrichs is very diffusive; it is a stable, explicit, purely local scheme, which is
//! what the framework needs.

use crate::{Grid, Rule, Spec, Val};
use p3_field::PrimeCharacteristicRing;

/// Depth 1 (and velocity 1) in value units.
pub const U: i64 = 1 << 10;
/// Packing width of every value (each is range-checked tighter).
pub const BITS: usize = 14;
const H_BITS: usize = 12;
const M_OFF: i64 = 1 << 13;
const V_OFF: i64 = 1 << 10;
const V_BITS: usize = 11;
/// Divisor of a face flux (`4·2^s`, `s = 3`) and of the momentum update (`U·4·2^s`).
const DH: i64 = 1 << 5;
const DM: i64 = 1 << 15;
/// Offset and bits of a face flux.
const PHI_OFF: i64 = 1 << 12;
const PHI_BITS: usize = 13;
/// Helpers of a computed cell: `[Φ, rΦ]` for faces E, S, W, N, then `rhu, rhv, ru, rv`.
const AUX: usize = 12;

/// Neighbour indices in the row-major 3×3 neighbourhood (`y` down).
const N: usize = 1;
const W: usize = 3;
const E: usize = 5;
const S: usize = 7;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Shallow;

/// One cell update: the next values `[h, mx, my, ux, uy]` and the helpers ([`AUX`]).
struct Update {
    next: [i64; 5],
    aux: [i64; AUX],
}

/// The flux across the face from `a` to `b` (`f` the face-normal momentum) and its remainder.
fn face(ha: i64, fa: i64, hb: i64, fb: i64) -> (i64, i64) {
    let n = 8 * (ha - hb) + 4 * (fa + fb) + DH / 2;
    (n.div_euclid(DH), n.rem_euclid(DH))
}

/// A cell of depth `h` and momentum `(hu, hv)` (value units), its velocity derived.
pub fn cell(h: i64, hu: i64, hv: i64) -> [u32; 5] {
    let hh = h.max(1);
    let (u, v) = ((hu * U).div_euclid(hh), (hv * U).div_euclid(hh));
    [h, hu + M_OFF, hv + M_OFF, u + V_OFF, v + V_OFF].map(|x| x.clamp(0, (1 << BITS) - 1) as u32)
}

impl Shallow {
    fn update(&self, nb: &[&[u32]]) -> Update {
        let h = |c: usize| nb[c][0] as i64;
        let m = |c: usize| nb[c][1] as i64 - M_OFF;
        let mv = |c: usize| nb[c][2] as i64 - M_OFF;
        let u = |c: usize| nb[c][3] as i64 - V_OFF;
        let v = |c: usize| nb[c][4] as i64 - V_OFF;
        let sum = |f: &dyn Fn(usize) -> i64| f(N) + f(W) + f(E) + f(S);
        let c = 4;
        let faces = [
            face(h(c), m(c), h(E), m(E)),
            face(h(c), mv(c), h(S), mv(S)),
            face(h(W), m(W), h(c), m(c)),
            face(h(N), mv(N), h(c), mv(c)),
        ];
        let h2 = h(c) - faces[0].0 - faces[1].0 + faces[2].0 + faces[3].0;
        let nhu = U * 8 * sum(&m)
            - 4 * ((m(E) * u(E) + h(E) * h(E) - m(W) * u(W) - h(W) * h(W)) + (mv(S) * u(S) - mv(N) * u(N)));
        let nhv = U * 8 * sum(&mv)
            - 4 * ((mv(E) * u(E) - mv(W) * u(W)) + (mv(S) * v(S) + h(S) * h(S) - mv(N) * v(N) - h(N) * h(N)));
        let lhs = |n: i64| n + DM / 2 + M_OFF * DM;
        let (mx2, rhu) = (lhs(nhu).div_euclid(DM), lhs(nhu).rem_euclid(DM));
        let (my2, rhv) = (lhs(nhv).div_euclid(DM), lhs(nhv).rem_euclid(DM));
        let hd = h2.max(1);
        let (mu, mv2) = ((mx2 - M_OFF) * U, (my2 - M_OFF) * U);
        let (u2, ru) = (mu.div_euclid(hd), mu.rem_euclid(hd));
        let (v2, rv) = (mv2.div_euclid(hd), mv2.rem_euclid(hd));
        let mut aux = [0; AUX];
        for (i, (phi, r)) in faces.iter().enumerate() {
            aux[2 * i] = phi + PHI_OFF;
            aux[2 * i + 1] = *r;
        }
        aux[8..].copy_from_slice(&[rhu, rhv, ru, rv]);
        Update { next: [h2, mx2, my2, u2 + V_OFF, v2 + V_OFF], aux }
    }

    /// Whether every cell of the extended board `ext` and every update stays in the regime the
    /// proof covers (otherwise the slot cannot be proved).
    pub fn provable(&self, ext: &Grid) -> bool {
        let ok = |c: &[i64]| {
            (1..=1 << H_BITS).contains(&c[0])
                && (0..1 << BITS).contains(&c[1])
                && (0..1 << BITS).contains(&c[2])
                && (0..1 << V_BITS).contains(&c[3])
                && (0..1 << V_BITS).contains(&c[4])
        };
        if ext.data.chunks(5).any(|c| !ok(&c.iter().map(|&x| x as i64).collect::<Vec<_>>())) {
            return false;
        }
        for y in 1..ext.h - 1 {
            for x in 1..ext.w - 1 {
                let nb: Vec<&[u32]> = (0..3)
                    .flat_map(|dy| (0..3).map(move |dx| (dx, dy)))
                    .map(|(dx, dy)| ext.cell(x + dx - 1, y + dy - 1))
                    .collect();
                if !ok(&self.update(&nb).next) {
                    return false;
                }
            }
        }
        true
    }
}

impl Rule for Shallow {
    fn spec(&self) -> Spec {
        Spec {
            values: 5,
            bits: BITS,
            radius: 1,
            aux0: 0,
            aux: AUX,
            state_constraints: 0,
            step_constraints: 9,
            state_ranges: 5,
            step_ranges: 19,
        }
    }
    /// Water at rest, depth 1.
    fn boundary(&self) -> Vec<u32> {
        cell(U, 0, 0).to_vec()
    }
    fn step(&self, nb: &[&[u32]]) -> (Vec<u32>, Vec<Val>) {
        let up = self.update(nb);
        // Out of the regime the values are clamped natively; such a slot has no proof.
        (
            up.next.iter().map(|&x| x.clamp(0, (1 << BITS) - 1) as u32).collect(),
            up.aux.iter().map(|&a| Val::from_i64(a)).collect(),
        )
    }
    fn state_aux(&self, _cell: &[u32]) -> Vec<Val> {
        Vec::new()
    }
    fn eval_state<F: PrimeCharacteristicRing + Clone + From<Val>>(
        &self,
        cell: &[F],
        _aux0: &[F],
        _out: &mut Vec<F>,
        ranges: &mut Vec<(F, usize)>,
    ) {
        ranges.push((cell[0].clone() - F::ONE, H_BITS));
        ranges.push((cell[1].clone(), BITS));
        ranges.push((cell[2].clone(), BITS));
        ranges.push((cell[3].clone(), V_BITS));
        ranges.push((cell[4].clone(), V_BITS));
    }
    fn eval_step<F: PrimeCharacteristicRing + Clone + From<Val>>(
        &self,
        nb: &[&[F]],
        next: &[F],
        aux: &[F],
        out: &mut Vec<F>,
        ranges: &mut Vec<(F, usize)>,
    ) {
        let k = |x: i64| F::from_i64(x);
        let h = |c: usize| nb[c][0].clone();
        let m = |c: usize| nb[c][1].clone() - k(M_OFF);
        let mv = |c: usize| nb[c][2].clone() - k(M_OFF);
        let u = |c: usize| nb[c][3].clone() - k(V_OFF);
        let v = |c: usize| nb[c][4].clone() - k(V_OFF);
        let sum = |f: &dyn Fn(usize) -> F| f(N) + f(W) + f(E) + f(S);
        let [rhu, rhv, ru, rv] = core::array::from_fn(|j| aux[8 + j].clone());
        let phi = |i: usize| aux[2 * i].clone() - k(PHI_OFF);
        let c = 4;
        // Faces E, S (out of the cell), W, N (into it): the same formula as the neighbour's.
        let sides = [(c, E, &m as &dyn Fn(usize) -> F), (c, S, &mv), (W, c, &m), (N, c, &mv)];
        for (i, (a, b, f)) in sides.into_iter().enumerate() {
            out.push((h(a) - h(b)) * k(8) + (f(a) + f(b)) * k(4) + k(DH / 2) - phi(i) * k(DH) - aux[2 * i + 1].clone());
            ranges.push((aux[2 * i].clone(), PHI_BITS));
            ranges.push((aux[2 * i + 1].clone(), 5));
        }
        let nh = h(c) - phi(0) - phi(1) + phi(2) + phi(3);
        let nhu = sum(&m) * k(U * 8)
            - ((m(E) * u(E) + h(E) * h(E) - m(W) * u(W) - h(W) * h(W)) + (mv(S) * u(S) - mv(N) * u(N))) * k(4);
        let nhv = sum(&mv) * k(U * 8)
            - ((mv(E) * u(E) - mv(W) * u(W)) + (mv(S) * v(S) + h(S) * h(S) - mv(N) * v(N) - h(N) * h(N))) * k(4);
        let (h2, mx2, my2, ux2, uy2) =
            (next[0].clone(), next[1].clone(), next[2].clone(), next[3].clone(), next[4].clone());
        out.push(nh - h2.clone());
        out.push(nhu + k(DM / 2 + M_OFF * DM) - mx2.clone() * k(DM) - rhu.clone());
        out.push(nhv + k(DM / 2 + M_OFF * DM) - my2.clone() * k(DM) - rhv.clone());
        out.push((mx2.clone() - k(M_OFF)) * k(U) - (ux2.clone() - k(V_OFF)) * h2.clone() - ru.clone());
        out.push((my2.clone() - k(M_OFF)) * k(U) - (uy2.clone() - k(V_OFF)) * h2.clone() - rv.clone());
        let h2m1 = h2 - F::ONE;
        for (x, b) in [
            (rhu, 15),
            (rhv, 15),
            (ru.clone(), H_BITS),
            (h2m1.clone() - ru, H_BITS),
            (rv.clone(), H_BITS),
            (h2m1.clone() - rv, H_BITS),
            (h2m1, H_BITS),
            (mx2, BITS),
            (my2, BITS),
            (ux2, V_BITS),
            (uy2, V_BITS),
        ] {
            ranges.push((x, b));
        }
    }
}
