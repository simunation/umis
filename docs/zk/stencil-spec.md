# Stencil framework: specification and invariants (`crates/umis-stencil`)

The generic local-rule AIR (ROADMAP §0 S1). A rule declares its cell and update; the framework proves `k`
generations of an `n × n` zone from its extended board `E` (`we = n + 2·k·r`) and binds the claim by three
canonical Poseidon2 digests. Native only. Cite the `INV-STENCIL-*` ids in commits and tests. The intuition behind
degree and costs is in `docs/simulation-fit.md`.

## 1. What a proof claims

Public values `[d_prev, d_halo, d_next]` (3 × 8 KoalaBear elements):

- `d_prev = root(zone board before)`, `d_next = root(zone board after k generations)`,
  `d_halo = halo_digest(E)`;
- `next = E.evolve(rule, k)`: `k` applications of the rule, each shrinking the board by `r` on every side
  (`Grid::evolve`, the reference).

Missing neighbours: the caller fills their part of `E` with `Rule::boundary()`, which then evolves like any cell
(ghost cells). There are no masks or absent flags in the AIR.

## 2. Rule obligations (`Rule`, INV-STENCIL-RULE-*)

- **RULE-1:** `eval_state` forces every generation-0 value into `[0, 2^bits)` (life: booleanity). The digests
  pack values, so this is what makes a limb fix its values. Applied to every generation-0 cell, including
  padding (`a_padding_cell_must_stay_valid`).
- **RULE-2:** `eval_step` determines the next values uniquely and in range given valid inputs, and `step`'s
  output and helpers satisfy it. Applied to every cone cell of every generation on every row.
- `Spec::state_constraints` / `step_constraints` are the exact constraint counts.

## 3. Layout (INV-STENCIL-LAYOUT-*)

- **LAYOUT-1:** stacked torus of `rpr·height` rows. Generation `t` at trace row `ρ`, slot `i`, is stacked row
  `rpr·ρ + i + t·r`, so every constraint is a two-row constraint. This needs `rpr ≥ 2r` and `k·r ≤ rpr`
  (`Shape::new`).
- **LAYOUT-2 (light cone):** generation `t` is computed on columns `[t·r, we − t·r)`, and generation `k` on the
  zone's `n` columns. The `k·r` halo rows keep the padding and the torus wrap out of the zone's cone, so padding
  cells only need to be valid.
- **LAYOUT-3:** `Shape::new` rejects layouts that violate these bounds.

## 4. Digests (INV-STENCIL-DIG-*, INV-STENCIL-ROOT-*)

- **ROOT-1:** `root(board)` is a Poseidon2 sponge (width 16, rate 8, overwrite) over the board rows in order.
  Each row's `n·values` values are packed `30/bits` per limb and zero-padded to whole permutations. It is
  independent of the layout (`roots_do_not_depend_on_the_layout`, rpr 2–5).
- **ROOT-2:** `halo_digest(E)` is the same over every row of `E`, with the zone's cells set to 0.
- **ROOT-3 (S6b):** `faces_digest(board)` is the same sponge over the board's **border**, the cells within
  `h = k·r` of an edge (the union of the 8 output port regions). It goes row by row: a cap row (`y < h` or
  `y ≥ n − h`) is packed as for ROOT-1, and every other row's `2h` side cells (columns `[0, h)`, `[n − h, n)`) are
  packed `30/bits` per limb, zero-padded to whole permutations. It reads only the border
  (`the_faces_digest_is_the_border_digest`: every border cell changes it, no interior cell does). `border` and
  `with_border` give the canonical border values and rebuild a board from them.
- **DIG-1 (limbs):** per trace row, slot and digest, the row's limbs are committed columns constrained to the
  packing of the cells (`digest_columns_are_bound_to_the_cells`):
  - `d_prev` reads generation 0 at slot `i + k·r`, so its rows line up with `d_next`, which reads generation
    `k` at slot `i`;
  - `d_halo` reads generation 0 at slot `i`, with zone cells times `1 − inner0`.
- **DIG-2 (multiplexer):** the sponge state after a slot is `gate·perm(limbs, state) + (1 − gate)·state`. The
  gate is a shape-only periodic column: zone row for `d_prev`/`d_next`, row of `E` for `d_halo`. Rows outside
  a digest are skipped, not absorbed as zeros, so DIG equals ROOT
  (`the_sponge_state_is_the_multiplexed_permutation`; `honest_proofs_verify` checks that the trace's sponges
  end in the native digests).
- **DIG-3 (chain):** the state is 0 on the first row, each row starts from the previous row's last slot, and
  the last row's final state `[0..8]` is the public digest (`the_sponge_chain_cannot_restart`,
  `tampered_digest_columns_are_rejected`).
- **DIG-4 (chaining slots):** `d_next(t) = d_prev(t + 1)` exactly when slot `t + 1` starts from slot `t`'s board
  (`consecutive_slots_chain`).

## 5. Degree and parameters

- **DEG-1:** the AIR's symbolic degree (Plonky3 counts periodic columns as degree 1) is `max(3, rule degree)`.
  3 is the Poseidon2 S-box; heat diffusion's own degree is 2.
  Permutation inputs are committed limbs, and gates multiply only columns (`the_degree_is_the_rules_degree`:
  life is 3). Security inputs use `StencilAir::security_shape()`, which takes the symbolic degree.
- **PARAM-1:** `MIN_HEIGHT = 64`. Heights 2^3–2^5 give 93.8–100.5 proven bits at P100; 2^6 and up clear 101
  (`p100_clears_the_target_for_every_shape`). It binds the batch leaf too: p3-security models one height, and its
  unique-decoding agreement uses `ρ⁺ = (k + 2)/n` (the two out-of-domain points), worst at the **shortest**
  instance, not the 2^16-row range table. `StencilBatch::security_shapes` gives the proof at its tallest and its
  shortest height and callers take the worse figure (`worst_bits`): heat 8² 101.6 bits (102.8 modelled at the
  tallest only, as before 2026-11-24). So small zones cannot drop the padding at P100: a 2^5 cells AIR gives
  100.5 bits (`the_shortest_instance_sets_the_batch_figure`). Lowering it needs more queries.

## 6. Measured (life rule, P100, CPU, load about 6)

| zone | width × height | trace | prove | verify | proof |
|---|---|---|---|---|---|
| 64×64, k = 1, rpr 2 | 1438 × 64 | 1.7 ms | 53 ms | 49 ms | 803 KB |
| 256×256, k = 1, rpr 2 | 3514 × 256 | 10.6 ms | 101 ms | 115 ms | 1.9 MB |
| 256×256, k = 1, rpr 4 | 6980 × 128 | 11.3 ms | 188 ms | 225 ms | 3.8 MB |

That is about 5× the hand-tuned life prover (18.6 ms, 245 KB). About two thirds of the width is the three
in-trace sponges (about 2 permutations per board row and digest at n = 256). Prefer small `rpr`. The planned
fix is a separate hash table linked by a lookup bus (ROADMAP §0 S5).

## 6b. Toy 2: heat diffusion (`heat.rs`, S2)

16-bit temperatures, α = a/2^s (`4a ≤ 2^s`), `N = (2^s − 4a)·u + a·Σ₄ neighbours`, `u' = ⌊N/2^s⌋` proved as
`N = u'·2^s + rem`. Bit decompositions cover `rem` (s bits), `u'` (16 bits) and every generation-0 value
(16 bits). All integers stay below `2^(16+s) ≪ p`, so `u'` is unique. Rule degree 2; the AIR's is 3
(DEG-1). Missing neighbours are a fixed wall temperature.

Tests (each mutation-checked): `wrong_rounding_is_rejected` (rounding equation),
`rounding_bits_must_be_bits` (booleanity: `rem − 2^s` as a non-boolean "bit"),
`out_of_range_values_are_rejected` (a halo value of `2^16 + 5`: generation-0 recomposition), and P100 ≥ 101
bits.

| zone (P100, CPU) | width | prove | verify | proof |
|---|---|---|---|---|
| 64×64, k = 1, rpr 2 | 12,864 | 378 ms | 406 ms | 6.9 MB |
| 128×128 | 25,216 | 726 ms | 864 ms | 13.4 MB |
| 256×256 | 49,920 | 1.55 s | 1.72 s | 26.6 MB |

At 64×64 about 60 % of the columns are the in-trace sponges (16-bit values pack one per limb: 8 permutations
per board row and digest) and about 35 % are range-check bits (37 per computed cell). Both are what lookups and a
separate hash table remove (ROADMAP §0 S5).

## 6c. The batch leaf with lookups (`batch.rs`, S5a; INV-STENCIL-BATCH-*)

One batch STARK with up to three AIRs linked by LogUp buses (p3-lookup). Bus keys and counts use only main and
preprocessed columns: rc.2's LogUp trace builder cannot see periodic columns.

- **Cells AIR:**
  - the generations and the rule's constraints;
  - committed limbs of every digest row, bound to the cells (BATCH-1);
  - each 8-limb block sent on `stencil-hash` as `(tag, seq, block)`, with count = a preprocessed gate. `seq`
    is preprocessed: board row × P + m for the row digests, the canonical absorption order;
  - `d_faces` (BATCH-5): a cap row resends its `d_next` limbs, another zone row sends its own side limbs,
    which are constrained to the generation-`k` side cells; seq = the row's first block in ROOT-3 order;
  - range requests looked up on `stencil-range`.
- **Hash AIR:** one Poseidon2 permutation per row, the four sponges (`d_prev`, `d_halo`, `d_next`, `d_faces`) in
  canonical order.
  - Each active row is a table entry `(region, seq, block)` with multiplicity 1 (preprocessed).
  - Zero capacity at a region's first row; chaining `(next.active − next.first)·(next.in − out) = 0` (BATCH-2).
  - The region's last row outputs its public digest.
- **Range AIR** (only if the rule requests ranges): the table `0..2^16` with a multiplicity column.
- **BATCH-3 (range requests):** `(x, b)` with `2 ≤ b ≤ 16` looks up `x` and, when `b < 16`, `x·2^(16−b)`. Since
  `x < 2^16`, the product is `< 2^30 < p` and cannot wrap. `b = 1` would wrap (`65025·2^15 − p < 2^16`,
  `the_one_bit_range_trick_would_wrap`), so it is a booleanity constraint.
- The public values are `statement(E, next) = [d_prev, d_halo, d_next, d_faces]` (32 elements), equal to the
  canonical `root` / `halo_digest` / `faces_digest` (`honest_batch_proofs_verify_for_both_toys`). The uni-STARK
  `StencilAir` (tests and reference only) keeps the first three.
- **BATCH-5 (S6b):** the proof binds `d_faces = faces_digest(next)`. `a_false_faces_digest_is_rejected` (honest
  trace, the faces digest of a board with one border cell changed, single- and multi-slot) is rejected by the
  last-row output check. `side_limbs_are_bound_to_the_cells` (honest cells, side limbs and hash table from a false
  board) is rejected only by the side-limb constraints (mutation-checked: without them it verifies).
- Security: `StencilBatch::security_shape(proof)` reads the opened codewords from the proof (with upper estimates
  for constraints and LogUp). P100 clears 101 bits (`batch_leaves_clear_the_target_at_p100`).

Tests (each mutation-checked, two-sided for the buses):

| test | the only check that rejects it |
|---|---|
| `out_of_range_values_are_rejected`, `wrong_rounding_is_rejected` (all digests re-derived from the tampered cells) | range lookups |
| `limbs_are_bound_to_the_cells` (run a's cells, run b's limbs and hash table) | limb constraints |
| `the_hash_table_must_absorb_the_cells_blocks` (run b's hash table) | hash bus |
| `the_hash_chain_cannot_restart` | hash chaining |
| `cells_and_hash_blocks_must_agree` (tampered limb incl. a side limb, block, public digest) | bus, last-row output |
| `side_limbs_are_bound_to_the_cells` | side-limb constraints (BATCH-5) |

Measured (P100, CPU):

| | uni (bits, in-trace hash) | batch (lookups, hash table) |
|---|---|---|
| heat 64×64 | 374 ms prove, 417 ms verify, 6.9 MB | 83 ms, 25 ms, 1.4 MB |
| heat 256×256 | 1.58 s, 1.70 s, 26.6 MB | 254 ms, 96 ms, 4.5 MB |
| life 64×64 | 53 ms, 53 ms, 803 KB | 9.3 ms, 8.0 ms, 410 KB |
| life 256×256 | 114 ms, 118 ms, 1.9 MB | 28 ms, 24 ms, 1.1 MB |

For heat, the fixed 2^16-row range table dominates small zones; multi-slot leaves (below) amortise it.

**Multi-slot leaves (INV-STENCIL-BATCH-4, `StencilBatch::new_multi`, 2026-11-22):** `m` slots of one zone in one
proof: `m` cells AIRs (one per slot), one hash table holding the `4m` sponges slot by slot, one range table.
- Cells AIR `j` sends its blocks with tag `4j + digest`; the hash table's preprocessed tag column carries the same
  tag per span, so a slot's blocks reach only its own sponges (`slots_cannot_swap_their_blocks`: the table
  absorbing slot 1's cells into slot 0's digests is rejected; mutation-checked by dropping the slot from the tag).
- The hash table has one last-row flag per (slot, digest) and `32m` public values, slot `j` at `[32j, 32j + 32)`.
- For `m = 1` the AIRs and preprocessed data are exactly the single-slot leaf's.
- Per-slot cells traces are assembled in parallel.

Measured per slot (P100, CPU, load about 8; `M=m RULE=… BATCH=1 bench`):

| zone | m = 1 | m = 2 | m = 4 | m = 8 |
|---|---|---|---|---|
| heat 32² prove / verify / proof | 79 ms / 15 ms / 783 KB | 41 / 11 / 577 | 24 / 8.7 / 481 | 21 / 7.2 / 401 |
| LBM 32² | 313 ms / 179 ms / 5.9 MB | 201 / 146 / 5.7 | 153 / 144 / 5.5 | 134 / 144 / 5.5 |
| LBM 16² | 179 ms / 71 ms / 3.2 MB | | 77 / 64 / 2.9 | |

Where the rest goes (LBM 32², m = 1, `TRACE=1`): the cells AIR's symbolic degree inference runs on every prove
(~75–94 ms) and every verify (~70 ms) in p3-batch-stark 0.9.0-rc.2, which has no API to pass a cached degree; the
cells quotient ~72–80 ms; the 32² zone fills 17 of its 64 trace rows (`MIN_HEIGHT`). Caching the degree needed a
Plonky3 patch, done 2026-11-23 (`vendor/p3-batch-stark-degree-cache.patch`): warm LBM 32² prove 290 → 220 ms,
8 slots per proof 134 → 60 ms per slot, verify 156 → 82 ms (load ≈ 4); the inference runs once per setup.

## 6c'. GPU leaf proving (step 1, 2026-11-25; INV-STENCIL-GPU-*)

- **GPU-1 (wide-row leaf hash):** the KoalaBear Merkle leaf hash is `WideRowHash`: a message of at most
  `ROW_CHUNK = 512` values is the plain sponge, as before; a longer one is the sponge of its 512-value chunks'
  sponge digests. It is collision resistant for equal-length messages if the sponge is, and Merkle leaves are
  equal-length: the verifier binds every opened row's width to the committed dimensions. Why: a batch-leaf commit
  is 256 LDE rows of 44,384 values (8 LBM slots), and one sequential sponge per row gives a GPU only 256 threads.
  Rows ≤ 512 values (most trees) hash exactly as before. Tests `wide_rows_hash_their_chunk_digests`.
- **GPU-2 (`umis_stark::fast_mmcs`):** `FastMmcs<B: TreeBackend>` builds the stock tree (arity 2, cap 0,
  power-of-two heights; others fall back to `MerkleTreeMmcs`) with a pluggable backend, with identical
  commitments, openings and pruned multi-proofs (`built_trees_equal_the_stock_mmcs`, mixed and wide shapes);
  verification delegates to the stock MMCS. `config_with(preset, dft, mmcs)` builds a config around it, and
  `StencilBatch::set_prover(FastProver)` proves a leaf under it. The proof verifies with the stock verifier
  (`fast_prover_proofs_verify_with_the_stock_verifier`; proofs are not compared byte for byte because the stock
  prover itself is not deterministic past the commitments: parallel proof-of-work search).
- **GPU-3 (`umis_gpu::merkle::GpuTree`):** per-matrix uploads through a pinned staging pool, on-device row
  concatenation, a chunk-sponge and a row-sponge kernel, pair compression; layers come back for the openings.
  `tests/merkle.rs` (layers equal the CPU reference and the stock MMCS, including LBM shapes) and
  `gpu_leaf_proofs_verify_with_the_stock_verifier` (an 8-slot LBM 32² GPU leaf) pass on an RTX 3090 Ti.
- **Opt-in** (`cuda` builds, `UMIS_GPU_LEAF=1`): `commit_bench` / `bench GPU=1`, LBM 32², 8 slots, P100:

  | device (link) | measured link | tree, GPU vs CPU | leaf prove per slot, GPU vs CPU |
  |---|---|---|---|
  | RTX 3090 Ti (PCIe ×4) | 1.9 GB/s | 82 vs 87 ms | 64–67 vs 60–62 ms |
  | RTX A6000 (reports ×16 gen 4, idle) | 1.7 GB/s | 130–140 vs 129–149 ms | 82–98 vs 69–108 ms (CPU loaded) |

  Both cards transfer below 2 GB/s on this machine (pinned or not), far under their links' rating: the link
  appears stuck at a low speed (`nvidia-smi` showed gen 1), so this is a machine/BIOS matter to check.
  The GPU kernels take about 5 ms; the 133 MB LDE upload dominates on a ×4 link. The LDE stays on the CPU
  (`GpuDft` takes 77 against 37 ms for these 64-row traces; `UMIS_GPU_LDE=1` moves it). Next steps: keep the LDE on
  the device (GPU LDE + tree, download only for the openings), then the quotient (the JIT path), which removes the
  upload.

## 6d. Toy 3: lattice Boltzmann (`lbm.rs`)

D2Q9 BGK with the He–Luo incompressible equilibrium, in exact integer arithmetic (unit `U = 2^10`, 16-bit
distributions). Pull streaming plus collision. Directions 1–8 use nearest rounding, proved as `q·d + r = N` with
lookup range checks on every quantity, so each equation holds over the integers (`|terms| < 2^29 ≪ p`).
`g'_0 = ρ − Σ g'_i` conserves mass exactly, and rest is an exact fixed point. The checks `ρ < 2^13` and
`|m| < 512` state the physical regime (`Lbm::provable` checks a slot natively). The rule's degree is 2, with 25
constraints and 60 range requests per cell.

Forgeries (each mutation-checked):
- `the_equilibrium_division_cannot_move_nine_into_the_remainder`: `feq − 1` with `r9 + 9`, stopped only by
  `8 − r9 ≥ 0`;
- `the_collision_cannot_round_up`: stopped only by `r2`'s range.

Range table choice (INV-STENCIL-BATCH-3): `Pairs` (`(v, b)` rows, one lookup per request) when a slot makes
≥ 2^15 narrow requests (LBM), otherwise `Single` (the 2^16 column, two lookups per narrow request; heat). Each
form has its own mutation-checked attack tests (`both_range_tables_are_covered_by_the_attack_tests`). Lookup
degree budget = the preset's maximum degree `blowup + 1`, at most 9 (P100: 5, LBM proofs 35 % smaller than with
3; the aggregation leaf at blowup 8: 9, LBM 32² leaf 3.49 → 2.66 MB). p3-lookup packs at most `budget − 1` lookups
per LogUp column, which is the count `security_shapes_of` charges per permutation column (INV-STENCIL-PARAM-1).

## 6d'. Toy 4: Gray–Scott reaction–diffusion (`grayscott.rs`)

Two 14-bit values `u, v` per cell in units of `U = 2^13`, radius 1, explicit Euler with the 5-point Laplacian.
The reaction `R = u·v²/U²` is two exact staged divisions (`v² = w·2^13 + r1`, `u·w = R·2^13 + r2`, both below
2^29); the updates use nearest rounding (`N + 2^(s−1) = x'·2^s + rem`). Every equation's sides are integers of
magnitude below `p/2`, so each helper and next value is unique given its range (RULE-2). Degree 2; 4 constraints,
2 + 8 range requests per cell. The steady state `(U, 0)` is the boundary and an exact fixed point;
`GrayScott::provable` checks that next values stay in `[0, 2^14)`.

Forgeries (mutation-checked): `v_squared_cannot_shift_into_its_remainder` (`(w − 1, r1 + 2^13)`, stopped only by
`r1`'s range) and `the_update_cannot_round_the_other_way` (stopped only by `ru`'s range). P100 clears the target
at 32² (`gray_scott_clears_the_target_at_p100`).

## 6d''. Toy 5: shallow water (`shallow.rs`, 2026-12-01)

Five values per cell (`h`, `mx = hu + 2^13`, `my`, `ux = u + 2^10`, `uy`; units `U = 2^10`), radius 1,
Lax–Friedrichs with `λ = 1/4`, `g = 2`. The new difficulty is **division by a variable**: the velocity
`hu'·U = u'·h' + ru` with `0 ≤ ru < h'` (two range requests, `ru` and `h' − 1 − ru`), kept in the state so that
neighbours read it (step constraints see neighbours' values, not their helpers). The depth is updated in **flux
form**: each face flux `8(h_a − h_b) + 4(F_a + F_b) + 16 = 32·Φ + rΦ` (a 13-bit offset helper and its 5-bit
remainder) is rounded once by a formula of its two cells, so both neighbours use the same integer and mass is
conserved exactly (the average form gained 11 % mass in 30 steps: nearest rounding hits exact halves one time in
eight). Momentum uses the average form with the exact flux products `hu·u + h²` (`|N| ≤ 2^29`). Every equation is
an integer equation below `p/2`, each helper unique given its range (RULE-2). Degree 2; 9 constraints, 5 + 19
range requests per cell. Rest (`h = U`, no flow) is the boundary and an exact fixed point; `Shallow::provable`
checks the regime (`1 ≤ h ≤ 2^12`, `|hu| < 2^13`, `|u| < 1`).

Forgeries (release verifier, each mutation-checked by replacing exactly that range request):
`the_velocity_cannot_round_down_past_its_divisor` (`u' − 1`, `ru + h'`: only `h' − 1 − ru`),
`the_velocity_cannot_round_up` (only `ru ≥ 0`), `a_face_flux_cannot_round_the_other_way` (`Φ + 1`, `rΦ − 32`,
the depth and both velocity remainders following: only `rΦ`'s range). P100 clears the target at 32²
(`shallow_water_clears_the_target_at_p100`). SimNet `stencil-sw`, `stencil-sw-stark`.

## 6e. The zone task (`crates/task-stencil`, INV-STENCIL-TASK-*)

`stencil2d@1`, layer `stencil`: an `n × n` zone of any rule (`RuleId::{Life, Heat, Lbm, GrayScott, Shallow}`). Its protocol
semantics are life2d's, generalised:
- generation-tagged payloads of `k·r`-wide edges and corners;
- hold and birth, so committed states are globally exact;
- strict inputs.

Missing neighbours are the rule's boundary cells.
- **TASK-1 (native):** roots, canonical states (values in range), `outputs_root`, inputs against InputRefs, the
  decision recomputed, and every header field. Hold and birth slots are checked natively only (proof `[0]`).
- **TASK-2 (STARK):** for an advance, the verifier builds `E` itself and verifies the batch leaf against
  `statement(E, next.grid)`.
- **TASK-3 (multi-slot groups):** a commitment's advancing slots of one zone (up to `MAX_MULTI = 8`) share one
  multi-slot leaf: head `2 ‖ m ‖ member addresses ‖ proof`, references `3 ‖ keccak(head) ‖ index`
  (`umis_proof::group`). The verifier runs TASK-1 for every member, derives each statement, and verifies the leaf
  against their concatenation. Tests `tests/multi.rs` (another node verifies; a foreign body or reordered members
  are rejected, mutation-checked).

- **TASK-6 (regime, 2026-12-07):** an advance whose generations leave the rule's provable regime
  (`AnyRule::provable_for`: LBM ρ and momentum bounds and 16-bit results, Gray–Scott and shallow-water ranges) is
  refused by `ZoneTask::check_step`, so execution fails: honest nodes do not mint the slot, and a block that claims
  it does not re-execute. Before, the integers wrapped and `encode_state` truncated them to 16 bits: a state every
  node agreed on and no STARK could prove (a `MissingProof` rollback loop; with mock proofs it would have
  finalized). Found when the lab scene at 378×252 went unstable. The zone then stalls (liveness), never commits
  a wrong board. `tests/regime.rs` (mutation-checked: without the hook the out-of-regime step is accepted).

Tests:
- `tests/global.rs`: lockstep zones equal one monolithic world (3 rules, k = 1, 2), and the LBM demo stays
  provable for 400 generations;
- `tests/proofs.rs`: real slots prove and verify; a false board with re-derived roots is rejected
  (mutation-checked); hold slots are native.

SimNet: `stencil-{life,heat,lbm,gs}` (mock), `stencil-{life,lbm,gs}-stark` (they require a multi-slot proof on
chain), `stencil-lbm-junk`.

## 6e'. The stateless beacon (S6, `task-stencil/src/summary.rs`; INV-STENCIL-TASK-4, TASK-5)

- **State layout v3 (S6b):** `keccak(summary) ‖ header (48 B) ‖ board ‖ previous board`, where
  `summary = header ‖ root(board) ‖ root(prev) ‖ faces(board) ‖ faces(prev)` (canonical Poseidon2 digests, 8 u32
  LE each; v2 had the roots only). `decode_state`
  accepts a state only if its first 32 bytes (BMT segment 0) are its own summary's hash, so every keccak BMT
  `state_root` (statements, headers) commits to the summary.
- **Witness:** `borsh(summary, BMT inclusion proof of segment 0, border(board), border(prev))` (u16 LE values in
  ROOT-3 order). LBM 32², k = 1: 4.9 KB (the state is 37 KB); it grows with `k` (the border is `4h(n − h)` cells).
  `ProofBackend::stateless(task)` is true for stencil backends; proof commitments then carry witnesses
  (`LeafData::witnesses`) instead of states, and the beacon passes them as `PublicData::{prev,next}_witness`.
- **What the verifier checks without states:** both witnesses open the statement's `prev_state_root` /
  `state_root`; the decision from the prev header and the inputs (`decide` reads only header fields and inputs;
  a blank board stands in for the zone part of `E`, which the halo digest zeroes anyway); the next header equals
  `apply`'s; for an advance `next.prev_root = prev.board_root`, `next.prev_faces = prev.faces` and the STARK
  statement `[prev.board_root, halo_digest(E), next.board_root, next.faces]`; for a hold equal digests, for a
  birth blank ones, both with proof `[0]`.
- **TASK-5 (`outputs_root`, S6b):** the witness's borders must hash to the summary's `faces` / `prev_faces`; the
  verifier rebuilds both boards from them (interior = boundary value, which no payload reads), computes the 8
  payloads with the task's own `outputs` and checks `outputs_root`. With BATCH-5 (`faces` is the proof's
  `d_faces`) and the chain `next.prev_faces = prev.faces`, every payload is the proven board's (and the
  previous proven board's) border. So the beacon checks the whole statement without states.
- Members (shares) still verify from full states; both paths share the same code (`StencilStark::native`).
- Tests (`tests/proofs.rs`, release): honest slots of all four rules verify from witnesses; swapped or repeated
  witnesses fail; a false next board with re-derived roots and summary is rejected by the STARK; an edited
  summary is rejected (mutation-checked: without the root check it verifies). TASK-5:
  `stateless_outputs_root_is_checked` (payloads of another border; a witness border its summary does not digest;
  mutation-checked: without the check it verifies) and
  `a_false_border_with_a_consistent_summary_is_rejected_by_the_stark` (honest board root, a false border with its
  own summary, state root and payloads: every native check passes, the STARK rejects; control: the honest border
  verifies). SimNet stencil STARK and agg scenarios run the beacon's stateless path.

## 6f. Recursion and aggregation (`crates/umis-agg`, S5b + S4; INV-AGG-NB-*, INV-STENCIL-AGG-*)

Details: `docs/zk/aggregation.md` §Native batch leaves.

- The batch leaf is reproved under the EF5 aggregation config (`umis_agg::native::NativeRelation` over
  `StencilBatch::airs()`), then verified in-circuit by `NativeLayer1` with its verifying key pinned (NB-1) and the
  statement `[d_prev, d_halo, d_next, d_faces]` exported (NB-2).
- **INV-STENCIL-AGG-1 (group format):** a commitment's advancing slots of one leaf relation (`LeafKey`: rule, n, k,
  rows per trace row) become `AggHead ‖ m ‖ member addresses ‖ postcard(aggregate)` on the first member and
  `AggRef ‖ keccak(head) ‖ index` on the others (life2d's tags 4/5; stencil plain proofs use 0/1). A single
  advancing slot and hold/birth slots keep `StencilStark` proofs.
- **INV-STENCIL-AGG-2 (verifier):** every member passes `StencilStark::native_claim` (all native checks of
  INV-STENCIL-TASK-1); the verifier derives each statement as `statement(E, next)` from public data and checks
  the aggregate with its own verifier for (relation, member count).
- **INV-STENCIL-AGG-3 (independent trees):** owner trees are built per relation from a boundary-filled leaf; an
  aggregate made with one node's tree verifies with another's; another member count's verifier rejects it.
- **INV-STENCIL-AGG-4 (separate aggregator role, 2026-11-25):** with genesis `agg_lag = L_agg > 0` the zone's
  provers make plain (multi-slot) P100 leaves (`StencilAggBackend::deferred`, `prove_batch`), so a commitment is
  proven within `L` at leaf cost. Aggregator nodes (`NodeConfig::aggregator`, full nodes in SimNet) then build
  one aggregate per proven commitment from their own states (`ProveJob::aggregate` → `aggregate_batch`, off the
  event loop) and gossip it as a proof commitment for the same key. The beacon accepts it while
  `CommitInfo::agg_open`: proven at most `L_agg` slots ago, not yet aggregated, `ProofBackend::is_aggregate` (at
  least one aggregate head; every proof a group head, a reference, or a non-advancing `Native` slot, which has no
  STARK), verified exactly like leaf proofs; it then sets `aggregated` / `agg_root`
  and changes nothing else. A missing aggregate never rolls anything back. Settled commitments keep their
  InputRefs (and their entry) while the window is open, since the aggregate verifies against them; a
  commitment whose InputRefs are gone is rejected, never a panic. SimNet: `stencil-agg-deferred` (aggregators
  wait 4 slots, past settlement: 100 of 116 commitments aggregated in 30 slots, the rest still in their
  window; no aggregate without earlier plain proofs; no rollback) and `stencil-agg-deferred-junk` (aggregator 0
  gossips aggregates with a flipped byte and replays the plain proof commitment as an "upgrade": none reaches
  the chain). Mutation-checked: without the `is_aggregate` check the replay is accepted; clearing InputRefs at
  settlement as before leaves no aggregate on chain.
  **One-member aggregates (2026-12-01):** the aggregator's `aggregate_batch` groups from one advancing slot (its
  layer-1 proof is the aggregate, verified by the owner tree's size-1 node; `parse_group_head_min`), inline
  proving keeps plain leaves for a lone slot. Found on the devnet: with zone slot = beacon slot (or a zone
  waiting for its neighbours' borders) a commitment has one advancing slot plus `Native` ones, and every
  "aggregate" was a re-proved plain leaf that the beacon rightly rejected. SimNet `stencil-agg-deferred` now runs
  zone 0 at 16-tick slots and checks that every zone gets aggregates; `aggregates_verify_across_independently_
  built_trees` covers 1, 2 and 3 members.
  **Devnet findings (2026-12-01, heat 32², 4 validator aggregators, J101):** (1) the owner tree was built under
  the backend's map lock while running rayon-parallel work; a prover-pool thread waiting in it stole another
  aggregate job that asked for the tree, and the node's pool deadlocked (no proofs, every leaf job dropped).
  Trees are now built outside the lock (first insert wins). (2) Every aggregator aggregated every commitment
  and starved the leaf proofs a commitment needs within `L` (4 rollbacks in 4 minutes): native nodes now run
  aggregates on a pool of their own (`UMIS_AGG_THREADS`, default 2), an aggregator runs one aggregate at a
  time, and one full node owns each commitment (rank 0 by `keccak(zone, slot, node)`); the others are
  fallbacks from the middle of the window (`agg_lag/2 + r − 1` slots). (3) **Canonical aggregate
  encoding** (`verify_canonical`, both aggregating backends): P3R's proof bundle carries a copy of its common
  data the verifier does not read, so flipping its bytes still verified; a body must now re-encode to itself
  with that copy replaced by the representative's. Test `aggregate_encodings_are_canonical` (flips every 251st
  and the last 64 bytes; mutation-checked).
- **INV-STENCIL-AGG-5 (pruned archive, 2026-12-01):** once a commitment's aggregate is in a final block, every
  node (`NodeConfig::prune_aggregated`, default on) replaces the proofs of the archived proof commitment that
  first proved it by the aggregate's (`Node::prune_aggregated_proofs`, `BeaconChain::substitute_proofs`): the
  block hash covers only the proof commitment (`proofs_root` over `pc.address()`), so nothing else changes.
  `check_proof_commitment` accepts proofs that do not match their leaves' committed `proof_address` only if the
  envelope's proofs are, as a whole, an aggregate (`is_aggregate`); each is still verified against its leaf's
  statement, and a substituted aggregate's prover is not re-checked for membership (it was where the aggregate
  was included). Soundness rests on that verification, not on the addresses, so syncing nodes check the archive
  as before. Per aggregated LBM 32² slot the archive keeps the aggregate (twice: original and upgrade block)
  instead of the leaf plus the aggregate. SimNet `stencil-agg-deferred`: 68 archived commitments pruned
  in 20 slots (71 MB over all nodes when every commitment has four advancing slots; 3.2 MB in the final
  scenario shape, where most slots wait for borders and are `Native`); a node joining after 20 slots syncs from genesis through them
  and agrees; on a real pruned envelope (with its block's zone commitments applied) the archived form passes,
  a flipped aggregate byte and plain leaf proofs substituted in are rejected. Mutation-checked: rejecting
  substituted proofs stalls the late node at height 1; accepting them unverified lets the flipped aggregate
  pass.
- **INV-STENCIL-AGG-6 (work rewards, 2026-12-01):** genesis `proof_reward` and `agg_reward` (default 0, off;
  omitted from the genesis JSON then) are issued when a proof commitment is applied: `proof_reward` to the signer
  of the one that proves a commitment, `agg_reward` to the signer of its aggregate (`BeaconState::issued` counts
  them). The recipient is `pc.signer`, covered by the block hash, never a prover read from the proof bytes, which
  a pruned archive replaces (AGG-5): a syncing node computes the same balances. SimNet `stencil-agg-deferred` runs
  with 3 / 2: `issued` equals the rewards the included proof commitments earn, an aggregator holds its reward,
  and the late syncer agrees on the state. Mutation-checked: not counting `issued` fails the run.
  The amounts are an economics decision (owner); nothing enables them by default. **Open before enabling
  `agg_reward`:** an aggregate does not bind its aggregator (the recursive proof's statement is the leaves'),
  so any full node can re-sign a gossiped aggregate as its own proof commitment and race for the reward; bind
  the aggregator into the aggregate (e.g. a public input) or pay by a commit-reveal. Leaf proofs bind their
  prover (`identifies_prover`), but the reward goes to the proof commitment's signer, so the same applies to
  `proof_reward` between the provers of one zone.
- Genesis: `stark_config_id = koalabear-agg` (P100 single leaves, J101 aggregates) or `koalabear-agg-test`.
- Tests: `umis-agg/tests/native.rs`, `tests/stencil_backend.rs`, `src/stencil.rs`; SimNet `stencil-agg`,
  `stencil-agg-lbm`, `stencil-agg-junk`.

## 7. Required negative tests (`src/tests.rs`, `--release`; each mutation-checked)

| test | the only check that rejects it |
|---|---|
| `false_claims_are_rejected` (false output with recomputed digests; false prev, false halo) | rule constraints, digests |
| `a_padding_cell_must_stay_valid` | RULE-1 (`eval_state`) |
| `digest_columns_are_bound_to_the_cells` | DIG-1 limb constraints |
| `the_sponge_state_is_the_multiplexed_permutation` | DIG-2 multiplexer |
| `the_sponge_chain_cannot_restart` | DIG-3 transition |
| `tampered_digest_columns_are_rejected` | DIG-2/3 incl. the first-row zero |
