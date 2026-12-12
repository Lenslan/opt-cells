use crate::aig::cuts::{
    dedup_and_drop_dominated, merge_scored_cuts, prune_by_buckets, Cut, ScoredCut, CUTS_PER_K,
    MAX_K,
};
use crate::aig::{Aig, NodeId, NodeKind, Tt64};
use crate::match_npn::{InputMapping, NpnLibIndex};

#[derive(Debug, Clone)]
pub struct BestChoice {
    pub cost: u32,
    /// Index into the cuts vector for the node.
    pub cut_index: usize,
    pub mapping: InputMapping,
    /// True if this "best" was achieved by computing the opposite polarity + adding an INV cell.
    pub via_inv: bool,
}

#[derive(Debug)]
pub struct Phase1Result {
    pub best_pos: Vec<Option<BestChoice>>,
    pub best_neg: Vec<Option<BestChoice>>,
}

const INF: u32 = u32::MAX / 4;

fn inv_mapping_sentinel() -> InputMapping {
    InputMapping {
        cell_id: crate::frontend::library::CellId(u32::MAX),
        n_inputs: 0,
        pin_perm: [0; 6],
        input_negation: 0,
        output_negation: false,
    }
}

struct NodeBest {
    cost_pos: u32,
    cost_neg: u32,
    best_pos: Option<BestChoice>,
    best_neg: Option<BestChoice>,
}

impl NodeBest {
    fn new() -> Self {
        NodeBest {
            cost_pos: INF,
            cost_neg: INF,
            best_pos: None,
            best_neg: None,
        }
    }

    fn evaluate_cut(
        &mut self,
        cut: &Cut,
        cut_index: usize,
        idx: &NpnLibIndex,
        cost_pos: &[u32],
        cost_neg: &[u32],
    ) {
        let mappings = idx.matches(cut.tt.0, cut.k());
        for m in mappings {
            let mut leaves_total: u32 = 0;
            let mut feasible = true;
            for (leaf_pos, &leaf) in cut.leaves.iter().enumerate() {
                let want_negated = (m.input_negation >> leaf_pos) & 1 == 1;
                let leaf_cost = if want_negated {
                    cost_neg[leaf.0 as usize]
                } else {
                    cost_pos[leaf.0 as usize]
                };
                if leaf_cost >= INF {
                    feasible = false;
                    break;
                }
                leaves_total = leaves_total.saturating_add(leaf_cost);
            }
            if !feasible {
                continue;
            }
            let total = leaves_total.saturating_add(1);
            if !m.output_negation {
                if total < self.cost_pos {
                    self.cost_pos = total;
                    self.best_pos = Some(BestChoice {
                        cost: total,
                        cut_index,
                        mapping: m,
                        via_inv: false,
                    });
                }
            } else if total < self.cost_neg {
                self.cost_neg = total;
                self.best_neg = Some(BestChoice {
                    cost: total,
                    cut_index,
                    mapping: m,
                    via_inv: false,
                });
            }
        }
    }

    fn apply_via_inv(&mut self, has_inv: bool) {
        if !has_inv {
            return;
        }
        // Consider "compute positive + INV" route for negative.
        if self.cost_pos < INF {
            let inv_cost = self.cost_pos.saturating_add(1);
            if inv_cost < self.cost_neg {
                self.cost_neg = inv_cost;
                self.best_neg = Some(BestChoice {
                    cost: inv_cost,
                    cut_index: usize::MAX,
                    mapping: inv_mapping_sentinel(),
                    via_inv: true,
                });
            }
        }
        // Consider "compute negative + INV" route for positive (e.g. !MUX4 or NAND2 + INV).
        if self.cost_neg < INF {
            let inv_cost = self.cost_neg.saturating_add(1);
            if inv_cost < self.cost_pos {
                self.cost_pos = inv_cost;
                self.best_pos = Some(BestChoice {
                    cost: inv_cost,
                    cut_index: usize::MAX,
                    mapping: inv_mapping_sentinel(),
                    via_inv: true,
                });
            }
        }
    }
}

pub fn run(aig: &Aig, cuts: &[Vec<Cut>], idx: &NpnLibIndex, has_inv: bool) -> Phase1Result {
    let n = aig.num_nodes();
    let mut best_pos: Vec<Option<BestChoice>> = vec![None; n];
    let mut best_neg: Vec<Option<BestChoice>> = vec![None; n];
    let mut cost_pos: Vec<u32> = vec![INF; n];
    let mut cost_neg: Vec<u32> = vec![INF; n];

    for idx_n in 0..n {
        match &aig.node(NodeId(idx_n as u32)).kind {
            NodeKind::Const0 => {
                cost_pos[idx_n] = 0;
                cost_neg[idx_n] = 0;
                continue;
            }
            NodeKind::PrimaryInput { .. } => {
                cost_pos[idx_n] = 0;
                // A complemented primary input must be produced by a real INV cell.
                if has_inv {
                    cost_neg[idx_n] = 1;
                    best_neg[idx_n] = Some(BestChoice {
                        cost: 1,
                        cut_index: usize::MAX,
                        mapping: inv_mapping_sentinel(),
                        via_inv: true,
                    });
                }
                continue;
            }
            NodeKind::And2 { .. } => {}
        }

        let mut nb = NodeBest::new();
        for (cut_index, cut) in cuts[idx_n].iter().enumerate() {
            if cut.leaves.len() == 1 && cut.leaves[0].0 as usize == idx_n {
                continue;
            }
            nb.evaluate_cut(cut, cut_index, idx, &cost_pos, &cost_neg);
        }
        nb.apply_via_inv(has_inv);
        cost_pos[idx_n] = nb.cost_pos;
        cost_neg[idx_n] = nb.cost_neg;
        best_pos[idx_n] = nb.best_pos;
        best_neg[idx_n] = nb.best_neg;
    }

    Phase1Result { best_pos, best_neg }
}

/// Integrated cost-aware priority-cut enumeration and Phase 1 DP.
///
/// Every merged non-dominated cut at a node is evaluated against `idx` *before*
/// pruning the node's propagated cut set for ancestors, ensuring large library cells
/// (e.g. 6-input MUX4) are never lost to cut-count truncation while keeping ancestor
/// propagation fast and focused on lowest-leaf-cost cuts per cut size.
pub fn run_with_priority_cuts(
    aig: &Aig,
    idx: &NpnLibIndex,
    has_inv: bool,
) -> (Vec<Vec<Cut>>, Phase1Result) {
    let n = aig.num_nodes();
    let max_k = idx.max_inputs().min(MAX_K);

    let mut prop_cuts: Vec<Vec<ScoredCut>> = (0..n).map(|_| Vec::new()).collect();
    let mut final_cuts: Vec<Vec<Cut>> = (0..n).map(|_| Vec::new()).collect();
    let mut best_pos: Vec<Option<BestChoice>> = vec![None; n];
    let mut best_neg: Vec<Option<BestChoice>> = vec![None; n];
    let mut cost_pos: Vec<u32> = vec![INF; n];
    let mut cost_neg: Vec<u32> = vec![INF; n];

    for idx_n in 0..n {
        let id = NodeId(idx_n as u32);
        match &aig.node(id).kind {
            NodeKind::Const0 => {
                let c = Cut {
                    leaves: vec![id],
                    tt: Tt64::ZERO,
                };
                prop_cuts[idx_n].push(ScoredCut {
                    cut: c.clone(),
                    volume: 0,
                });
                final_cuts[idx_n].push(c);
                cost_pos[idx_n] = 0;
                cost_neg[idx_n] = 0;
            }
            NodeKind::PrimaryInput { .. } => {
                let c = Cut {
                    leaves: vec![id],
                    tt: Tt64(0x2),
                };
                prop_cuts[idx_n].push(ScoredCut {
                    cut: c.clone(),
                    volume: 0,
                });
                final_cuts[idx_n].push(c);
                cost_pos[idx_n] = 0;
                if has_inv {
                    cost_neg[idx_n] = 1;
                    best_neg[idx_n] = Some(BestChoice {
                        cost: 1,
                        cut_index: usize::MAX,
                        mapping: inv_mapping_sentinel(),
                        via_inv: true,
                    });
                }
            }
            NodeKind::And2 { l, r } => {
                let mut combos: Vec<ScoredCut> = Vec::new();
                if max_k >= 2 {
                    for cl in &prop_cuts[l.node.0 as usize] {
                        for cr in &prop_cuts[r.node.0 as usize] {
                            if let Some(merged) =
                                merge_scored_cuts(cl, cr, l.invert, r.invert, max_k)
                            {
                                combos.push(merged);
                            }
                        }
                    }
                }
                let mut candidates = dedup_and_drop_dominated(combos);
                // Evaluate smaller cuts first so cost ties deterministically prefer smaller cells.
                candidates.sort_by(|a, b| {
                    a.cut
                        .leaves
                        .len()
                        .cmp(&b.cut.leaves.len())
                        .then_with(|| a.cut.tt.cmp(&b.cut.tt))
                });

                let mut nb = NodeBest::new();
                for (cand_idx, sc) in candidates.iter().enumerate() {
                    if sc.cut.is_trivial(id) {
                        continue;
                    }
                    nb.evaluate_cut(&sc.cut, cand_idx, idx, &cost_pos, &cost_neg);
                }
                nb.apply_via_inv(has_inv);

                // Extract winning cuts before pruning candidates for ancestor propagation.
                let winning_pos_cut = nb
                    .best_pos
                    .as_ref()
                    .filter(|c| !c.via_inv)
                    .map(|c| candidates[c.cut_index].cut.clone());
                let winning_neg_cut = nb
                    .best_neg
                    .as_ref()
                    .filter(|c| !c.via_inv)
                    .map(|c| candidates[c.cut_index].cut.clone());

                let pruned = prune_by_buckets(candidates, id, max_k, CUTS_PER_K, |sc| {
                    sc.cut
                        .leaves
                        .iter()
                        .map(|&leaf| cost_pos[leaf.0 as usize].min(cost_neg[leaf.0 as usize]))
                        .fold(0u32, u32::saturating_add)
                });

                let mut node_final: Vec<Cut> = pruned.iter().map(|sc| sc.cut.clone()).collect();
                if let (Some(choice), Some(cut)) = (&mut nb.best_pos, winning_pos_cut) {
                    choice.cut_index = ensure_cut(&mut node_final, cut);
                }
                if let (Some(choice), Some(cut)) = (&mut nb.best_neg, winning_neg_cut) {
                    choice.cut_index = ensure_cut(&mut node_final, cut);
                }

                prop_cuts[idx_n] = pruned;
                final_cuts[idx_n] = node_final;
                cost_pos[idx_n] = nb.cost_pos;
                cost_neg[idx_n] = nb.cost_neg;
                best_pos[idx_n] = nb.best_pos;
                best_neg[idx_n] = nb.best_neg;
            }
        }
    }

    (final_cuts, Phase1Result { best_pos, best_neg })
}

fn ensure_cut(cuts: &mut Vec<Cut>, target: Cut) -> usize {
    if let Some(pos) = cuts.iter().position(|c| c.leaves == target.leaves) {
        pos
    } else {
        cuts.push(target);
        cuts.len() - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aig::{enumerate_cuts, Aig};
    use crate::frontend::library::{CellDecl, CellId, CellLib};

    fn make_nand2_lib() -> CellLib {
        CellLib {
            cells: vec![CellDecl {
                id: CellId(0),
                name: "NAND2".into(),
                inputs: vec!["a".into(), "b".into()],
                output_pin: "y".into(),
                tt: crate::aig::Tt64(0x7),
                n_inputs: 2,
            }],
            notes: vec![],
        }
    }

    #[test]
    fn nand_example_phase1_cost_is_1() {
        // y = !(a & b); should be NAND2 = 1 cell when computing negative form of (a & b).
        let mut aig = Aig::new();
        let a = aig.add_input("a");
        let b = aig.add_input("b");
        let ab = aig.and(a, b);
        aig.add_output("y", ab.inv());
        let cuts = enumerate_cuts(&aig);
        let lib = make_nand2_lib();
        let idx = NpnLibIndex::build(&lib);
        let res = run(&aig, &cuts, &idx, false);
        let neg_choice = res.best_neg[ab.node.0 as usize]
            .as_ref()
            .expect("must have neg choice");
        assert_eq!(neg_choice.cost, 1);
        assert!(!neg_choice.via_inv);
    }

    #[test]
    fn primary_input_complement_costs_an_inv() {
        // spec §5: a complemented primary input costs a real INV (1) when one exists,
        // and is infeasible (None) when the library has no INV cell.
        let mut aig = Aig::new();
        let a = aig.add_input("a");
        let b = aig.add_input("b");
        let _ab = aig.and(a, b);
        aig.add_output("y", a.inv());
        let cuts = enumerate_cuts(&aig);
        let lib = make_nand2_lib();
        let idx = NpnLibIndex::build(&lib);

        let with_inv = run(&aig, &cuts, &idx, true);
        let neg = with_inv.best_neg[a.node.0 as usize]
            .as_ref()
            .expect("PI complement is feasible when an INV exists");
        assert_eq!(neg.cost, 1, "complemented PI costs exactly one INV");
        assert!(neg.via_inv, "PI complement is produced by an INV cell");

        let without_inv = run(&aig, &cuts, &idx, false);
        assert!(
            without_inv.best_neg[a.node.0 as usize].is_none(),
            "no INV cell => complemented PI is infeasible"
        );
    }

    #[test]
    fn neg_plus_inv_route_implements_positive_polarity() {
        // Library has only NAND2 + INV; y = a & b needs NAND2(a, b) + INV.
        let mut aig = Aig::new();
        let a = aig.add_input("a");
        let b = aig.add_input("b");
        let ab = aig.and(a, b);
        aig.add_output("y", ab);
        let cuts = enumerate_cuts(&aig);
        let lib = CellLib {
            cells: vec![
                CellDecl {
                    id: CellId(0),
                    name: "INV".into(),
                    inputs: vec!["a".into()],
                    output_pin: "y".into(),
                    tt: crate::aig::Tt64(0x1),
                    n_inputs: 1,
                },
                CellDecl {
                    id: CellId(1),
                    name: "NAND2".into(),
                    inputs: vec!["a".into(), "b".into()],
                    output_pin: "y".into(),
                    tt: crate::aig::Tt64(0x7),
                    n_inputs: 2,
                },
            ],
            notes: vec![],
        };
        let idx = NpnLibIndex::build(&lib);
        let res = run(&aig, &cuts, &idx, true);
        let pos = res.best_pos[ab.node.0 as usize]
            .as_ref()
            .expect("positive polarity must be achievable via NAND2 + INV");
        assert_eq!(pos.cost, 2);
        assert!(pos.via_inv);
    }
}
