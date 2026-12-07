# UMIS Fluid Lab (`crates/umis-lab`)

An interactive lab: one **lattice Boltzmann** world (D2Q9, the `lbm` stencil rule) split into zones, run by an
in-process network of **full-node provers** that mint, prove, re-execute and finalize every zone slot, with a web
dashboard to watch it, attack it, and step back through it.

```sh
cargo build --release -p umis-lab
target/release/umis-lab                     # STARK (test FRI preset), 6×4 zones of 32², 8 provers, 8 threads
target/release/umis-lab --proof p100        # ≥ 100 proven bits, about 3× slower
target/release/umis-lab --proof mock        # protocol only (no STARKs), ~2 generations per second
# open http://127.0.0.1:18432  (--port, --host to change)
```

Headless (benchmarks, CI): `LAB_SCENARIO=tour target/release/umis-lab --proof mock --headless 80` prints a line per
generation and the attack ledger at the end.

## What runs

| piece | what it is |
|---|---|
| world | `--region x,y` zones of `--n` cells (default 6×4 of 32² = 192×128 cells), the "lab scene" genesis pattern: a meandering jet and two vortex dipoles that crash into it (`task_stencil::lab`, pattern `2 \| preroll << 8`); `--preroll` generations (default 300) are evolved natively before genesis so the flow is developed |
| network | `umis_simnet::Sim` with `members_per_zone = 0` and `--provers` full nodes (default 8): every one follows every zone, mints when it ranks first, proves the commitments it makes, re-executes everyone's blocks and validates the beacon chain. `p0` is the honest observer the dashboard reads |
| provers | a rayon pool of `--threads` workers (≤ 8) runs every proving job and share check in parallel; results are delivered at their deterministic simulated times, so runs replay exactly |
| clock | one step = one zone slot = one generation; 4 zone slots per beacon slot; a commitment must be proven within `--proof-lag` beacon slots |
| reference | the engine also evolves the whole world monolithically; every zone's live board is compared cell by cell (**divergence**, always 0 on the honest view) |
| memory | nodes drop block bodies one slot after finality (`NodeConfig::body_keep_slots`); zone execution is memoized across the shared `Ctx` (`Ctx::with_exec_memo`); a bounded prove cache (`--cache-gb`, default 6) serves rewinds |

Measured on the shared 16-core machine (load 13–20 from other jobs), default world: mock ≈ 0.35 s per generation and
0.7 GB; STARK test preset ≈ 4–7 s per generation (24 leaf proofs per beacon slot; slots where the network waits for
proofs take 10–17 s, the others 0.3 s), RSS flat at ≈ 14 GB with two proving lanes (it climbed past 20 GB when every
queued job ran at once). P100 is about 3× the test preset.

## The dashboard

- **World** (centre): the flow in five layers: **vorticity** (warm anticlockwise, cool clockwise),
  **speed**, **density** (pressure: sound waves and vortex cores), **trust** (each zone tinted by how far its live
  board is ahead of its proof) and **divergence** (cells that differ from the reference). Overlays: zone grid and
  labels (`z8 · g120`), **tracers** (particles carried by the velocity field, ×55 speed so slow flows stay
  visible), **halo exchange** (blue glows on shared borders when neighbours advance and swap their borders),
  **adversary claims** (a rogue prover's rejected board drawn in violet over its zone). Hovering shows the
  **D2Q9 lens**: the nine populations of the cell as arrows (amber above rest equilibrium, blue below), density
  and velocity. Clicking selects the zone (attack target, Inspector).
- **Ledger** (bottom): zones × generations, each cell coloured by trust: proven, in the normal pipeline,
  proof late, beyond the proof lag, diverged, contested; markers for attacks ◆, rollbacks ▼, faults ●, slashes ✓,
  failed proofs ✗. Drag to scrub; ◀ ▶ step frames; **▶ history** replays recorded frames at 4–24 fps; **● live**
  follows the newest frame; **⟲ rewind network here** rebuilds the network at that frame (see below).
- **Network** tab: world numbers (generation, slots proven everywhere, max unproven slots, final beacon slot,
  divergence) and one card per prover: proving job and its age, proofs made/failed, average proving time, blocks
  minted, stake (slashing shows), adversary tags.
- **Attacks** tab: the catalogue, scenario playlists and the **attack ledger** (each injection followed from
  *armed* → *active* → *detected* → *recovered*, or *absorbed* when it left no trace, with the evidence).
- **Inspector**: the selected zone (live slot, minter, committed/proven/settled, trust), a sparkline of its
  unproven slots over time (dashed line: the proof lag), and the selected cell's populations.
- **Log**: every event, filterable, click to jump.
- **⚙ New world**: region, zone size, proof mode, provers, threads, pre-roll, proof lag, seed, with a cost
  estimate.

Keys: space run/pause, `s` one generation, ← → frames, `l` live.

## Attacks and faults

| attack | target | what the network does (seen in the lab) |
|---|---|---|
| **Fake physics** | zone | the next minter paints a vortex into its board and re-derives every root and output (`Adversary::tamper`, a consistent lie). Every other prover re-executes, reports the invalid transition, the beacon slashes the minter and rolls the zone (and the zones that consumed its border) back; the reference never diverges on the honest view, the claim shows as a violet ghost |
| Garbled state root | zone | fault evidence, slash, rollback |
| Non-causal input | zone | fault (kind 1), slash |
| Equivocation | zone | double-signing evidence, slash |
| Withhold proofs | zone | every prover refuses the zone's commitments for `L + 2` beacon slots (`Adversary::withhold_range`): `MissingProof` rollback, then recomputed and proven. Withholding a single commitment is not enough here: a later commitment's proof covered it (seen in the lab) |
| Junk proof flood | prover | every junk proof fails verification; no rollback |
| Corrupted shares | prover | dropped by receivers' share checks |
| Slow prover link | prover | its messages arrive two beacon slots late for 32 generations; fallbacks cover |
| Crash / restore prover | prover | fallback minters and provers take over |
| Network split / heal | — | finality stalls until healed |

Playlists: **Guided tour** (fake physics, withheld proofs, junk flood, crash, equivocation, restore), **Forgery
gauntlet**, **Prover outage**, **Network split**, **Spam storm**. Forgeries are accepted from generation 8 (every
prover in sync); a forgery whose minter loses its slot to a fallback is retargeted automatically.

## Rewind

Every command (attack, fault, scenario step) is logged with the step it was applied before. **Rewind** to frame
*f* rebuilds the network from genesis with the same seed and replays the logged commands up to *f* (proofs come
from the prove cache; proving and verification results are content-addressed), drops the later frames and the
later commands, and pauses: a fork. Replays are deterministic: a frame rebuilt this way is byte-identical to the
original (checked: rewind 30 → 20, replay to 27, identical field).

## API

`GET /api/meta` (world, nodes, catalogue, scenarios), `/api/status`, `/api/frames?from=&to=` (JSON frames: zones,
nodes, events, attack ledger), `/api/field/{i}` (i16 LE ρ−1, u_x, u_y per cell, units 2⁻¹⁵), `/api/diff/{i}`,
`/api/ghost/{i}`, `/api/cell/{i}?x=&y=` (the nine populations); `POST /api/control` with `{"op": "play" | "pause" |
"step" (count) | "speed" (ms) | "rewind" (frame) | "reset" (config) | "inject" (attack: kind, zone, node) |
"scenario" (name)}`.

## Settings for speed (2026-12-07)

`--slots-per-commit 8` (default) proves 8 generations per leaf: zone slots stay 4 ticks and the beacon slot is
`4 × slots` ticks (halving the zone slot instead made the 125 ms minting windows race the 20–120 ms latency:
forks, cross-link rollbacks). `--n 126` fills the 64-row trace (leaf P100 per cell 0.31 → 0.047 ms with 8 slots,
`NEXT.md` item 12). The pool threads have 64 MB stacks (126² traces overflowed 2 MB), the process runs with
`MALLOC_ARENA_MAX=2` (re-exec), and P100 proves one leaf at a time. P100 still needs **> 40 GB**: every in-process node keeps
its own copy of each proof commitment (8-slot 126² proofs are ~170 MB), growing ~17 GB per proving burst to ~56 GB
on 3×2 zones of 126² with 8 provers (measured 2026-12-07; block bodies now drop right behind the head, engines prune
every step; the rest sits in per-node proof pools). Use the test preset for big worlds, or P100 with ≤ 4 provers
and few zones. A real node holds one copy.

## Found while building it

- **Lab scene instability → out-of-regime truncation** (fixed, stencil-spec TASK-6): scaling the scene with the
  world raised the Reynolds number until the explicit scheme blew up; populations wrapped and `encode_state`
  truncated them, a state every node agreed on but no STARK could prove. The scene now keeps fixed feature sizes
  (stable 1,500 generations on 192×128 … 504×252), and the task refuses steps outside the provable regime.

- **Minters did not keep their own output bundles** (fixed, `Node::mint`): gossip never returns to its sender, so a
  node minting a zone and then a neighbouring zone consumed a stale input and the neighbour held. With full nodes as
  minters an honest world advanced about every other slot (regression test
  `full_node_minters_advance_every_slot`: generation 2 after 41 slots without the fix). This is likely also the
  devnet's "most slots are Native" finding (stencil-spec AGG-4).
