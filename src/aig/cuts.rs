use crate::aig::node::{NodeId, NodeKind};
use crate::aig::truth_table::Tt64;
use crate::aig::Aig;
use crate::match_npn::canonical::VAR_MASK;

pub const MAX_K: u32 = 6;
/// Number of non-trivial cuts retained per cut size `k` (2..=MAX_K) when propagating cuts upward.
pub const CUTS_PER_K: usize = 4;
/// Maximum cuts retained per node (1 trivial + `CUTS_PER_K` per size in `2..=MAX_K`).
pub const CUTS_PER_NODE: usize = 1 + (MAX_K as usize - 1) * CUTS_PER_K;

/// A cut: up to 6 leaf NodeIds plus the truth table of the function at the root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cut {
    pub leaves: Vec<NodeId>, // sorted ascending; len <= MAX_K
    pub tt: Tt64,            // truth table over `leaves` (k = leaves.len())
}

impl Cut {
    pub fn k(&self) -> u32 {
        self.leaves.len() as u32
    }
    pub fn is_trivial(&self, node: NodeId) -> bool {
        self.leaves.len() == 1 && self.leaves[0] == node
    }
    /// True iff `self.leaves ⊆ other.leaves`.
    pub fn dominates(&self, other: &Cut) -> bool {
        if self.leaves.len() > other.leaves.len() {
            return false;
        }
        let mut j = 0;
        for &x in &self.leaves {
            while j < other.leaves.len() && other.leaves[j] < x {
                j += 1;
            }
            if j >= other.leaves.len() || other.leaves[j] != x {
                return false;
            }
        }
        true
    }
}

/// Internal cut representation carrying covered AIG cone volume for priority pruning.
#[derive(Clone, Debug)]
pub(crate) struct ScoredCut {
    pub cut: Cut,
    pub volume: u32,
}

/// Compute cuts for every node in the AIG, in node-id (topological) order.
/// Retains the trivial cut plus up to `CUTS_PER_K` highest-volume cuts for each
/// cut size `2..=MAX_K` so large cuts (e.g. 6-input MUX4) are not crowded out by small cuts.
pub fn enumerate_cuts(aig: &Aig) -> Vec<Vec<Cut>> {
    let n = aig.num_nodes();
    let mut all: Vec<Vec<ScoredCut>> = (0..n).map(|_| Vec::new()).collect();

    for idx in 0..n {
        let id = NodeId(idx as u32);
        let node = aig.node(id);
        match &node.kind {
            NodeKind::Const0 => {
                all[idx].push(ScoredCut {
                    cut: Cut {
                        leaves: vec![id],
                        tt: Tt64::ZERO,
                    },
                    volume: 0,
                });
            }
            NodeKind::PrimaryInput { .. } => {
                // trivial cut with TT = "input 0" over k=1, which is bit 1 set: 0b10 = 0x2
                all[idx].push(ScoredCut {
                    cut: Cut {
                        leaves: vec![id],
                        tt: Tt64(0x2),
                    },
                    volume: 0,
                });
            }
            NodeKind::And2 { l, r } => {
                let mut combos: Vec<ScoredCut> = Vec::new();
                for cl in &all[l.node.0 as usize] {
                    for cr in &all[r.node.0 as usize] {
                        if let Some(merged) =
                            merge_scored_cuts(cl, cr, l.invert, r.invert, MAX_K)
                        {
                            combos.push(merged);
                        }
                    }
                }
                let candidates = dedup_and_drop_dominated(combos);
                all[idx] = prune_by_buckets(candidates, id, MAX_K, CUTS_PER_K, |_| 0);
            }
        }
    }

    all.into_iter()
        .map(|cs| cs.into_iter().map(|sc| sc.cut).collect())
        .collect()
}

/// Merge two cuts across an `And2` node, enforcing `leaves.len() <= max_k` and
/// shrinking redundant (non-essential) variables when at least 2 essential variables remain.
pub(crate) fn merge_scored_cuts(
    cl: &ScoredCut,
    cr: &ScoredCut,
    l_inv: bool,
    r_inv: bool,
    max_k: u32,
) -> Option<ScoredCut> {
    let limit = max_k.min(MAX_K) as usize;
    let mut leaves_buf = [NodeId(0); MAX_K as usize];
    let mut len = 0usize;

    let l_leaves = &cl.cut.leaves;
    let r_leaves = &cr.cut.leaves;
    let (mut i, mut j) = (0, 0);
    while i < l_leaves.len() && j < r_leaves.len() {
        let next = match l_leaves[i].cmp(&r_leaves[j]) {
            std::cmp::Ordering::Less => {
                let v = l_leaves[i];
                i += 1;
                v
            }
            std::cmp::Ordering::Greater => {
                let v = r_leaves[j];
                j += 1;
                v
            }
            std::cmp::Ordering::Equal => {
                let v = l_leaves[i];
                i += 1;
                j += 1;
                v
            }
        };
        if len >= limit {
            return None;
        }
        leaves_buf[len] = next;
        len += 1;
    }
    while i < l_leaves.len() {
        if len >= limit {
            return None;
        }
        leaves_buf[len] = l_leaves[i];
        len += 1;
        i += 1;
    }
    while j < r_leaves.len() {
        if len >= limit {
            return None;
        }
        leaves_buf[len] = r_leaves[j];
        len += 1;
        j += 1;
    }

    let full_leaves = &leaves_buf[..len];
    let k = len as u32;
    let l_tt = expand_tt(l_leaves, cl.cut.tt, full_leaves, k);
    let r_tt = expand_tt(r_leaves, cr.cut.tt, full_leaves, k);
    let l_eff = if l_inv { l_tt.not_in_k(k) } else { l_tt };
    let r_eff = if r_inv { r_tt.not_in_k(k) } else { r_tt };
    let merged_tt = l_eff.and(r_eff);

    let (leaves, tt) = minimize_support(full_leaves, merged_tt);
    let volume = cl.volume.saturating_add(cr.volume).saturating_add(1);
    Some(ScoredCut {
        cut: Cut { leaves, tt },
        volume,
    })
}

/// Remove redundant (dummy) variables on which `tt` does not depend, provided at least
/// 2 essential variables remain (preserving non-trivial cut invariants for Phase 2).
fn minimize_support(leaves: &[NodeId], tt: Tt64) -> (Vec<NodeId>, Tt64) {
    let k = leaves.len() as u32;
    if k <= 2 {
        return (leaves.to_vec(), tt);
    }
    let mask = Tt64::mask(k);
    let raw = tt.0 & mask;
    let mut ess_idx = [0usize; MAX_K as usize];
    let mut n_ess = 0usize;
    for (i, &var_mask) in VAR_MASK.iter().enumerate().take(k as usize) {
        let m = var_mask & mask;
        let z = (!var_mask) & mask;
        let f1 = (raw & m) >> (1usize << i);
        let f0 = raw & z;
        if f0 != f1 {
            ess_idx[n_ess] = i;
            n_ess += 1;
        }
    }
    if n_ess == k as usize || n_ess < 2 {
        return (leaves.to_vec(), tt);
    }

    let mut new_leaves = Vec::with_capacity(n_ess);
    for &orig in &ess_idx[..n_ess] {
        new_leaves.push(leaves[orig]);
    }
    let new_k = n_ess as u32;
    let mut new_tt = 0u64;
    for p_new in 0..(1u64 << new_k) {
        let mut p_old = 0u64;
        for (j, &orig) in ess_idx[..n_ess].iter().enumerate() {
            if (p_new >> j) & 1 == 1 {
                p_old |= 1u64 << orig;
            }
        }
        if (raw >> p_old) & 1 == 1 {
            new_tt |= 1u64 << p_new;
        }
    }
    (new_leaves, Tt64(new_tt & Tt64::mask(new_k)))
}

/// Expand a TT over `sub_leaves` (k' inputs) to a TT over `full_leaves` (k inputs).
/// Assumes sub_leaves is a subset of full_leaves; both sorted ascending.
fn expand_tt(sub_leaves: &[NodeId], sub_tt: Tt64, full_leaves: &[NodeId], k: u32) -> Tt64 {
    if sub_leaves == full_leaves {
        return sub_tt;
    }
    let mut tt: u64 = 0;
    let n = 1u64 << k;
    let mut sub_idx_in_full = [0u32; MAX_K as usize];
    let sub_len = sub_leaves.len();
    let mut j = 0;
    for (idx, s) in sub_leaves.iter().enumerate() {
        while full_leaves[j] != *s {
            j += 1;
        }
        sub_idx_in_full[idx] = j as u32;
        j += 1;
    }
    let map = &sub_idx_in_full[..sub_len];
    for p in 0..n {
        let mut p_sub: u64 = 0;
        for (i_sub, &i_full) in map.iter().enumerate() {
            if (p >> i_full) & 1 == 1 {
                p_sub |= 1u64 << i_sub;
            }
        }
        if (sub_tt.0 >> p_sub) & 1 == 1 {
            tt |= 1u64 << p;
        }
    }
    Tt64(tt & Tt64::mask(k))
}

/// Deduplicate cuts by leaf set (keeping the highest volume) and drop strictly dominated cuts.
pub(crate) fn dedup_and_drop_dominated(mut cuts: Vec<ScoredCut>) -> Vec<ScoredCut> {
    cuts.sort_by(|a, b| {
        a.cut
            .leaves
            .cmp(&b.cut.leaves)
            .then_with(|| b.volume.cmp(&a.volume))
    });
    cuts.dedup_by(|a, b| a.cut.leaves == b.cut.leaves);

    let n = cuts.len();
    let mut keep = vec![true; n];
    for i in 0..n {
        if !keep[i] {
            continue;
        }
        for j in 0..n {
            if i == j || !keep[j] {
                continue;
            }
            if cuts[j].cut.leaves.len() < cuts[i].cut.leaves.len()
                && cuts[j].cut.dominates(&cuts[i].cut)
            {
                keep[i] = false;
                break;
            }
        }
    }
    cuts.into_iter()
        .enumerate()
        .filter(|(i, _)| keep[*i])
        .map(|(_, c)| c)
        .collect()
}

/// Prune candidate cuts by retaining the trivial cut `{root}` plus up to `per_k`
/// best cuts for each cut size `k` in `1..=max_k`, ranked by `(score ASC, volume DESC, tt ASC)`.
pub(crate) fn prune_by_buckets(
    cuts: Vec<ScoredCut>,
    root: NodeId,
    max_k: u32,
    per_k: usize,
    mut score: impl FnMut(&ScoredCut) -> u32,
) -> Vec<ScoredCut> {
    let max_k = max_k.min(MAX_K) as usize;
    let mut buckets: [Vec<(u32, ScoredCut)>; MAX_K as usize + 1] = Default::default();

    for sc in cuts {
        if sc.cut.is_trivial(root) {
            continue;
        }
        let k = sc.cut.leaves.len();
        if k >= 1 && k <= max_k {
            let s = score(&sc);
            buckets[k].push((s, sc));
        }
    }

    let mut out = Vec::with_capacity(1 + max_k * per_k);
    out.push(ScoredCut {
        cut: Cut {
            leaves: vec![root],
            tt: Tt64(0x2),
        },
        volume: 0,
    });

    for bucket in buckets.iter_mut().take(max_k + 1).skip(1) {
        bucket.sort_by(|(sa, ca), (sb, cb)| {
            sa.cmp(sb)
                .then_with(|| cb.volume.cmp(&ca.volume))
                .then_with(|| ca.cut.tt.cmp(&cb.cut.tt))
        });
        bucket.truncate(per_k);
        for (_, sc) in bucket.drain(..) {
            out.push(sc);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_cuts() {
        let mut aig = Aig::new();
        let _a = aig.add_input("a");
        let cuts = enumerate_cuts(&aig);
        assert_eq!(cuts[1].len(), 1);
        assert_eq!(cuts[1][0].leaves.len(), 1);
    }

    #[test]
    fn and_node_has_trivial_and_full_cut() {
        let mut aig = Aig::new();
        let a = aig.add_input("a");
        let b = aig.add_input("b");
        let ab = aig.and(a, b);
        let cuts = enumerate_cuts(&aig);
        let cs = &cuts[ab.node.0 as usize];
        assert!(cs.iter().any(|c| c.leaves.len() == 1));
        let full = cs
            .iter()
            .find(|c| c.leaves.len() == 2)
            .expect("two-leaf cut missing");
        assert_eq!(full.leaves, vec![a.node, b.node]);
        // tt of {a, b} AND = 0x8 (var0 AND var1 over k=2)
        assert_eq!(full.tt, Tt64(0x8));
    }

    #[test]
    fn nested_and_collects_all_three_leaves() {
        // y = (a & b) & c → cuts at y should include {a, b, c}, tt = a&b&c
        let mut aig = Aig::new();
        let a = aig.add_input("a");
        let b = aig.add_input("b");
        let c = aig.add_input("c");
        let ab = aig.and(a, b);
        let abc = aig.and(ab, c);
        let cuts = enumerate_cuts(&aig);
        let cs = &cuts[abc.node.0 as usize];
        let three = cs
            .iter()
            .find(|c| c.leaves.len() == 3)
            .expect("three-leaf cut missing");
        // For 3 inputs sorted (a, b, c) at positions 0, 1, 2, the AND TT = 0x80
        assert_eq!(three.tt, Tt64(0x80));
    }

    #[test]
    fn cut_dominates_subset() {
        let c1 = Cut {
            leaves: vec![NodeId(1), NodeId(2)],
            tt: Tt64(0),
        };
        let c2 = Cut {
            leaves: vec![NodeId(1), NodeId(2), NodeId(3)],
            tt: Tt64(0),
        };
        assert!(c1.dominates(&c2));
        assert!(!c2.dominates(&c1));
    }

    #[test]
    fn mux4_tree_preserves_six_leaf_cut() {
        let mut aig = Aig::new();
        let i0 = aig.add_input("i0");
        let i1 = aig.add_input("i1");
        let i2 = aig.add_input("i2");
        let i3 = aig.add_input("i3");
        let s0 = aig.add_input("s0");
        let s1 = aig.add_input("s1");
        let out = crate::aig::bitvec::select(&mut aig, &[i0, i1, i2, i3], &[s0, s1]);
        let cuts = enumerate_cuts(&aig);
        let cs = &cuts[out.node.0 as usize];
        let mut expected_leaves = vec![i0.node, i1.node, i2.node, i3.node, s0.node, s1.node];
        expected_leaves.sort();
        assert!(
            cs.iter().any(|c| c.leaves == expected_leaves),
            "expected 6-leaf MUX4 cut in {cs:?}"
        );
    }

    #[test]
    fn redundant_variable_is_removed_from_cut_support() {
        // (s & (a & b)) | (!s & (a & b)) is functionally (a & b), independent of s.
        let mut aig = Aig::new();
        let s = aig.add_input("s");
        let a = aig.add_input("a");
        let b = aig.add_input("b");
        let sa = aig.and(s, a);
        let sab = aig.and(sa, b);
        let nsa = aig.and(s.inv(), a);
        let nsab = aig.and(nsa, b);
        let out = aig.or(sab, nsab);
        let cuts = enumerate_cuts(&aig);
        let cs = &cuts[out.node.0 as usize];
        let mut expected = vec![a.node, b.node];
        expected.sort();
        assert!(
            cs.iter().any(|c| c.leaves == expected),
            "expected minimized 2-leaf cut {{a, b}} in {cs:?}"
        );
    }
}
