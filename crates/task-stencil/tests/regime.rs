//! A step that leaves the rule's provable regime is refused, never wrapped and truncated into a
//! state every node agrees on but no STARK can prove (`ZoneTask::check_step`).

use std::collections::BTreeMap;
use task_stencil::devnet::default_rule;
use task_stencil::{State, Stencil2d, StencilParams, encode_state};
use umis_core::Hash;
use umis_stencil::Grid;
use umis_stencil::lbm::{Lbm, U};
use umis_task::{DynZoneTask, TaskAdapter};

fn params() -> StencilParams {
    StencilParams {
        point: [0, 0, 0],
        rule: default_rule("lbm").expect("lbm"),
        n: 16,
        gens: 1,
        slot_ticks: 4,
        genesis_region: [1, 1],
        rows_per_trace_row: 2,
        pattern: 1,
    }
}

fn step(grid: Grid) -> umis_task::Result<Vec<u8>> {
    let p = params();
    let inst = TaskAdapter::<Stencil2d>::new()
        .instantiate(&borsh::to_vec(&p).expect("params"), &Hash::default())
        .expect("instance");
    let s = State { born: true, generation: 0, birth: 0, next_slot: 0, start_slot: 0, grid: grid.clone(), prev: grid };
    inst.step(&encode_state(&p, &s), &BTreeMap::new(), 0)
}

#[test]
fn an_in_regime_step_advances() {
    assert!(step(Grid::filled(16, 16, &Lbm::equilibrium(U, (100, 0)))).is_ok());
}

#[test]
fn a_step_out_of_the_regime_is_refused() {
    // |m_x| ≥ 512 in one cell: streaming makes the neighbourhood unprovable.
    let mut g = Grid::filled(16, 16, &Lbm::equilibrium(U, (0, 0)));
    g.cell_mut(8, 8).copy_from_slice(&Lbm::equilibrium(U, (600, 0)));
    let err = step(g).expect_err("refused");
    assert!(err.to_string().contains("provable regime"), "{err}");
}
