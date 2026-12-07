# Plan: optimistic execution + sampled STARKs (2026-12-05, not built)

Goal: bring the network's proving overhead from ~170–1,400× native (every slot proven) toward ~1× by proving
only a random fraction `q` of commitments, and relying on re-execution fault proofs for the rest.

## What exists today (the lab shows both paths)

- **Re-execution + fault proofs:** every full node re-executes every zone block; a bad transition is reported
  (fault kinds 0 invalid transition, 1 non-causal input, 2 equivocation), the minter is slashed, the zone and its
  consumers roll back. In the lab every forgery was caught within 1–4 generations.
- **STARK obligation:** every commitment must be proven within `L` beacon slots or it is rolled back
  (`MissingProof`). This is what makes the beacon stateless (N5): it checks proofs, not states.

## Proposal

1. Genesis `proof_sample_ppm` (`q`; 1,000,000 = today). After a commitment for commit slot `e` is included, the
   beacon seed of slot `e + 1` (unknown when the minter committed) selects it with probability `q`:
   `sampled(z, e) = H(seed_{e+1} ‖ z ‖ e) < q · 2^256`.
2. Sampled commitments: unchanged (proof within `L`, else `MissingProof`).
3. Unsampled commitments: a new status `Unsampled`, settled after a challenge window `C` beacon slots if no fault
   is proven against them. Fault proofs (re-execution evidence) stay valid for `C` slots.
4. Provers prove only sampled commitments; aggregators aggregate only proven ones (checkpoints, `agg_every`).
5. Full nodes keep states for `C` slots (data availability for re-execution: `zone_keep_slots ≥ C·k`).

## Probabilities

Let `N` = full nodes that re-execute a zone, each honest and online with probability `h`; `q` = sampling rate;
`f` = forged commitments an attacker tries.

| event | probability | example |
|---|---|---|
| no honest re-executor sees the zone | `(1 − h)^N` | h = 0.5: N = 8 → 0.39 %; N = 16 → 1.5·10⁻⁵; N = 32 → 2·10⁻¹⁰ |
| a forgery escapes sampling | `1 − q` | q = 1 % → 99 %; q = 10 % → 90 % |
| a forgery finalizes (both fail) | `(1 − q)(1 − h)^N` | q = 1 %, h = 0.5, N = 16 → 1.5·10⁻⁵ per attempt |
| f forgeries all escape sampling | `(1 − q)^f` | q = 1 %: f = 100 → 37 %; f = 460 → 1 % |
| expected stake lost per forgery | `≥ (q + (1−q)(1−(1−h)^N)) · slash` | ≈ slash when N is large |

**Deterrence (sampling alone):** a rational attacker forges only if `gain > q · slash`, so with `q = 1 %` the
slashable stake must exceed **100×** the value of one forged slot. Re-execution makes detection nearly certain
(`1 − (1−h)^N`), so in practice the stake only has to exceed the gain.

**What sampling cannot give:** soundness against a coalition that controls every re-executor of a zone *and* is
lucky with sampling: then a false state finalizes and everything downstream builds on it. With every slot proven
(`q = 1`) that is impossible (≥ 100 proven bits). So `q < 1` trades the cryptographic guarantee for an
**honest-minority (1-of-N) + data-availability assumption**, like optimistic rollups.

## Costs and trade-offs

| | every slot proven (today) | sampled, q = 1 % |
|---|---|---|
| proving cost | 170–1,400× native | ~2–14× native (+ re-execution ~20× per watcher, already paid today) |
| finality | `L` slots (proof) | `C` slots (challenge window; C ≥ time for a fault proof, ~4–8 slots) |
| beacon | stateless (checks proofs) | must trust "no fault in C": light clients need the 1-of-N assumption |
| security | ≥ 100 proven bits | `(1−q)(1−h)^N` per forgery + slashing economics |
| data availability | states not needed by the beacon | states must stay retrievable for `C` slots |

Grinding: the selecting seed is the next beacon slot's; a proposer can bias it by one bit (withhold its block).
Use the seed of `e + 2`, or a VRF, if that matters.

## Work (estimate)

| step | days |
|---|---|
| genesis `proof_sample_ppm`, selection function, tests | 0.5 |
| beacon: `Unsampled` status, settlement after `C`, interplay with rollback / aggregation / pruning | 1.5–2 |
| duties: prove only sampled; keep states `C` slots | 0.5–1 |
| SimNet: unsampled forgery caught by fault proof; colluding watchers (documents the residual risk); sampling statistics; mutation checks | 2 |
| lab: `q` setting, "unsampled" trust colour, "collusion" attack (forge with every other re-executor offline) | 1 |
| spec invariants (INV-SAMPLE-*), economics note | 0.5 |
| **total** | **≈ 6–8 days** |

Recommendation: keep `q = 1` as the default (the cryptographic guarantee), make `q` a genesis knob, and use
`q < 1` only for worlds whose value per slot is small relative to stake.
