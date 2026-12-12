use crate::aig::Tt64;

/// Bitmasks selecting the rows where input variable `i` equals 1 (for up to 6 inputs).
pub(crate) const VAR_MASK: [u64; 6] = [
    0xAAAA_AAAA_AAAA_AAAA, // var 0 = 1
    0xCCCC_CCCC_CCCC_CCCC, // var 1 = 1
    0xF0F0_F0F0_F0F0_F0F0, // var 2 = 1
    0xFF00_FF00_FF00_FF00, // var 3 = 1
    0xFFFF_0000_FFFF_0000, // var 4 = 1
    0xFFFF_FFFF_0000_0000, // var 5 = 1
];

/// Bit-parallel negation of input variable `i` on a truth table already masked to `k` inputs (`i < k`).
#[inline]
pub(crate) fn flip_var(tt: u64, i: usize) -> u64 {
    let shift = 1usize << i;
    let m = VAR_MASK[i];
    ((tt & m) >> shift) | ((tt & !m) << shift)
}

/// Bit-parallel swap of two input variables `i < j` on a truth table already masked to `k` inputs (`j < k`).
#[inline]
pub(crate) fn swap_vars(tt: u64, i: usize, j: usize) -> u64 {
    debug_assert!(i < j);
    let delta = (1usize << j) - (1usize << i);
    let m01 = VAR_MASK[j] & !VAR_MASK[i];
    let m10 = VAR_MASK[i] & !VAR_MASK[j];
    let keep = tt & !(m01 | m10);
    keep | ((tt & m01) >> delta) | ((tt & m10) << delta)
}

/// Apply input permutation `target_perm[..k]` to `tt` (masked to `k` inputs) using at most `k - 1` bit-parallel swaps.
#[inline]
pub(crate) fn permute_tt(tt: u64, k: u32, target_perm: &[u8; 6]) -> u64 {
    let mut cur_perm: [u8; 6] = [0, 1, 2, 3, 4, 5];
    let mut t = tt & Tt64::mask(k);
    let ku = k as usize;
    for i in 0..ku {
        let want = target_perm[i];
        if cur_perm[i] != want {
            let j = (i + 1..ku)
                .find(|&idx| cur_perm[idx] == want)
                .expect("target_perm must be a permutation of 0..k");
            cur_perm.swap(i, j);
            t = swap_vars(t, i, j);
        }
    }
    t
}

/// NPN canonical form description.
///
/// `canonical_tt` is the lex-smallest truth table (as u64) among all transformations
/// (input negation × input permutation × output negation) applied to the input TT.
/// The fields `input_perm`, `input_negation`, `output_negation` record the transform
/// that takes the original TT to its canonical: applying these to the input TT yields
/// `canonical_tt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NpnInfo {
    pub canonical_tt: u64,
    pub k: u32,
    pub input_perm: [u8; 6], // input_perm[i] = original input index that ends up at canonical position i
    pub input_negation: u8,  // bit i set => input at canonical position i was negated
    pub output_negation: bool, // true => output was inverted to reach canonical
}

/// Apply (input_perm, input_negation, output_negation) to truth table `tt`
/// over k inputs, producing a new TT over the same k inputs in a permuted/negated view.
pub fn apply_transform(tt: u64, k: u32, perm: &[u8; 6], in_neg: u8, out_neg: bool) -> u64 {
    let mask = Tt64::mask(k);
    let mut t = permute_tt(tt & mask, k, perm);
    for i in 0..k as usize {
        if (in_neg >> i) & 1 == 1 {
            t = flip_var(t, i);
        }
    }
    if out_neg {
        t ^= mask;
    }
    t & mask
}

fn visit_npn_transforms<F>(tt: u64, k: u32, mut f: F)
where
    F: FnMut(u64, &[u8; 6], u8, bool),
{
    let mask = Tt64::mask(k);
    let mut cur_tt = tt & mask;
    let mut perm: [u8; 6] = [0; 6];
    for (i, slot) in perm.iter_mut().enumerate().take(k as usize) {
        *slot = i as u8;
    }
    if k == 0 {
        f(cur_tt, &perm, 0, false);
        f(cur_tt ^ mask, &perm, 0, true);
        return;
    }
    heap_visit(k as usize, &mut cur_tt, &mut perm, k, mask, &mut f);
}

fn heap_visit<F>(n: usize, cur_tt: &mut u64, perm: &mut [u8; 6], k: u32, mask: u64, f: &mut F)
where
    F: FnMut(u64, &[u8; 6], u8, bool),
{
    if n <= 1 {
        let mut neg_tt = *cur_tt;
        let mut gray: u8 = 0;
        let total_negs: u8 = 1u8 << k;
        f(neg_tt, perm, 0, false);
        f(neg_tt ^ mask, perm, 0, true);
        for step in 1..total_negs {
            let next_gray = step ^ (step >> 1);
            let bit = (gray ^ next_gray).trailing_zeros() as usize;
            neg_tt = flip_var(neg_tt, bit);
            gray = next_gray;
            f(neg_tt, perm, gray, false);
            f(neg_tt ^ mask, perm, gray, true);
        }
        return;
    }
    for i in 0..n {
        heap_visit(n - 1, cur_tt, perm, k, mask, f);
        let swap_with = if n % 2 == 0 { i } else { 0 };
        if swap_with != n - 1 {
            perm.swap(swap_with, n - 1);
            *cur_tt = swap_vars(*cur_tt, swap_with, n - 1);
        }
    }
}

pub fn npn_canonical(tt: u64, k: u32) -> NpnInfo {
    assert!(k <= 6);
    let mut best_tt: u64 = u64::MAX;
    let mut best_perm: [u8; 6] = [0; 6];
    let mut best_neg: u8 = 0;
    let mut best_out: bool = false;

    visit_npn_transforms(tt, k, |candidate, perm, in_neg, out_neg| {
        if candidate < best_tt {
            best_tt = candidate;
            best_perm = *perm;
            best_neg = in_neg;
            best_out = out_neg;
        }
    });

    NpnInfo {
        canonical_tt: best_tt,
        k,
        input_perm: best_perm,
        input_negation: best_neg,
        output_negation: best_out,
    }
}

pub fn transforms_to_canonical(tt: u64, k: u32, canonical_tt: u64) -> Vec<NpnInfo> {
    assert!(k <= 6);
    let mask = Tt64::mask(k);
    let canonical_tt = canonical_tt & mask;

    let mut out = Vec::new();
    visit_npn_transforms(tt, k, |candidate, perm, in_neg, out_neg| {
        if candidate == canonical_tt {
            out.push(NpnInfo {
                canonical_tt,
                k,
                input_perm: *perm,
                input_negation: in_neg,
                output_negation: out_neg,
            });
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Slow reference implementation to cross-check bit-parallel `apply_transform`.
    fn apply_transform_ref(tt: u64, k: u32, perm: &[u8; 6], in_neg: u8, out_neg: bool) -> u64 {
        let n = 1u64 << k;
        let mut result: u64 = 0;
        let mask = Tt64::mask(k);
        for p in 0..n {
            let mut orig_p: u64 = 0;
            for i in 0..k {
                let mut v = (p >> i) & 1;
                if (in_neg >> i) & 1 == 1 {
                    v ^= 1;
                }
                orig_p |= v << (perm[i as usize] as u64);
            }
            let mut bit = (tt >> orig_p) & 1;
            if out_neg {
                bit ^= 1;
            }
            result |= bit << p;
        }
        result & mask
    }

    #[test]
    fn bit_parallel_apply_transform_matches_reference() {
        let tt = 0xCAFE_BABE_1234_5678u64;
        let perm = [3, 0, 5, 1, 4, 2];
        for in_neg in [0u8, 0b101010, 0b111111, 0b000101] {
            for out_neg in [false, true] {
                assert_eq!(
                    apply_transform(tt, 6, &perm, in_neg, out_neg),
                    apply_transform_ref(tt, 6, &perm, in_neg, out_neg),
                    "mismatch for in_neg={in_neg:#b} out_neg={out_neg}"
                );
            }
        }
    }

    #[test]
    fn canonical_of_const_zero() {
        let info = npn_canonical(0, 2);
        assert_eq!(info.canonical_tt, 0);
    }

    #[test]
    fn and2_and_nand2_same_npn_class() {
        // AND2 over k=2: pattern 11 → bit 3 set → 0x8
        // NAND2 over k=2: ~0x8 & 0xF = 0x7
        let a = npn_canonical(0x8, 2);
        let b = npn_canonical(0x7, 2);
        assert_eq!(a.canonical_tt, b.canonical_tt);
    }

    #[test]
    fn and4_and_and4_with_one_input_inverted_same_class() {
        // AND4: 0x8000 (only 1111)
        // AND4 with input 3 inverted: only 0111 → bit 7 set → 0x0080
        let a = npn_canonical(0x8000, 4);
        let b = npn_canonical(0x0080, 4);
        assert_eq!(
            a.canonical_tt, b.canonical_tt,
            "AND4 and AND4-with-one-inverted-input should share NPN class"
        );
    }

    #[test]
    fn canonical_is_idempotent() {
        let info = npn_canonical(0x6996, 4); // XOR4
        let info2 = npn_canonical(info.canonical_tt, 4);
        assert_eq!(info.canonical_tt, info2.canonical_tt);
    }

    #[test]
    fn transform_round_trip() {
        let tt = 0x8u64; // AND2
        let info = npn_canonical(tt, 2);
        let recomputed = apply_transform(
            tt,
            2,
            &info.input_perm,
            info.input_negation,
            info.output_negation,
        );
        assert_eq!(recomputed, info.canonical_tt);
    }

    #[test]
    fn mux4_npn_round_trip_is_fast_and_exact() {
        // MUX4: (I3 & S0 & S1) | (I2 & !S0 & S1) | (I1 & S0 & !S1) | (I0 & !S0 & !S1)
        let i0 = Tt64::var(0, 6).0;
        let i1 = Tt64::var(1, 6).0;
        let i2 = Tt64::var(2, 6).0;
        let i3 = Tt64::var(3, 6).0;
        let s0 = Tt64::var(4, 6).0;
        let s1 = Tt64::var(5, 6).0;
        let mux4_tt = (i3 & s0 & s1) | (i2 & !s0 & s1) | (i1 & s0 & !s1) | (i0 & !s0 & !s1);
        let info = npn_canonical(mux4_tt, 6);
        assert_eq!(
            apply_transform(
                mux4_tt,
                6,
                &info.input_perm,
                info.input_negation,
                info.output_negation,
            ),
            info.canonical_tt
        );
        let perm = [4, 5, 2, 0, 3, 1];
        let permuted = apply_transform(mux4_tt, 6, &perm, 0b010010, true);
        let info2 = npn_canonical(permuted, 6);
        assert_eq!(info.canonical_tt, info2.canonical_tt);
    }
}
