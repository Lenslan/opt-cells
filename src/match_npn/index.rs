use std::collections::HashMap;

use crate::aig::Tt64;
use crate::frontend::library::{CellId, CellLib};
use crate::match_npn::canonical::{flip_var, permute_tt, VAR_MASK};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InputMapping {
    pub cell_id: CellId,
    pub n_inputs: u8,
    /// `pin_perm[i]` = which CELL pin receives the i-th LEAF of the cut (after negation per `input_negation`).
    pub pin_perm: [u8; 6],
    /// Bit i set => the i-th LEAF arrives at its cell pin inverted.
    pub input_negation: u8,
    /// True => the cell output must be inverted to produce the cut's target function.
    pub output_negation: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
struct VarSig {
    activity: u8,
    abs_bias: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct NpnSig {
    k: u32,
    min_ones: u8,
    sorted_vars: [VarSig; 6],
}

#[derive(Debug, Clone)]
struct LibCellEntry {
    cell_id: CellId,
    n_inputs: u8,
    tt: u64,
    ones: u8,
    signed_bias: [i8; 6],
    /// Partition of cell pins `0..n_inputs` grouped by `VarSig`, preserving pin order.
    groups: Vec<(VarSig, Vec<u8>)>,
}

fn analyze_tt(tt: u64, k: u32) -> (NpnSig, [VarSig; 6], [i8; 6], u8) {
    let mask = Tt64::mask(k);
    let tt = tt & mask;
    let ones = tt.count_ones() as u8;
    let total = (1u32 << k) as u8;
    let min_ones = ones.min(total - ones);
    let mut vars = [VarSig::default(); 6];
    let mut signed_bias = [0i8; 6];

    for i in 0..k as usize {
        let m = VAR_MASK[i] & mask;
        let z = (!VAR_MASK[i]) & mask;
        let f1 = (tt & m) >> (1usize << i);
        let f0 = tt & z;
        let activity = (f0 ^ f1).count_ones() as u8;
        let c1 = f1.count_ones() as i8;
        let c0 = f0.count_ones() as i8;
        let sb = c1 - c0;
        signed_bias[i] = sb;
        vars[i] = VarSig {
            activity,
            abs_bias: sb.unsigned_abs(),
        };
    }

    let mut sorted_vars = vars;
    sorted_vars[..k as usize].sort_unstable();
    (
        NpnSig {
            k,
            min_ones,
            sorted_vars,
        },
        vars,
        signed_bias,
        ones,
    )
}

#[derive(Debug, Default)]
pub struct NpnLibIndex {
    buckets: HashMap<NpnSig, Vec<LibCellEntry>>,
    max_k: u32,
}

impl NpnLibIndex {
    pub fn build(lib: &CellLib) -> Self {
        let mut buckets: HashMap<NpnSig, Vec<LibCellEntry>> = HashMap::new();
        let mut max_k = 0u32;

        for cell in &lib.cells {
            if cell.n_inputs == 0 || cell.n_inputs > 6 {
                continue;
            }
            max_k = max_k.max(cell.n_inputs);
            let k = cell.n_inputs;
            let tt = cell.tt.0 & Tt64::mask(k);
            let (sig, vars, signed_bias, ones) = analyze_tt(tt, k);

            let mut groups: Vec<(VarSig, Vec<u8>)> = Vec::new();
            for (pin, &vs) in vars.iter().enumerate().take(k as usize) {
                if let Some((_, pins)) = groups.iter_mut().find(|(g_vs, _)| *g_vs == vs) {
                    pins.push(pin as u8);
                } else {
                    groups.push((vs, vec![pin as u8]));
                }
            }

            buckets.entry(sig).or_default().push(LibCellEntry {
                cell_id: cell.id,
                n_inputs: k as u8,
                tt,
                ones,
                signed_bias,
                groups,
            });
        }

        NpnLibIndex { buckets, max_k }
    }

    pub fn max_inputs(&self) -> u32 {
        self.max_k
    }

    pub fn matches(&self, cut_tt: u64, k: u32) -> Vec<InputMapping> {
        if k == 0 || k > self.max_k {
            return Vec::new();
        }
        let mask = Tt64::mask(k);
        let cut_tt = cut_tt & mask;
        let (cut_sig, cut_vars, cut_sb, cut_ones) = analyze_tt(cut_tt, k);
        let Some(entries) = self.buckets.get(&cut_sig) else {
            return Vec::new();
        };

        let mut out = Vec::new();
        let total = (1u32 << k) as u8;

        for entry in entries {
            let try_false = cut_ones == entry.ones;
            let try_true = (total - cut_ones) == entry.ones;
            if !try_false && !try_true {
                continue;
            }

            // Collect cut leaves matching each cell pin signature group.
            let n_groups = entry.groups.len();
            let mut leaf_groups: [[u8; 6]; 6] = [[0; 6]; 6];
            let mut group_lens: [usize; 6] = [0; 6];
            for (g, (vs, _)) in entry.groups.iter().enumerate() {
                let mut len = 0;
                for (leaf, &cv) in cut_vars.iter().enumerate().take(k as usize) {
                    if cv == *vs {
                        leaf_groups[g][len] = leaf as u8;
                        len += 1;
                    }
                }
                group_lens[g] = len;
            }

            let mut pin_to_leaf = [0u8; 6];
            visit_group_perms(
                0,
                n_groups,
                &entry.groups,
                &mut leaf_groups,
                &group_lens,
                &mut pin_to_leaf,
                &mut |p2l| {
                    let permuted_tt = permute_tt(cut_tt, k, p2l);
                    for &(try_flag, out_neg) in &[(try_false, false), (try_true, true)] {
                        if !try_flag {
                            continue;
                        }
                        let mut base_neg: u8 = 0;
                        let mut base_tt = if out_neg {
                            permuted_tt ^ mask
                        } else {
                            permuted_tt
                        };
                        let mut free_pins: [usize; 6] = [0; 6];
                        let mut n_free: usize = 0;

                        for (c, &leaf_u8) in p2l.iter().enumerate().take(k as usize) {
                            let leaf = leaf_u8 as usize;
                            let sb_cell = entry.signed_bias[c];
                            if sb_cell != 0 {
                                let sb_cut = cut_sb[leaf];
                                let need_flip = ((sb_cell > 0) != (sb_cut > 0)) ^ out_neg;
                                if need_flip {
                                    base_neg |= 1u8 << c;
                                    base_tt = flip_var(base_tt, c);
                                }
                            } else {
                                free_pins[n_free] = c;
                                n_free += 1;
                            }
                        }

                        // Gray-code sweep over only the unconstrained (zero-bias) pins.
                        let mut cur_tt = base_tt;
                        let mut cur_neg = base_neg;
                        let mut gray: u8 = 0;
                        let total_free = 1u8 << n_free;
                        for step in 0..total_free {
                            if step > 0 {
                                let next_gray = step ^ (step >> 1);
                                let bit_idx = (gray ^ next_gray).trailing_zeros() as usize;
                                let pin = free_pins[bit_idx];
                                cur_tt = flip_var(cur_tt, pin);
                                cur_neg ^= 1u8 << pin;
                                gray = next_gray;
                            }
                            if cur_tt == entry.tt {
                                let mut leaf_to_pin = [0u8; 6];
                                let mut leaf_neg: u8 = 0;
                                for (c, &leaf) in p2l.iter().enumerate().take(k as usize) {
                                    leaf_to_pin[leaf as usize] = c as u8;
                                    if (cur_neg >> c) & 1 == 1 {
                                        leaf_neg |= 1u8 << leaf;
                                    }
                                }
                                out.push(InputMapping {
                                    cell_id: entry.cell_id,
                                    n_inputs: entry.n_inputs,
                                    pin_perm: leaf_to_pin,
                                    input_negation: leaf_neg,
                                    output_negation: out_neg,
                                });
                            }
                        }
                    }
                },
            );
        }

        out
    }
}

fn visit_group_perms<F>(
    g: usize,
    n_groups: usize,
    cell_groups: &[(VarSig, Vec<u8>)],
    leaf_groups: &mut [[u8; 6]; 6],
    group_lens: &[usize; 6],
    pin_to_leaf: &mut [u8; 6],
    f: &mut F,
) where
    F: FnMut(&[u8; 6]),
{
    if g == n_groups {
        f(pin_to_leaf);
        return;
    }
    let len = group_lens[g];
    heap_group(
        len,
        len,
        g,
        n_groups,
        cell_groups,
        leaf_groups,
        group_lens,
        pin_to_leaf,
        f,
    );
}

#[allow(clippy::too_many_arguments)]
fn heap_group<F>(
    n: usize,
    len: usize,
    g: usize,
    n_groups: usize,
    cell_groups: &[(VarSig, Vec<u8>)],
    leaf_groups: &mut [[u8; 6]; 6],
    group_lens: &[usize; 6],
    pin_to_leaf: &mut [u8; 6],
    f: &mut F,
) where
    F: FnMut(&[u8; 6]),
{
    if n <= 1 {
        let pins = &cell_groups[g].1;
        for r in 0..len {
            pin_to_leaf[pins[r] as usize] = leaf_groups[g][r];
        }
        visit_group_perms(
            g + 1,
            n_groups,
            cell_groups,
            leaf_groups,
            group_lens,
            pin_to_leaf,
            f,
        );
        return;
    }
    for i in 0..n {
        heap_group(
            n - 1,
            len,
            g,
            n_groups,
            cell_groups,
            leaf_groups,
            group_lens,
            pin_to_leaf,
            f,
        );
        let swap_with = if n % 2 == 0 { i } else { 0 };
        leaf_groups[g].swap(swap_with, n - 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aig::Tt64;
    use crate::frontend::library::{CellDecl, CellLib};
    use crate::match_npn::canonical::{apply_transform, npn_canonical, transforms_to_canonical};
    use std::collections::HashSet;

    fn cell(id: u32, name: &str, n_inputs: u32, tt: u64) -> CellDecl {
        let inputs: Vec<String> = (0..n_inputs).map(|i| format!("p{}", i)).collect();
        CellDecl {
            id: CellId(id),
            name: name.into(),
            inputs,
            output_pin: "y".into(),
            tt: Tt64(tt),
            n_inputs,
        }
    }

    fn reference_matches(cell_decl: &CellDecl, cut_tt: u64) -> HashSet<InputMapping> {
        let k = cell_decl.n_inputs;
        let cell_info = npn_canonical(cell_decl.tt.0, k);
        let cut_info = npn_canonical(cut_tt, k);
        if cell_info.canonical_tt != cut_info.canonical_tt {
            return HashSet::new();
        }
        let mut out = HashSet::new();
        for stored_map in transforms_to_canonical(cell_decl.tt.0, k, cell_info.canonical_tt) {
            let mut pin_to_leaf = [0u8; 6];
            let mut leaf_neg = 0u8;
            for i in 0..k as usize {
                let cell_pin = stored_map.input_perm[i] as usize;
                let leaf_idx = cut_info.input_perm[i];
                pin_to_leaf[cell_pin] = leaf_idx;
                let bit_cut = (cut_info.input_negation >> i) & 1;
                let bit_cell = (stored_map.input_negation >> i) & 1;
                if (bit_cut ^ bit_cell) == 1 {
                    leaf_neg |= 1u8 << leaf_idx;
                }
            }
            let mut leaf_to_pin = [0u8; 6];
            for (cell_pin, &leaf) in pin_to_leaf.iter().enumerate().take(k as usize) {
                leaf_to_pin[leaf as usize] = cell_pin as u8;
            }
            out.insert(InputMapping {
                cell_id: cell_decl.id,
                n_inputs: k as u8,
                pin_perm: leaf_to_pin,
                input_negation: leaf_neg,
                output_negation: stored_map.output_negation ^ cut_info.output_negation,
            });
        }
        out
    }

    #[test]
    fn nand2_matches_nand_cut() {
        let lib = CellLib {
            cells: vec![cell(0, "NAND2", 2, 0x7)],
            notes: vec![],
        };
        let idx = NpnLibIndex::build(&lib);
        let matches = idx.matches(0x7, 2);
        assert!(
            matches
                .iter()
                .any(|m| { m.cell_id == CellId(0) && !m.output_negation && m.input_negation == 0 }),
            "NAND2 should match NAND cut without added input inversion; matches={matches:?}"
        );
    }

    #[test]
    fn and4_matches_and4_with_input0_inverted() {
        // Library has plain AND4 with TT 0x8000.
        let lib = CellLib {
            cells: vec![cell(0, "AND4", 4, 0x8000)],
            notes: vec![],
        };
        let idx = NpnLibIndex::build(&lib);
        // Cut function: !a & b & c & d, TT = 0x0080.
        let matches = idx.matches(0x0080, 4);
        assert!(
            !matches.is_empty(),
            "AND4 should match !a&b&c&d cut via NPN equivalence"
        );
        let m = &matches[0];
        assert!(!m.output_negation, "no output flip needed");
        // exactly one input must be inverted
        assert_eq!(m.input_negation.count_ones(), 1);
    }

    #[test]
    fn asymmetric_inverted_pin_cell_can_absorb_input_polarity_by_pin_swap() {
        // INR4 = p0 & !p1 & !p2 & !p3.
        let lib = CellLib {
            cells: vec![cell(0, "INR4", 4, 0x0002)],
            notes: vec![],
        };
        let idx = NpnLibIndex::build(&lib);
        // Cut function: !a & b & !c & !d.  Leaf order is a,b,c,d, so the
        // single true minterm is 0010b = bit 2.
        let matches = idx.matches(0x0004, 4);
        assert!(
            matches.iter().any(|m| {
                m.cell_id == CellId(0)
                    && m.pin_perm[..4] == [1, 0, 2, 3]
                    && m.input_negation == 0
                    && !m.output_negation
            }),
            "expected INR4 to map a->negative pin B1 and b->positive pin A1 without external INV; matches={matches:?}"
        );
    }

    #[test]
    fn mux4_matches_exact_set_of_npn_mappings_as_canonical_reference() {
        let i0 = Tt64::var(0, 6).0;
        let i1 = Tt64::var(1, 6).0;
        let i2 = Tt64::var(2, 6).0;
        let i3 = Tt64::var(3, 6).0;
        let s0 = Tt64::var(4, 6).0;
        let s1 = Tt64::var(5, 6).0;
        let mux4_tt = (i3 & s0 & s1) | (i2 & !s0 & s1) | (i1 & s0 & !s1) | (i0 & !s0 & !s1);
        let decl = cell(0, "MUX4", 6, mux4_tt);
        let lib = CellLib {
            cells: vec![decl.clone()],
            notes: vec![],
        };
        let idx = NpnLibIndex::build(&lib);

        // Permuted & negated MUX4 cut (e.g., leaves ordered as [S1, S0, I2, I0, I3, I1]).
        let cut_tt = apply_transform(mux4_tt, 6, &[5, 4, 2, 0, 3, 1], 0b000010, true);
        let fast: HashSet<InputMapping> = idx.matches(cut_tt, 6).into_iter().collect();
        let expected = reference_matches(&decl, cut_tt);
        assert_eq!(fast, expected);
        assert!(
            fast.iter()
                .any(|m| m.input_negation == 0 && m.output_negation),
            "MUX4 should absorb select inversion by permuting data pins without external INV; got {fast:?}"
        );
    }

    #[test]
    fn matches_agree_with_reference_for_asymmetric_cells() {
        let cases = [
            cell(0, "INR4", 4, 0x0002),
            cell(1, "XOR4", 4, 0x6996),
            cell(2, "MUX2", 3, 0xCA),
            cell(3, "AO221", 5, {
                let a1 = Tt64::var(0, 5).0;
                let a2 = Tt64::var(1, 5).0;
                let b1 = Tt64::var(2, 5).0;
                let b2 = Tt64::var(3, 5).0;
                let c = Tt64::var(4, 5).0;
                (a1 & a2) | (b1 & b2) | c
            }),
        ];
        for decl in &cases {
            let lib = CellLib {
                cells: vec![decl.clone()],
                notes: vec![],
            };
            let idx = NpnLibIndex::build(&lib);
            let perm = match decl.n_inputs {
                3 => [2, 0, 1, 0, 0, 0],
                4 => [2, 3, 0, 1, 0, 0],
                5 => [4, 2, 0, 3, 1, 0],
                _ => unreachable!(),
            };
            let cut_tt = apply_transform(decl.tt.0, decl.n_inputs, &perm, 0b0101, true);
            let fast: HashSet<InputMapping> = idx.matches(cut_tt, decl.n_inputs).into_iter().collect();
            let expected = reference_matches(decl, cut_tt);
            assert_eq!(fast, expected, "cell {}", decl.name);
        }
    }

    #[test]
    fn empty_index_no_match() {
        let lib = CellLib {
            cells: vec![],
            notes: vec![],
        };
        let idx = NpnLibIndex::build(&lib);
        assert!(idx.matches(0x8, 2).is_empty());
    }
}
