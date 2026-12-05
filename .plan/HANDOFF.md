# Session handoff (state after the S5b/S4/speed/Gray–Scott/S6 session, 2026-11-22)

Read this first after a context reset, then **`NEXT.md` (the detailed work plan)** and `ROADMAP.md` (goals,
status, history) and, before touching proof code,
`docs/zk/README.md` → `docs/zk/air-spec.md` / `docs/zk/life2d-air-spec.md` (CLAUDE.md rule).

## Where things are

| What | Where |
|---|---|
| Next steps, goals, schedule | `.plan/ROADMAP.md` |
| Original design (milestones M0–M8, done) | `.plan/simunation-poc-plan.md` |
| As-built architecture | `docs/ARCHITECTURE.md` |
| ZK knowledge base, open-issue table, decisions | `docs/zk/README.md` |
| Water AIR invariants (`INV-*`) | `docs/zk/air-spec.md` |
| Life AIR invariants (`INV-LIFE-*`), P100 security table, shape envelope | `docs/zk/life2d-air-spec.md` |
| Aggregation design and numbers | `docs/zk/aggregation.md` |
| FRI parameter theory and presets | `docs/zk/notes/fri-soundness-foundations.md` |
| Plonky3 / P3R API guide, phase checklists | `docs/zk/notes/plonky3-implementation-guide.md` |
| Protocol proof flow (shares, proof commitments, beacon) | `docs/zk/research/protocol-proof-flow.md` |
| GPU prover | `docs/gpu.md` |
| Life task, benchmarks, demo | `docs/life2d.md` |
| Security calculator probe (untracked, ours) | `tmp/zk-research/secprobe/src/main.rs` (env switches `LIFE`, `LIFEGRID`, `LIFEB`, `FINAL`, `RECUR`, `RECUR2`, `EF5`) |

## Code map (proof-related)

- `crates/umis-stark/src/config.rs`: `FriPreset::{P100, Benchmark, Test}`, configs `goldilocks`, `koala_bear`
  (Poseidon2), `koala_bear_keccak` (Keccak Merkle + `HybridChallenger`, GPU grinder hook).
- `crates/umis-stark/src/security.rs`: `ProofShape`, `proven_udr_bits(preset, shape)` (EF4), `proven_bits(fri,
  Field::{Ef4,Ef5}, Regime::{UniqueDecoding,Johnson}, shape)`, `TARGET_BITS = 101`.
- `crates/task-water3d/src/{lib.rs,air.rs}`: water task + AIR; `decode_cells`/`VAL_RANGE` (INV-CANON-1), shift ≤ 14.
- `crates/task-life2d/src/{lib.rs,shape.rs,air.rs,air/gpu.rs,air/tests.rs}`: life task, shape envelope (`MIN/MAX_*`),
  AIR, `MAX_BATCH = 32`, GPU prover glue, tests (`LIFE_PRESET=p100`, `LIFE_HASH=keccak` switches).
- `crates/umis-gpu`: generic GPU-resident prover (`prover.rs`, JIT `jit.rs`, `resident.rs` + `cuda/*.cu`, `pow.rs`).
- `crates/umis-agg`: aggregation over EF5 (`AggParams::{J101,U101,TEST}`, `config`, per-claim `leaf`/`layer1`/`aggregate`,
  claim-independent `digest_leaf` + reusable `Layer1Owner`/`AggOwner`, `Recursive::{verify,timing}`, `recursive_shape`),
  `tests/agg.rs`, `examples/agg_bench.rs` (`DIGEST=1`).
- `crates/task-life2d/src/air/digest.rs` (+ `digest_tests.rs`): claim-independent digest AIR (three inline Poseidon2 sponges).
- `crates/task-stencil`: generic local-rule zone task (`lib.rs` params/state/decide, `air.rs` StencilStark backend,
  `init.rs` genesis boards, `render.rs` pictures, `devnet.rs`), `tests/{global,proofs}.rs`, `examples/world.rs`.
- `crates/umis-stencil`: generic local-rule AIR framework (`lib.rs` Rule/Spec/Grid/Shape, `air.rs` StencilAir + digests,
  `poseidon.rs` Poseidon2 columns, `life.rs` toy rule, `tests.rs`).
- `crates/umis-agg/src/backend.rs` (+ `tests/backend.rs`): aggregating life backend and the shared owner tree
  (`AggTree`) and group helpers; wired in `umis-tasks::backend_for` (native only).
- `crates/umis-agg/src/native.rs` (+ `tests/native.rs`): layer 1 over native batch leaves (`NativeRelation`,
  `NativeLayer1`, VK pin, statement export). `src/stencil.rs` (+ `tests/stencil_backend.rs`): `StencilAggBackend`.
  `examples/stencil_agg_bench.rs`.
- `vendor/p3r-*.patch` + `scripts/vendor-p3r.sh`: local P3R patches; `vendor/plonky3-recursion` is gitignored and
  built by the script (check.sh runs it). The workspace `[patch]` points P3R's crates there.
- `crates/umis-stencil/src/{batch.rs (new_multi), grayscott.rs}`; `crates/task-stencil/src/summary.rs` (state
  summaries, witnesses, S6); `crates/umis-proof/src/group.rs` (group proof format).
- `crates/umis-core/src/genesis.rs`: `insecure_proofs`, `SECURE_STARK_CONFIGS`.
- `crates/umis-protocol/src/node/{mod.rs,duties.rs}`: pools (`pc_pool`, `pc_trusted`, `pc_alts`, `zc_awaiting`),
  `check_pc`, `check_pc_candidates`, `evict_pc`, junk adversary; `zone/engine.rs`: `trusted` shares, `ShareVerdict`;
  `beacon/state.rs`: `check_proof_commitment`, `awaits_proof`, `with_pending`, `with_zone_commitments`.
- `crates/umis-simnet/src/scenarios.rs`: scenarios incl. `junk-proofs`, `junk-proofs-l0`, `life-stark-junk`, `life-stark-l0`.

## How to build, test, verify

- Gate (must pass before every commit; check `echo $?` or the last line `all checks passed`, not a wrapper's status): `scripts/check.sh` (fmt, clippy -D warnings, native tests; native only since
  2026-11-22). `WITH_WASM=1` adds the frozen browser build. Takes about 10–20 min; run with `CARGO_BUILD_JOBS=8`.
- STARK tests in release (CLAUDE.md): `cargo test --release -p task-water3d --features stark`,
  `cargo test --release -p task-life2d --features stark` (and with `LIFE_PRESET=p100`, `LIFE_HASH=keccak`).
- GPU: `UMIS_GPU=3090 cargo test --release -p umis-gpu --features cuda` and `-p task-life2d --features cuda`
  (run GPU tests with `-- --test-threads=1` if the JIT warns about an invalid device context; it then interprets,
  still correct). Throughput: `examples/gpu_throughput` (`PRESET=benchmark` for the old preset), profile with
  `UMIS_GPU_PROFILE=1`.
- Aggregation: `cargo test --release -p umis-agg`; bench `PARAMS=j101|u101 cargo run --release -p umis-agg --example agg_bench -- 64,1,4,2 256,1,8,3`.
- SimNet sweep: `cargo build --release -p umis-simnet && target/release/umis-simnet --scenario all --seeds 5 --slots 60 --threads 10`
  (26 scenarios × 5 seeds, about 11 min at 6 threads with the aggregation scenarios; last result 130/130 OK, 2026-11-21).
- Security numbers: always `umis_stark::security` or the secprobe; never `queries × log_blowup + PoW`.
- Mutation-check every new negative test (disable the check, see the test fail, restore). Soundness tests must
  reject in the **verifier in release mode**; a debug-build prover panic is not a rejection, and tests must also
  pass in debug (check.sh runs debug), so adversarial proofs must be satisfiable traces.

## Machine and environment quirks

- Rust is pinned in `rust-toolchain.toml` (1.100.0, same as CI). New stable releases add lints that `-D warnings`
  turns into errors (1.100 broke CI on 2026-11-24); bump deliberately and run the gate.
- 16 cores, shared with other users' jobs (load often 5–40): use `-j 8`, compare benchmarks back to back.
- GPUs: RTX A6000 (index 0) and RTX 3090 Ti (index 1), both shared; `UMIS_GPU=3090` / `A6000` selects by name.
  Driver CUDA 13.2 < toolkit 13.5: NVRTC compiles straight to CUBIN (sm_86); PCIe link runs at about 2 GB/s.
- Devnet HTTP port 8080 is taken: use `HTTP=127.0.0.1:18431`. Chrome: `/usr/bin/google-chrome`.
- `tmp/zk-research/` is untracked: papers, upstream clones (`src/`: read only, never build or run), secprobe (ours).
- Plonky3-recursion is a git dependency of `umis-agg` at rev `3a69ba61f713c8400b14eb3d8f0e52caa13512c7`, built
  from `vendor/plonky3-recursion` (pristine checkout under `~/.cargo/git/checkouts/plonky3-recursion-*/3a69ba6`
  plus `vendor/p3r-*.patch`). Read the API in the vendored copy.
- Branch `life2d-gpu-demo`; main branch for PRs is `nu`. Nothing pushed.

## Conventions

- Cite `INV-*` ids in commits and tests for proof changes; add new ids to the spec docs.
- Commit messages end with the attribution lines the harness supplies (Co-Authored-By + Claude-Session).
- Commit only when the owner asks (so far: "commit and continue" for every step).
- Owner prefers short, terse replies (caveman lite mode), but explanations must stay intuitive for a non-ZK reader.
- Ask before: pushing, posting upstream issues, adding new external dependencies (the sandbox blocks unapproved
  git dependencies).

## Decisions made (do not reopen without a reason)

100 proven bits (not 128) · P100 for leaves verified natively · L = 0 allowed with STARKs · Plonky3 `=0.9.0-rc.2` ·
P3R pinned `3a69ba6` · aggregation over KoalaBear⁵ (EF4 recursive layers cap at 93–96 bits) · J101 (Johnson) as the
aggregation default because it is ~1.6× faster with half-size proofs; U101 kept · GPU FRI not built (≤ 3 % gain) · P2 dual state roots (keccak BMT kept, Poseidon2 digest added; 2026-11-21) ·
aggregation leaves use one strip per zone (2026-11-21) · local P3R patches OK (2026-11-22) · local p3-batch-stark degree-cache patch OK (2026-11-23) · J101 = 60 queries ·
`koalabear-agg` is a secure config · stencil beacon fully stateless incl. `outputs_root` (S6b `d_faces`, 2026-11-24). · LogUp budget up to `blowup + 1` and layer-1 Horner packing 8 (2026-11-25) · archives replace aggregated leaf proofs by the
aggregate (INV-STENCIL-AGG-5) · work rewards exist but default to 0, amounts are the owner's call and `agg_reward` needs aggregator binding first
(AGG-6) · layer-1 round 2 (narrower LBM leaf) measured, not built (2026-12-01) · minters keep their own output bundles (bug fix,
2026-12-05) · the lab uses full nodes as provers (no members) and an honest observer `p0`.

## Owner constraint (2026-11-21)

life2d and water3d are frozen toys; build a generic local-rule (stencil) framework with fast toy examples. See
ROADMAP §0. **Native only** (2026-11-22): no browser participants; new code need not build for wasm. Simulation
fit and the degree intuition: `docs/simulation-fit.md`.

## Fluid Lab (2026-12-05)

`crates/umis-lab` + `docs/lab.md`: interactive LBM world on SimNet with real STARK provers, attacks, ledger, rewind,
web dashboard (`cargo run --release -p umis-lab`, port 18432). Kill it by name with `pgrep -x umis-lab` (a `pkill -f`
pattern also matches the calling shell). Screenshots: headless Chrome via `web/node_modules/playwright` with
`executablePath: /usr/bin/google-chrome` (the Chrome extension is not connected here).

## Next action

Follow `.plan/NEXT.md` (item 9 is the 2026-12-01 session). Done 2026-12-01: pruned archive (AGG-5), work rewards (AGG-6,
off), shallow water (toy 5, `--rule shallow`), CI in three parallel parts, and a devnet run with aggregators that found
and fixed four bugs (one-member aggregates, a prover-pool deadlock, aggregation starving leaf proofs, malleable
aggregate bytes). Open: bind the aggregator into aggregates before any reward is enabled; aggregation throughput under
load (owners fall behind, fallbacks duplicate); GPU LDE/quotient on the device after the PCIe links are fixed (A6000
reports Gen 1, the 3090 Ti is in a Gen 3 ×4 slot). GPUs are shared with other projects: check `nvidia-smi` and wait
for an idle card before measuring. `docs/stencil.md` describes what exists and how to try it.
