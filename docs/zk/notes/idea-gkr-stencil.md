# Idea: GKR for stencil generations (2026-12-05, not planned)

**Why stencils fit GKR.** A stencil step is a *data-parallel* layered circuit: the same small sub-circuit per cell,
regular wiring (each cell reads its 3×3 neighbourhood), `k` generations = `k` layer groups. For such circuits the
GKR prover is linear in the circuit size with small constants, and the wiring predicates have closed-form
multilinear extensions (Thaler, "Time-optimal interactive proofs for circuit evaluation", 2013; Libra 2019,
linear-time prover). Only the inputs (board + halo) and outputs (next board) need a commitment; intermediate
values are never committed, LDE'd or Merkle-hashed. That is where today's ~170–1,400× goes.

**The catch: non-deterministic advice.** LBM's exact fixed point needs rounding quotients and remainders
(`q·2^13 + r = W·E`, `feq`, the relaxation), proved with range checks. GKR proves deterministic circuits, so the
advice must be committed (a multilinear PCS: Basefold / WHIR / Ligero-style, ~1 hash per element, no ×4 blowup)
and range-checked with LogUp-GKR (Papini–Haböck 2023, as in Stwo). Advice is most of today's width, so the gain is
in avoiding LDE + quotient + per-column FRI, not in committing nothing.

**Expected:** ~10–50× native per cell (rough: a few field ops per gate, ~20–60 gates per LBM cell, plus advice
commitment), against 170× today at 126² with 8 slots per proof. Bigger gain for rules without division (life,
heat: almost no advice).

**Risks and costs.**
- New proof system in the security-critical path; no Plonky3 / P3R support; recursion (aggregation) would need a
  GKR verifier circuit.
- Fiat–Shamir for GKR needs care: Khovratovich–Rothblum–Soukhanov (2025) showed a practical attack on
  Fiat–Shamir'd GKR when the circuit can evaluate the transcript hash; our circuits do not hash the transcript, but
  the transcript must bind all inputs and the circuit description.
- Soundness of the multilinear PCS at 100 proven bits (the same proximity-gap questions as FRI, notes
  `proximity-gaps-status.md`).

**First step if pursued:** a one-week feasibility prototype: GKR (sumcheck per layer) for one LBM generation of a
32² zone over KoalaBear⁴ with advice committed by a Merkle tree, measuring prover time per cell against today's
leaf. Go if < 30× native.
