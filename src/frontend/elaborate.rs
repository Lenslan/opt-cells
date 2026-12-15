use std::collections::{HashMap, HashSet};

use crate::aig::{bitvec, Aig, Edge, NodeId};
use crate::error::{OptCellsError, Span};
use crate::frontend::ast::{
    ArrayIndex, BinOp, BitLiteral, BitSel, ColSel, Decl, Expr, LvalueSel, Program, Stmt, Width,
};

mod check;
pub use check::{check_program, CheckResult};

#[derive(Debug)]
pub struct ElabResult {
    pub aig: Aig,
    /// internal-name -> human label for report display (e.g. "state__3" -> "state[3]")
    pub display_names: HashMap<String, String>,
    /// AIG signal `(node, polarity)` -> user-requested net label for report/Tcl.
    pub net_aliases: HashMap<(NodeId, bool), String>,
}

/// Width of an unsized integer literal in a self-determined context (as in Verilog).
const UNSIZED_WIDTH: u32 = 32;

/// Static type of an expression. All values are unsigned bit vectors.
#[derive(Debug, Clone, Copy)]
struct Ty {
    /// Verilog self-determined width (an unsized literal counts as 32 bits).
    width: u32,
    /// Width ignoring the 32-bit padding of unsized literals: each literal counts
    /// only the bits its value needs. Used to size undeclared intermediates.
    natural: u32,
    /// True when an unsized literal takes part in `width`. Such expressions adapt
    /// to their context instead of triggering width-mismatch errors.
    flex: bool,
}

impl Ty {
    fn sized(width: u32) -> Ty {
        Ty {
            width,
            natural: width,
            flex: false,
        }
    }

    /// Result type of an operator whose operands are extended to a common width.
    fn join(self, other: Ty) -> Ty {
        Ty {
            width: self.width.max(other.width),
            natural: self.natural.max(other.natural),
            flex: self.flex || other.flex,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalShape {
    Bit,
    Vector {
        hi: u32,
        lo: u32,
    },
    Array2D {
        row_hi: u32,
        row_lo: u32,
        bit_hi: u32,
        bit_lo: u32,
    },
}

impl From<Width> for SignalShape {
    fn from(w: Width) -> Self {
        match w {
            Width::Bit => SignalShape::Bit,
            Width::Vector { hi, lo } => SignalShape::Vector { hi, lo },
        }
    }
}

enum RowSel<'a> {
    Static(u32),
    Dynamic(&'a Expr),
}

impl<'a> From<&'a ArrayIndex> for RowSel<'a> {
    fn from(idx: &'a ArrayIndex) -> Self {
        match idx {
            ArrayIndex::Static(r) => RowSel::Static(*r),
            ArrayIndex::Dynamic(e) => RowSel::Dynamic(e),
        }
    }
}

fn bit_key(name: &str, i: u32) -> String {
    format!("{}__{}", name, i)
}

fn bit_label(name: &str, i: u32) -> String {
    format!("{}[{}]", name, i)
}

fn bit_label_2d(name: &str, r: u32, b: u32) -> String {
    format!("{}[{}][{}]", name, r, b)
}

#[derive(Default)]
struct Elaborator {
    /// In check-only mode, track driven ranges without allocating per-bit AIG nodes.
    drivers: Option<check::Drivers>,
    aig: Aig,
    decl_shapes: HashMap<String, SignalShape>,
    inputs: HashSet<String>,
    signals: HashMap<String, Edge>,
    signals_2d: HashMap<(String, u32, u32), Edge>,
    intermediates: HashSet<String>,
    /// Internal names of output bits that already have a driver.
    assigned_outputs: HashSet<String>,
    display: HashMap<String, String>,
    net_aliases: HashMap<(NodeId, bool), String>,
    source_name: String,
    source_text: String,
}

impl Elaborator {
    fn err(&self, message: impl Into<String>, span: Span) -> OptCellsError {
        OptCellsError::Elaborate {
            message: message.into(),
            span,
            source_name: self.source_name.clone(),
            source_text: self.source_text.clone(),
        }
    }

    fn declare(&mut self, d: &Decl) -> Result<(), OptCellsError> {
        match d {
            Decl::Input { name, width, span } => self.declare_input(name, *width, *span),
            Decl::Output { name, width, span } => self.declare_output(name, *width, *span),
        }
    }

    fn declare_input(&mut self, name: &str, w: Width, span: Span) -> Result<(), OptCellsError> {
        if self.decl_shapes.contains_key(name) {
            return Err(self.err(format!("duplicate input declaration: {}", name), span));
        }
        self.decl_shapes
            .insert(name.to_string(), SignalShape::from(w));
        self.inputs.insert(name.to_string());
        if self.drivers.is_some() {
            return Ok(());
        }
        match w {
            Width::Bit => {
                let e = self.aig.add_input(name);
                self.signals.insert(name.to_string(), e);
                self.display.insert(name.to_string(), name.to_string());
            }
            Width::Vector { hi, lo } => {
                let (lo, hi) = (lo.min(hi), lo.max(hi));
                for i in lo..=hi {
                    let internal = bit_key(name, i);
                    let e = self.aig.add_input(&internal);
                    self.signals.insert(internal.clone(), e);
                    self.display.insert(internal, bit_label(name, i));
                }
            }
        }
        Ok(())
    }

    fn declare_output(&mut self, name: &str, w: Width, span: Span) -> Result<(), OptCellsError> {
        if self.decl_shapes.contains_key(name) {
            return Err(self.err(format!("duplicate declaration: {}", name), span));
        }
        self.decl_shapes
            .insert(name.to_string(), SignalShape::from(w));
        Ok(())
    }

    fn get_bit_2d(
        &self,
        name: &str,
        row: u32,
        bit: u32,
        span: Span,
    ) -> Result<Edge, OptCellsError> {
        self.signals_2d
            .get(&(name.to_string(), row, bit))
            .copied()
            .ok_or_else(|| {
                self.err(
                    format!(
                        "signal '{}' used before assignment",
                        bit_label_2d(name, row, bit)
                    ),
                    span,
                )
            })
    }

    fn check_row_bounds(
        &self,
        row: u32,
        row_lo: u32,
        row_hi: u32,
        span: Span,
    ) -> Result<(), OptCellsError> {
        if row < row_lo || row > row_hi {
            return Err(self.err(
                format!("row index {} out of range [{}:{}]", row, row_hi, row_lo),
                span,
            ));
        }
        Ok(())
    }

    fn range_width(&self, lo: u32, hi: u32, span: Span) -> Result<u32, OptCellsError> {
        (hi - lo)
            .checked_add(1)
            .ok_or_else(|| self.err(format!("range [{}:{}] width overflow", hi, lo), span))
    }

    fn select_with_offset(&mut self, lo: u32, entries: &[Edge], idx_bits: &[Edge]) -> Edge {
        if entries.is_empty() {
            return self.aig.const0();
        }
        if lo == 0 {
            return bitvec::select(&mut self.aig, entries, idx_bits);
        }
        if lo <= 64 {
            let mut table = Vec::with_capacity(lo as usize + entries.len());
            table.resize(lo as usize, self.aig.const0());
            table.extend_from_slice(entries);
            return bitvec::select(&mut self.aig, &table, idx_bits);
        }
        if idx_bits.len() < 64 && u64::from(lo) >= (1u64 << idx_bits.len()) {
            return self.aig.const0();
        }
        let lo_bits = (u32::BITS - lo.leading_zeros()) as usize;
        let w = idx_bits.len().max(lo_bits);
        let idx_ext = bitvec::resize(&self.aig, idx_bits.to_vec(), w);
        let lo_const = bitvec::constant(&self.aig, u64::from(lo), w);
        let in_lo = bitvec::ult(&mut self.aig, &idx_ext, &lo_const).inv();
        let shifted = bitvec::sub(&mut self.aig, &idx_ext, &lo_const);
        let val = bitvec::select(&mut self.aig, entries, &shifted);
        self.aig.and(in_lo, val)
    }

    fn check_assign_width(
        &self,
        lhs_width: u32,
        rhs_ty: Ty,
        span: Span,
    ) -> Result<(), OptCellsError> {
        if !rhs_ty.flex && rhs_ty.width > lhs_width {
            return Err(self.err(
                format!(
                    "width mismatch: lhs is {} bits, rhs is {} bits",
                    lhs_width, rhs_ty.width
                ),
                span,
            ));
        }
        Ok(())
    }

    fn select_row_slice(
        &mut self,
        name: &str,
        row_bounds: (u32, u32),
        row: RowSel<'_>,
        bit_bounds: (u32, u32),
        span: Span,
    ) -> Result<Vec<Edge>, OptCellsError> {
        let (row_lo, row_hi) = row_bounds;
        let (b_lo, b_hi) = bit_bounds;
        match row {
            RowSel::Static(r) => {
                self.check_row_bounds(r, row_lo, row_hi, span)?;
                (b_lo..=b_hi)
                    .map(|b| self.get_bit_2d(name, r, b, span))
                    .collect()
            }
            RowSel::Dynamic(r_idx) => {
                let idx_w = self.ty(r_idx)?.width;
                let idx_bits = self.eval(r_idx, idx_w)?;
                let slice_w = self.range_width(b_lo, b_hi, span)?;
                let mut out = Vec::with_capacity(slice_w as usize);
                for b in b_lo..=b_hi {
                    let mut entries = Vec::new();
                    for r in row_lo..=row_hi {
                        entries.push(self.get_bit_2d(name, r, b, span)?);
                    }
                    out.push(self.select_with_offset(row_lo, &entries, &idx_bits));
                }
                Ok(out)
            }
        }
    }

    /// Resolve `name` / `name[i]` / `name[hi:lo]` to the inclusive bit-index range
    /// it denotes, or `None` for a scalar signal.
    fn resolve_sel(
        &self,
        name: &str,
        sel: Option<BitSel>,
        span: Span,
    ) -> Result<Option<(u32, u32)>, OptCellsError> {
        let shape = self
            .decl_shapes
            .get(name)
            .ok_or_else(|| self.err(format!("undefined signal '{}'", name), span))?;
        match (*shape, sel) {
            (SignalShape::Bit, None) => Ok(None),
            (SignalShape::Bit, Some(_)) => Err(self.err(
                format!("signal '{}' is single-bit; cannot index", name),
                span,
            )),
            (SignalShape::Vector { hi, lo }, sel) => {
                let (lo, hi) = (lo.min(hi), lo.max(hi));
                match sel {
                    None => Ok(Some((lo, hi))),
                    Some(BitSel::Index(i)) => {
                        if i < lo || i > hi {
                            return Err(
                                self.err(format!("index {} out of range [{}:{}]", i, hi, lo), span)
                            );
                        }
                        Ok(Some((i, i)))
                    }
                    Some(BitSel::Range { hi: h2, lo: l2 }) => {
                        let (l2, h2) = (l2.min(h2), l2.max(h2));
                        if l2 < lo || h2 > hi {
                            return Err(self.err(
                                format!("slice [{}:{}] out of range [{}:{}]", h2, l2, hi, lo),
                                span,
                            ));
                        }
                        Ok(Some((l2, h2)))
                    }
                }
            }
            (SignalShape::Array2D { .. }, _) => Err(self.err(
                format!("2D array '{}' cannot be resolved as 1D signal", name),
                span,
            )),
        }
    }

    /// Current drivers of a signal reference, least significant bit first.
    fn ref_bits(
        &self,
        name: &str,
        sel: Option<BitSel>,
        span: Span,
    ) -> Result<Vec<Edge>, OptCellsError> {
        match self.resolve_sel(name, sel, span)? {
            None => {
                let e = self.signals.get(name).copied().ok_or_else(|| {
                    self.err(format!("signal '{}' used before assignment", name), span)
                })?;
                Ok(vec![e])
            }
            Some((lo, hi)) => (lo..=hi)
                .map(|i| {
                    self.signals.get(&bit_key(name, i)).copied().ok_or_else(|| {
                        self.err(
                            format!("signal '{}' used before assignment", bit_label(name, i)),
                            span,
                        )
                    })
                })
                .collect(),
        }
    }

    /// Operand width shared by both sides of a comparison. Two explicitly sized
    /// operands must agree; an operand containing an unsized literal adapts.
    fn compare_width(&self, lhs: &Expr, rhs: &Expr, span: Span) -> Result<u32, OptCellsError> {
        let l = self.ty(lhs)?;
        let r = self.ty(rhs)?;
        if !l.flex && !r.flex && l.width != r.width {
            return Err(self.err(
                format!(
                    "width mismatch: lhs is {} bits, rhs is {} bits",
                    l.width, r.width
                ),
                span,
            ));
        }
        Ok(l.width.max(r.width))
    }

    fn concat_items_width(&self, items: &[Expr], span: Span) -> Result<u32, OptCellsError> {
        let mut total = 0u32;
        for item in items {
            let t = self.ty(item)?;
            if t.flex {
                return Err(self.err(
                    "unsized expression not allowed in concatenation; use a sized literal (e.g. 1'b0)",
                    item.span(),
                ));
            }
            total = total
                .checked_add(t.width)
                .ok_or_else(|| self.err("concatenation width overflow", span))?;
        }
        Ok(total)
    }

    fn eval_concat_items(&mut self, items: &[Expr]) -> Result<Vec<Edge>, OptCellsError> {
        let mut bits = Vec::new();
        for item in items.iter().rev() {
            let iw = self.ty(item)?.width;
            bits.extend(self.eval(item, iw)?);
        }
        Ok(bits)
    }

    /// Type-check `e` (recursively) and return its type.
    fn ty(&self, e: &Expr) -> Result<Ty, OptCellsError> {
        match e {
            Expr::Lit {
                value: BitLiteral::Unsized(v),
                ..
            } => Ok(Ty {
                width: UNSIZED_WIDTH,
                natural: (u64::BITS - v.leading_zeros()).max(1),
                flex: true,
            }),
            Expr::Lit {
                value: BitLiteral::Vector { width, .. },
                span,
            } => {
                if *width == 0 {
                    return Err(self.err("literal width must be at least 1", *span));
                }
                Ok(Ty::sized(*width))
            }
            Expr::Ref { name, sel, span } => {
                if let Some(SignalShape::Array2D {
                    row_hi,
                    row_lo,
                    bit_hi,
                    bit_lo,
                }) = self.decl_shapes.get(name).copied()
                {
                    return match *sel {
                        None => {
                            Err(self.err(format!("2D array '{}' requires an index", name), *span))
                        }
                        Some(BitSel::Range { .. }) => Err(self.err(
                            format!("cannot slice outer dimension of 2D array '{}'", name),
                            *span,
                        )),
                        Some(BitSel::Index(r)) => {
                            self.check_row_bounds(r, row_lo, row_hi, *span)?;
                            let width = self.range_width(bit_lo, bit_hi, *span)?;
                            self.check_read(name, (r, r), (bit_lo, bit_hi), *span)?;
                            Ok(Ty::sized(width))
                        }
                    };
                }
                let bits = self.resolve_sel(name, *sel, *span)?.unwrap_or((0, 0));
                let width = self.range_width(bits.0, bits.1, *span)?;
                self.check_read(name, (0, 0), bits, *span)?;
                Ok(Ty::sized(width))
            }
            Expr::DynIndex { name, index, span } => {
                let shape = self
                    .decl_shapes
                    .get(name)
                    .copied()
                    .ok_or_else(|| self.err(format!("undefined signal '{}'", name), *span))?;
                match shape {
                    SignalShape::Bit => Err(self.err(
                        format!("signal '{}' is single-bit; cannot index", name),
                        *span,
                    )),
                    SignalShape::Vector { hi, lo } => {
                        self.ty(index)?;
                        self.check_read(name, (0, 0), (lo.min(hi), lo.max(hi)), *span)?;
                        Ok(Ty::sized(1))
                    }
                    SignalShape::Array2D {
                        row_hi,
                        row_lo,
                        bit_hi,
                        bit_lo,
                    } => {
                        self.ty(index)?;
                        let width = self.range_width(bit_lo, bit_hi, *span)?;
                        self.check_read(name, (row_lo, row_hi), (bit_lo, bit_hi), *span)?;
                        Ok(Ty::sized(width))
                    }
                }
            }
            Expr::Index2D {
                name,
                row,
                col,
                span,
            } => {
                let shape = self
                    .decl_shapes
                    .get(name)
                    .copied()
                    .ok_or_else(|| self.err(format!("undefined signal '{}'", name), *span))?;
                let SignalShape::Array2D {
                    row_hi,
                    row_lo,
                    bit_hi,
                    bit_lo,
                } = shape
                else {
                    return Err(self.err(
                        format!(
                            "signal '{}' is not a 2D array; cannot use 2D indexing",
                            name
                        ),
                        *span,
                    ));
                };
                let rows = match row {
                    ArrayIndex::Static(r) => {
                        self.check_row_bounds(*r, row_lo, row_hi, *span)?;
                        (*r, *r)
                    }
                    ArrayIndex::Dynamic(idx) => {
                        self.ty(idx)?;
                        (row_lo, row_hi)
                    }
                };
                match col {
                    ColSel::Bit(b) => {
                        if *b < bit_lo || *b > bit_hi {
                            return Err(self.err(
                                format!("bit index {} out of range [{}:{}]", b, bit_hi, bit_lo),
                                *span,
                            ));
                        }
                        self.check_read(name, rows, (*b, *b), *span)?;
                        Ok(Ty::sized(1))
                    }
                    ColSel::Range { hi, lo } => {
                        let (l2, h2) = ((*lo).min(*hi), (*lo).max(*hi));
                        if l2 < bit_lo || h2 > bit_hi {
                            return Err(self.err(
                                format!(
                                    "slice [{}:{}] out of range [{}:{}]",
                                    h2, l2, bit_hi, bit_lo
                                ),
                                *span,
                            ));
                        }
                        let width = self.range_width(l2, h2, *span)?;
                        self.check_read(name, rows, (l2, h2), *span)?;
                        Ok(Ty::sized(width))
                    }
                    ColSel::Dynamic(idx) => {
                        self.ty(idx)?;
                        self.check_read(name, rows, (bit_lo, bit_hi), *span)?;
                        Ok(Ty::sized(1))
                    }
                }
            }
            Expr::Not { inner, .. } => {
                self.ty(inner)?;
                Ok(Ty::sized(1))
            }
            Expr::BitNot { inner, .. } => self.ty(inner),
            Expr::And { lhs, rhs, .. } | Expr::Or { lhs, rhs, .. } | Expr::Xor { lhs, rhs, .. } => {
                Ok(self.ty(lhs)?.join(self.ty(rhs)?))
            }
            Expr::Binary {
                op: BinOp::Add | BinOp::Sub | BinOp::Mul,
                lhs,
                rhs,
                ..
            } => Ok(self.ty(lhs)?.join(self.ty(rhs)?)),
            Expr::Binary { lhs, rhs, span, .. }
            | Expr::Eq { lhs, rhs, span }
            | Expr::Neq { lhs, rhs, span } => {
                self.compare_width(lhs, rhs, *span)?;
                Ok(Ty::sized(1))
            }
            Expr::Mux {
                sel,
                if_true,
                if_false,
                span,
            } => {
                let s = self.ty(sel)?;
                if !s.flex && s.width != 1 {
                    return Err(self.err(
                        format!("mux selector must be 1 bit, got {} bits", s.width),
                        *span,
                    ));
                }
                let t = self.ty(if_true)?;
                let f = self.ty(if_false)?;
                if !t.flex && !f.flex && t.width != f.width {
                    return Err(self.err(
                        format!(
                            "mux branch width mismatch: {} bits vs {} bits",
                            t.width, f.width
                        ),
                        *span,
                    ));
                }
                Ok(t.join(f))
            }
            Expr::Concat { items, span } => Ok(Ty::sized(self.concat_items_width(items, *span)?)),
            Expr::Repeat { count, items, span } => {
                if *count == 0 {
                    return Err(self.err("replication count must be at least 1", *span));
                }
                let unit_w = self.concat_items_width(items, *span)?;
                let total = count
                    .checked_mul(unit_w)
                    .ok_or_else(|| self.err("replication width overflow", *span))?;
                Ok(Ty::sized(total))
            }
        }
    }

    /// Evaluate `e` at its own (self-determined) width and reduce it to a truth
    /// value: 1 iff any bit is set.
    fn eval_bool(&mut self, e: &Expr) -> Result<Edge, OptCellsError> {
        let w = self.ty(e)?.width;
        let bits = self.eval(e, w)?;
        Ok(bitvec::reduce_or(&mut self.aig, &bits))
    }

    /// Build `e` as exactly `width` bits (LSB first). Operands of width-preserving
    /// operators are zero-extended or truncated to `width` first, which gives the
    /// same low bits as Verilog's context-determined evaluation.
    fn eval(&mut self, e: &Expr, width: u32) -> Result<Vec<Edge>, OptCellsError> {
        let w = width as usize;
        match e {
            Expr::Lit {
                value: BitLiteral::Unsized(v),
                ..
            } => Ok(bitvec::constant(&self.aig, *v, w)),
            Expr::Lit {
                value: BitLiteral::Vector { width: lw, value },
                ..
            } => {
                let sized = bitvec::constant(&self.aig, *value, *lw as usize);
                Ok(bitvec::resize(&self.aig, sized, w))
            }
            Expr::Ref { name, sel, span } => {
                if let Some(SignalShape::Array2D {
                    row_hi,
                    row_lo,
                    bit_hi,
                    bit_lo,
                }) = self.decl_shapes.get(name).copied()
                {
                    let Some(BitSel::Index(r)) = *sel else {
                        unreachable!("ty() rejects bare or outer-sliced 2D array ref");
                    };
                    let bits = self.select_row_slice(
                        name,
                        (row_lo, row_hi),
                        RowSel::Static(r),
                        (bit_lo, bit_hi),
                        *span,
                    )?;
                    return Ok(bitvec::resize(&self.aig, bits, w));
                }
                let bits = self.ref_bits(name, *sel, *span)?;
                Ok(bitvec::resize(&self.aig, bits, w))
            }
            Expr::DynIndex { name, index, span } => {
                if let Some(SignalShape::Array2D {
                    row_hi,
                    row_lo,
                    bit_hi,
                    bit_lo,
                }) = self.decl_shapes.get(name).copied()
                {
                    let bits = self.select_row_slice(
                        name,
                        (row_lo, row_hi),
                        RowSel::Dynamic(index),
                        (bit_lo, bit_hi),
                        *span,
                    )?;
                    return Ok(bitvec::resize(&self.aig, bits, w));
                }
                let (lo, _) = self
                    .resolve_sel(name, None, *span)?
                    .expect("ty() rejects dynamic index on scalars");
                let bits = self.ref_bits(name, None, *span)?;
                let index_width = self.ty(index)?.width;
                let index_bits = self.eval(index, index_width)?;
                let bit = self.select_with_offset(lo, &bits, &index_bits);
                Ok(bitvec::resize(&self.aig, vec![bit], w))
            }
            Expr::Index2D {
                name,
                row,
                col,
                span,
            } => {
                let Some(SignalShape::Array2D {
                    row_hi,
                    row_lo,
                    bit_hi,
                    bit_lo,
                }) = self.decl_shapes.get(name).copied()
                else {
                    unreachable!("ty() validates 2D array target");
                };
                match col {
                    ColSel::Bit(b) => {
                        let bits = self.select_row_slice(
                            name,
                            (row_lo, row_hi),
                            row.into(),
                            (*b, *b),
                            *span,
                        )?;
                        Ok(bitvec::resize(&self.aig, bits, w))
                    }
                    ColSel::Range { hi, lo } => {
                        let (l2, h2) = ((*lo).min(*hi), (*lo).max(*hi));
                        let bits = self.select_row_slice(
                            name,
                            (row_lo, row_hi),
                            row.into(),
                            (l2, h2),
                            *span,
                        )?;
                        Ok(bitvec::resize(&self.aig, bits, w))
                    }
                    ColSel::Dynamic(c_idx) => {
                        let row_bits = self.select_row_slice(
                            name,
                            (row_lo, row_hi),
                            row.into(),
                            (bit_lo, bit_hi),
                            *span,
                        )?;
                        let c_w = self.ty(c_idx)?.width;
                        let c_bits = self.eval(c_idx, c_w)?;
                        let bit = self.select_with_offset(bit_lo, &row_bits, &c_bits);
                        Ok(bitvec::resize(&self.aig, vec![bit], w))
                    }
                }
            }
            Expr::Not { inner, .. } => {
                let truth = self.eval_bool(inner)?;
                Ok(bitvec::resize(&self.aig, vec![truth.inv()], w))
            }
            Expr::BitNot { inner, .. } => {
                Ok(self.eval(inner, width)?.iter().map(|b| b.inv()).collect())
            }
            Expr::And { lhs, rhs, .. } | Expr::Or { lhs, rhs, .. } | Expr::Xor { lhs, rhs, .. } => {
                let l = self.eval(lhs, width)?;
                let r = self.eval(rhs, width)?;
                Ok(l.into_iter()
                    .zip(r)
                    .map(|(a, b)| match e {
                        Expr::And { .. } => self.aig.and(a, b),
                        Expr::Or { .. } => self.aig.or(a, b),
                        _ => self.aig.xor(a, b),
                    })
                    .collect())
            }
            Expr::Binary {
                op: op @ (BinOp::Add | BinOp::Sub | BinOp::Mul),
                lhs,
                rhs,
                ..
            } => {
                let l = self.eval(lhs, width)?;
                let r = self.eval(rhs, width)?;
                Ok(match op {
                    BinOp::Add => {
                        let zero = self.aig.const0();
                        bitvec::add(&mut self.aig, &l, &r, zero)
                    }
                    BinOp::Sub => bitvec::sub(&mut self.aig, &l, &r),
                    _ => bitvec::mul(&mut self.aig, &l, &r),
                })
            }
            Expr::Binary { op, lhs, rhs, span } => {
                let cw = self.compare_width(lhs, rhs, *span)?;
                let l = self.eval(lhs, cw)?;
                let r = self.eval(rhs, cw)?;
                let bit = match op {
                    BinOp::Lt => bitvec::ult(&mut self.aig, &l, &r),
                    BinOp::Gt => bitvec::ult(&mut self.aig, &r, &l),
                    BinOp::Le => bitvec::ult(&mut self.aig, &r, &l).inv(),
                    _ => bitvec::ult(&mut self.aig, &l, &r).inv(),
                };
                Ok(bitvec::resize(&self.aig, vec![bit], w))
            }
            Expr::Eq { lhs, rhs, span } | Expr::Neq { lhs, rhs, span } => {
                let cw = self.compare_width(lhs, rhs, *span)?;
                let l = self.eval(lhs, cw)?;
                let r = self.eval(rhs, cw)?;
                let equal = bitvec::eq(&mut self.aig, &l, &r);
                let bit = if matches!(e, Expr::Neq { .. }) {
                    equal.inv()
                } else {
                    equal
                };
                Ok(bitvec::resize(&self.aig, vec![bit], w))
            }
            Expr::Mux {
                sel,
                if_true,
                if_false,
                ..
            } => {
                let s = self.eval_bool(sel)?;
                let t = self.eval(if_true, width)?;
                let f = self.eval(if_false, width)?;
                Ok(t.into_iter()
                    .zip(f)
                    .map(|(a, b)| bitvec::mux(&mut self.aig, s, a, b))
                    .collect())
            }
            Expr::Concat { items, .. } => {
                let bits = self.eval_concat_items(items)?;
                Ok(bitvec::resize(&self.aig, bits, w))
            }
            Expr::Repeat { count, items, .. } => {
                let unit = self.eval_concat_items(items)?;
                let mut bits = Vec::with_capacity(unit.len() * (*count as usize));
                for _ in 0..*count {
                    bits.extend_from_slice(&unit);
                }
                Ok(bitvec::resize(&self.aig, bits, w))
            }
        }
    }

    fn record_net_alias(&mut self, label: String, edge: Edge) {
        if label.starts_with("eco_") {
            self.net_aliases.insert((edge.node, edge.invert), label);
        }
    }

    /// First assignment to an undeclared name defines an intermediate signal whose
    /// width follows the right-hand side.
    fn define_intermediate(&mut self, s: &Stmt, rhs_ty: Ty) -> Result<(), OptCellsError> {
        let name = &s.lhs.name;
        if s.lhs.sel.is_some() {
            return Err(self.err(
                format!("assignment to undeclared signal '{}'", name),
                s.lhs.span,
            ));
        }
        let width = rhs_ty.natural;
        let shape = if width == 1 {
            SignalShape::Bit
        } else {
            SignalShape::Vector {
                hi: width - 1,
                lo: 0,
            }
        };
        if let Some(drivers) = &mut self.drivers {
            drivers.insert(name, 0, 0, width - 1);
            self.decl_shapes.insert(name.clone(), shape);
            self.intermediates.insert(name.clone());
            return Ok(());
        }
        let bits = self.eval(&s.rhs, width)?;
        self.intermediates.insert(name.clone());
        self.decl_shapes.insert(name.clone(), shape);
        if width == 1 {
            self.signals.insert(name.clone(), bits[0]);
            self.record_net_alias(name.clone(), bits[0]);
        } else {
            for (i, bit) in bits.into_iter().enumerate() {
                let i = i as u32;
                self.signals.insert(bit_key(name, i), bit);
                self.record_net_alias(bit_label(name, i), bit);
            }
        }
        Ok(())
    }

    /// Stage 1: pre-scan statements for undeclared signals assigned with 1D or 2D
    /// indexed selectors and register each as a `Vector` or `Array2D` intermediate.
    fn prescan_intermediates(&mut self, stmts: &[Stmt]) {
        // Pass 1a: identify undeclared names that appear with 2D LHS selectors.
        let mut is_2d: HashSet<String> = HashSet::new();
        for s in stmts {
            let name = &s.lhs.name;
            if self.decl_shapes.contains_key(name) {
                continue;
            }
            if matches!(s.lhs.sel, Some(LvalueSel::Two { .. })) {
                is_2d.insert(name.clone());
            }
        }

        // Pass 1b: aggregate bounds separately for 2D arrays and 1D vectors.
        struct Bounds2D {
            row_lo: u32,
            row_hi: u32,
            bits: Option<(u32, u32)>,
        }
        let mut bounds_2d: HashMap<String, Bounds2D> = HashMap::new();
        let mut bounds_1d: HashMap<String, (u32, u32)> = HashMap::new();
        for s in stmts {
            let name = &s.lhs.name;
            if self.decl_shapes.contains_key(name) {
                continue;
            }
            if is_2d.contains(name) {
                match s.lhs.sel {
                    Some(LvalueSel::Two { row, col }) => {
                        let (b_lo, b_hi) = match col {
                            BitSel::Index(b) => (b, b),
                            BitSel::Range { hi, lo } => (lo.min(hi), lo.max(hi)),
                        };
                        bounds_2d
                            .entry(name.clone())
                            .and_modify(|b| {
                                b.row_lo = b.row_lo.min(row);
                                b.row_hi = b.row_hi.max(row);
                                b.bits = Some(match b.bits {
                                    Some((cur_lo, cur_hi)) => (cur_lo.min(b_lo), cur_hi.max(b_hi)),
                                    None => (b_lo, b_hi),
                                });
                            })
                            .or_insert(Bounds2D {
                                row_lo: row,
                                row_hi: row,
                                bits: Some((b_lo, b_hi)),
                            });
                    }
                    Some(LvalueSel::One(BitSel::Index(row))) => {
                        // Record row bound; inner bit bounds come from the Two assignment(s).
                        bounds_2d
                            .entry(name.clone())
                            .and_modify(|b| {
                                b.row_lo = b.row_lo.min(row);
                                b.row_hi = b.row_hi.max(row);
                            })
                            .or_insert(Bounds2D {
                                row_lo: row,
                                row_hi: row,
                                bits: None,
                            });
                    }
                    _ => {}
                }
            } else if let Some(LvalueSel::One(sel)) = s.lhs.sel {
                let (lo, hi) = match sel {
                    BitSel::Index(i) => (i, i),
                    BitSel::Range { hi, lo } => (lo.min(hi), lo.max(hi)),
                };
                bounds_1d
                    .entry(name.clone())
                    .and_modify(|(cur_lo, cur_hi)| {
                        *cur_lo = (*cur_lo).min(lo);
                        *cur_hi = (*cur_hi).max(hi);
                    })
                    .or_insert((lo, hi));
            }
        }

        for (name, b) in bounds_2d {
            let (bit_lo, bit_hi) = b
                .bits
                .expect("every 2D array in is_2d has at least one Two assignment");
            self.decl_shapes.insert(
                name.clone(),
                SignalShape::Array2D {
                    row_hi: b.row_hi,
                    row_lo: b.row_lo,
                    bit_hi,
                    bit_lo,
                },
            );
            self.intermediates.insert(name);
        }
        for (name, (lo, hi)) in bounds_1d {
            self.decl_shapes
                .insert(name.clone(), SignalShape::Vector { hi, lo });
            self.intermediates.insert(name);
        }
    }

    fn assign_stmt(&mut self, s: &Stmt) -> Result<(), OptCellsError> {
        let rhs_ty = self.ty(&s.rhs)?;
        let name = &s.lhs.name;
        if self.inputs.contains(name) {
            return Err(self.err(format!("cannot assign to input '{}'", name), s.lhs.span));
        }
        let Some(target_shape) = self.decl_shapes.get(name).copied() else {
            return self.define_intermediate(s, rhs_ty);
        };

        if let SignalShape::Array2D { bit_hi, bit_lo, .. } = target_shape {
            let (row, lo, hi) = match s.lhs.sel {
                None => {
                    return Err(self.err(
                        format!("2D array '{}' requires row index on lhs", name),
                        s.lhs.span,
                    ));
                }
                Some(LvalueSel::One(BitSel::Range { .. })) => {
                    return Err(self.err(
                        format!("cannot slice outer dimension of 2D array '{}'", name),
                        s.lhs.span,
                    ));
                }
                Some(LvalueSel::One(BitSel::Index(row))) => (row, bit_lo, bit_hi),
                Some(LvalueSel::Two { row, col }) => match col {
                    BitSel::Index(b) => (row, b, b),
                    BitSel::Range { hi, lo } => (row, lo.min(hi), lo.max(hi)),
                },
            };
            let lhs_width = self.range_width(lo, hi, s.lhs.span)?;
            self.check_assign_width(lhs_width, rhs_ty, s.span)?;
            if self.drivers.is_some() {
                return self.check_write(s, row, lo, hi);
            }
            for b in lo..=hi {
                if self.signals_2d.contains_key(&(name.clone(), row, b)) {
                    return Err(self.err(
                        format!(
                            "duplicate assignment to intermediate signal '{}'",
                            bit_label_2d(name, row, b)
                        ),
                        s.lhs.span,
                    ));
                }
            }
            let bits = self.eval(&s.rhs, lhs_width)?;
            for (b, bit) in (lo..=hi).zip(bits) {
                self.signals_2d.insert((name.clone(), row, b), bit);
                self.record_net_alias(bit_label_2d(name, row, b), bit);
            }
            return Ok(());
        }

        let is_intermediate = self.intermediates.contains(name);

        let bit_sel = match s.lhs.sel {
            None => None,
            Some(LvalueSel::One(sel)) => Some(sel),
            Some(LvalueSel::Two { .. }) => {
                return Err(self.err(
                    format!(
                        "signal '{}' is not a 2D array; cannot use 2D indexing",
                        name
                    ),
                    s.lhs.span,
                ));
            }
        };

        let (lo, hi) = match (target_shape, bit_sel) {
            (SignalShape::Bit, None) => (0, 0),
            (SignalShape::Bit, Some(_)) => {
                return Err(self.err(
                    format!(
                        "signal '{}' is single-bit; cannot use bit index on lhs",
                        name
                    ),
                    s.lhs.span,
                ))
            }
            (SignalShape::Vector { .. }, sel) => self
                .resolve_sel(name, sel, s.lhs.span)?
                .expect("vector signal resolves to a range"),
            (SignalShape::Array2D { .. }, _) => unreachable!("handled above"),
        };

        let lhs_width = self.range_width(lo, hi, s.lhs.span)?;
        self.check_assign_width(lhs_width, rhs_ty, s.span)?;
        if self.drivers.is_some() {
            return self.check_write(s, 0, lo, hi);
        }
        // (internal name, display label) of every bit driven, LSB first.
        let targets: Vec<_> = if target_shape == SignalShape::Bit {
            vec![(name.clone(), name.clone())]
        } else {
            (lo..=hi)
                .map(|i| (bit_key(name, i), bit_label(name, i)))
                .collect()
        };

        if is_intermediate {
            if let Some((_, label)) = targets
                .iter()
                .find(|(internal, _)| self.signals.contains_key(internal))
            {
                return Err(self.err(
                    format!("duplicate assignment to intermediate signal '{}'", label),
                    s.lhs.span,
                ));
            }
            let bits = self.eval(&s.rhs, lhs_width)?;
            for ((internal, label), bit) in targets.into_iter().zip(bits) {
                self.signals.insert(internal, bit);
                self.record_net_alias(label, bit);
            }
            return Ok(());
        }

        if let Some((_, label)) = targets
            .iter()
            .find(|(internal, _)| self.assigned_outputs.contains(internal))
        {
            return Err(self.err(
                format!("duplicate assignment to output '{}'", label),
                s.lhs.span,
            ));
        }

        let bits = self.eval(&s.rhs, lhs_width)?;
        for ((internal, label), bit) in targets.into_iter().zip(bits) {
            self.assigned_outputs.insert(internal.clone());
            self.signals.insert(internal.clone(), bit);
            self.aig.add_output(&internal, bit);
            self.display.insert(internal, label);
        }
        Ok(())
    }
}

pub fn elaborate(
    program: &Program,
    source_name: &str,
    source_text: &str,
) -> Result<ElabResult, OptCellsError> {
    let mut el = Elaborator {
        source_name: source_name.into(),
        source_text: source_text.into(),
        ..Default::default()
    };
    for d in &program.decls {
        el.declare(d)?;
    }
    el.prescan_intermediates(&program.stmts);
    for s in &program.stmts {
        el.assign_stmt(s)?;
    }
    Ok(ElabResult {
        aig: el.aig,
        display_names: el.display,
        net_aliases: el.net_aliases,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::parser::program_parser;
    use chumsky::Parser;

    fn elab(src: &str) -> ElabResult {
        let prog = program_parser()
            .parse(src)
            .into_result()
            .expect("parse failed");
        elaborate(&prog, "test", src).expect("elaborate failed")
    }

    fn elab_err(src: &str) -> String {
        let prog = program_parser().parse(src).into_result().expect("parse ok");
        format!("{}", elaborate(&prog, "test", src).unwrap_err())
    }

    #[test]
    fn nand_example() {
        let r = elab("input a, b; output y; y = !(a & b);");
        // 1 const0 + 2 PIs + 1 AND = 4 nodes
        assert_eq!(r.aig.num_nodes(), 4);
        let (name, edge) = &r.aig.outputs()[0];
        assert_eq!(name, "y");
        assert!(edge.invert);
    }

    #[test]
    fn shared_subexpression() {
        let r = elab("input a, b; output o1, o2; o1 = a & b; o2 = (a & b) | a;");
        assert!(r.aig.num_nodes() < 7); // would be larger without share
    }

    #[test]
    fn undefined_signal_errors() {
        assert!(elab_err("input a; output y; y = a & b;").contains("undefined"));
    }

    #[test]
    fn multi_bit_lhs_drives_every_bit_zero_extended() {
        let r = elab("input a; output y[3:0]; y = a;");
        let outs = r.aig.outputs();
        let names: Vec<&str> = outs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["y__0", "y__1", "y__2", "y__3"]);
        assert_eq!(outs[1].1, r.aig.const0());
        assert_eq!(r.display_names["y__3"], "y[3]");
    }

    #[test]
    fn decode_example_state_eq_0111() {
        let r = elab("input state[3:0]; output decoded; decoded = (state == 4'b0111);");
        assert_eq!(r.aig.outputs().len(), 1);
        let (name, _edge) = &r.aig.outputs()[0];
        assert_eq!(name, "decoded");
    }

    #[test]
    fn width_mismatch_in_eq() {
        assert!(elab_err("input s[3:0]; output y; y = (s == 3'b011);").contains("width mismatch"));
    }

    #[test]
    fn compare_with_constant_adds_no_padding_logic() {
        // The 32-bit zero extension of `cnt` and `10` must fold away completely.
        let r = elab("input cnt[3:0]; output y; y = cnt < 10;");
        assert!(r.aig.num_nodes() <= 5 + 4, "nodes = {}", r.aig.num_nodes());
    }

    #[test]
    fn intermediate_width_follows_operands_not_literal_padding() {
        // t is 4 bits (wraps); u is 3 bits because 5 needs three.
        let r = elab("input a[3:0]; output y, z; t = a + 1; u = 5; y = t[3]; z = u[2];");
        assert_eq!(r.aig.outputs().len(), 2);
        assert!(elab_err("input a[3:0]; output y; t = a + 1; y = t[4];").contains("out of range"));
    }

    #[test]
    fn eco_vector_intermediate_aliases_each_bit() {
        let r = elab("input a[1:0], b[1:0]; output y; eco_s = a ^ b; y = eco_s[0] & eco_s[1];");
        let mut labels: Vec<&str> = r.net_aliases.values().map(|s| s.as_str()).collect();
        labels.sort();
        assert_eq!(labels, ["eco_s[0]", "eco_s[1]"]);
    }

    #[test]
    fn explicit_range_intermediate_preserves_carry() {
        // tmp[4:0] evaluates a[3:0] + b[3:0] in 5-bit context so carry is kept in tmp[4].
        let r = elab("input a[3:0], b[3:0]; output c; tmp[4:0] = a + b; c = tmp[4];");
        assert_eq!(r.aig.outputs().len(), 1);
        assert_ne!(r.aig.outputs()[0].1, r.aig.const0());
    }

    #[test]
    fn split_bit_and_slice_intermediate_assignments() {
        let r = elab(
            "input a, b, c[1:0]; output y[3:0];
             tmp[0] = a;
             tmp[3:2] = c;
             tmp[1] = tmp[0] ^ b;
             y = tmp;",
        );
        assert_eq!(r.aig.outputs().len(), 4);
    }

    #[test]
    fn single_bit_indexed_intermediate_works_as_whole_and_indexed() {
        let r = elab("input a; output y, z; tmp[0] = a; y = tmp; z = tmp[0];");
        assert_eq!(r.aig.outputs().len(), 2);
    }

    #[test]
    fn eco_indexed_intermediate_records_per_bit_aliases() {
        let r = elab(
            "input a, b, c, d; output y;
             eco_bus[0] = a & b;
             eco_bus[1] = c | d;
             y = eco_bus[0] ^ eco_bus[1];",
        );
        let mut labels: Vec<&str> = r.net_aliases.values().map(|s| s.as_str()).collect();
        labels.sort();
        assert_eq!(labels, ["eco_bus[0]", "eco_bus[1]"]);
    }

    #[test]
    fn indexed_intermediate_errors_on_duplicate_or_overlapping_bits() {
        assert!(
            elab_err("input a, b; output y; t[0] = a; t[0] = b; y = t[0];")
                .contains("duplicate assignment")
        );
        assert!(
            elab_err("input a[2:0], b[1:0]; output y; t[2:0] = a; t[3:2] = b; y = t[0];")
                .contains("duplicate assignment")
        );
        assert!(elab_err("input a, b; output y; t = a; t[0] = b; y = t[0];")
            .contains("duplicate assignment"));
    }

    #[test]
    fn indexed_intermediate_errors_on_unassigned_bit_or_gap() {
        assert!(
            elab_err("input a, b; output y[1:0]; t[0] = a; y = t; t[1] = b;")
                .contains("used before assignment")
        );
        assert!(
            elab_err("input a, b; output y[2:0]; t[0] = a; t[2] = b; y = t;")
                .contains("used before assignment")
        );
        // Accessing only the assigned bits of a sparse intermediate is valid.
        let r = elab("input a, b; output y; t[0] = a; t[2] = b; y = t[0] & t[2];");
        assert_eq!(r.aig.outputs().len(), 1);
    }

    #[test]
    fn indexed_intermediate_rejects_wider_rhs_and_out_of_range_read() {
        assert!(
            elab_err("input a[3:0]; output y; t[1:0] = a; y = t[0];").contains("width mismatch")
        );
        assert!(elab_err("input a; output y; t[0] = a; y = t[1];").contains("out of range"));
    }

    #[test]
    fn concat_orders_msb_first() {
        // y[1:0] = {1'b1, 1'b0} => y[0]=0, y[1]=1
        let r = elab("output y[1:0]; y = {1'b1, 1'b0};");
        let outs = r.aig.outputs();
        assert_eq!(outs[0].1, r.aig.const0());
        assert_eq!(outs[1].1, r.aig.const1());
    }

    #[test]
    fn repeat_duplicates_inner_concat() {
        // y[5:0] = {3{2'b10}} => 6'b101010
        let r = elab("output y[5:0]; y = {3{2'b10}};");
        let outs = r.aig.outputs();
        let bits: Vec<bool> = outs.iter().map(|(_, e)| *e == r.aig.const1()).collect();
        assert_eq!(bits, [false, true, false, true, false, true]);
    }

    #[test]
    fn concat_rejects_unsized_literal_and_zero_repeat() {
        assert!(elab_err("input a; output y[1:0]; y = {a, 0};").contains("unsized"));
        assert!(elab_err("input a[3:0]; output y[4:0]; y = {1'b0, a + 1};").contains("unsized"));
        assert!(elab_err("input a; output y; y = {0{a}};").contains("at least 1"));
    }

    #[test]
    fn concat_allows_comparison_and_logical_not() {
        let r = elab("input cnt[3:0], a; output y[2:0]; y = {cnt == 0, !a, cnt < 10};");
        assert_eq!(r.aig.outputs().len(), 3);
    }

    #[test]
    fn array2d_slice_and_whole_row_assignment_preserves_carry() {
        let r = elab(
            "input a[3:0], b[3:0], c[3:0], d[3:0]; output y, z;
             arr[0][4:0] = a + b;
             arr[1] = c + d;
             y = arr[0][4];
             z = arr[1][4];",
        );
        assert_eq!(r.aig.outputs().len(), 2);
        assert_ne!(r.aig.outputs()[0].1, r.aig.const0());
        assert_ne!(r.aig.outputs()[1].1, r.aig.const0());
    }

    #[test]
    fn array2d_whole_row_before_2d_def_works() {
        // Prescan classifies arr as 2D regardless of statement order.
        let r = elab(
            "input a[3:0], b[3:0]; output y[3:0];
             arr[0] = a;
             arr[1][3:0] = b;
             y = arr[0] ^ arr[1];",
        );
        assert_eq!(r.aig.outputs().len(), 4);
    }

    #[test]
    fn array2d_all_static_and_dynamic_read_forms() {
        let r = elab(
            "input a[3:0], b[3:0], r_idx, c_idx[1:0];
             output o_row[3:0], o_drow[3:0], o_bit, o_slice[1:0], o_drow_bit, o_drow_slice[1:0], o_srow_dbit, o_dd;
             arr[0][3:0] = a;
             arr[1][1:0] = b[1:0];
             arr[1][3:2] = b[3:2];
             o_row = arr[0];
             o_drow = arr[r_idx];
             o_bit = arr[1][2];
             o_slice = arr[0][2:1];
             o_drow_bit = arr[r_idx][3];
             o_drow_slice = arr[r_idx][2:1];
             o_srow_dbit = arr[1][c_idx];
             o_dd = arr[r_idx][c_idx];",
        );
        assert_eq!(r.aig.outputs().len(), 4 + 4 + 1 + 2 + 1 + 2 + 1 + 1);
    }

    #[test]
    fn array2d_nonzero_lower_bounds_and_single_bit_elements() {
        let r = elab(
            "input a[1:0], b[1:0], sel[1:0]; output y[1:0];
             arr[1][3:2] = a;
             arr[2][3:2] = b;
             y = arr[sel];",
        );
        assert_eq!(r.aig.outputs().len(), 2);

        let r2 = elab(
            "input a, b, sel; output y, z;
             m[0][0] = a;
             m[1][0] = b;
             y = m[sel];
             z = m[1][0];",
        );
        assert_eq!(r2.aig.outputs().len(), 2);
    }

    #[test]
    fn array2d_strict_width_checks() {
        // Single-bracket-only undeclared signal stays 1D bit vector and rejects wider RHS!
        assert!(elab_err("input a[3:0]; output y; t[0] = a; y = t[0];").contains("width mismatch"));
        // 2D element slice rejects wider RHS
        assert!(
            elab_err("input a[3:0]; output y; arr[0][1:0] = a; y = arr[0][0];")
                .contains("width mismatch")
        );
        // 2D whole-row assignment rejects RHS wider than unified bit width
        assert!(elab_err(
            "input a[2:0], b[3:0]; output y;
             arr[0][2:0] = a;
             arr[1] = b;
             y = arr[0][0];"
        )
        .contains("width mismatch"));
        // 2D whole-row read width is checked in comparison and output assignment
        assert!(
            elab_err("input a[3:0]; output y; arr[0][3:0] = a; y = (arr[0] == 3'b010);")
                .contains("width mismatch")
        );
        assert!(elab_err(
            "input a[3:0], sel; output y[2:0];
             arr[0][3:0] = a; arr[1][3:0] = ~a;
             y = arr[sel];"
        )
        .contains("width mismatch"));
    }

    #[test]
    fn array2d_duplicate_unassigned_oob_and_invalid_shape_errors() {
        // Duplicate bit / overlapping slice / whole-row + bit mix
        assert!(
            elab_err("input a, b; output y; arr[0][0] = a; arr[0][0] = b; y = arr[0][0];")
                .contains("duplicate assignment")
        );
        assert!(elab_err(
            "input a[2:0], b[1:0]; output y;
             arr[0][2:0] = a; arr[0][3:2] = b; y = arr[0][0];"
        )
        .contains("duplicate assignment"));
        assert!(elab_err(
            "input a[1:0], b; output y;
             arr[0][1:0] = a; arr[0] = a; y = arr[0][0];"
        )
        .contains("duplicate assignment"));
        assert!(elab_err(
            "input a[1:0], b; output y;
             arr[1][1:0] = a; arr[0] = a; arr[0][1] = b; y = arr[0][0];"
        )
        .contains("duplicate assignment"));

        // Partial row: reading assigned slice is OK, reading unassigned bit/row errors
        let ok = elab(
            "input a[3:0], b[1:0], sel; output y[1:0];
             arr[0][3:0] = a;
             arr[1][1:0] = b;
             y = arr[sel][1:0];",
        );
        assert_eq!(ok.aig.outputs().len(), 2);

        assert!(elab_err(
            "input a[3:0], b[1:0]; output y[3:0];
             arr[0][3:0] = a; arr[1][1:0] = b; y = arr[1];"
        )
        .contains("used before assignment"));
        assert!(elab_err(
            "input a[3:0], b[3:0], sel; output y[3:0];
             arr[0][3:0] = a; arr[2][3:0] = b; y = arr[sel];"
        )
        .contains("used before assignment"));
        assert!(elab_err(
            "input a[3:0], b[3:0]; output y[3:0];
             arr[0][3:0] = a; arr[2][3:0] = b; y = arr[1];"
        )
        .contains("used before assignment"));

        // Out of range row or bit
        assert!(
            elab_err("input a[1:0]; output y; arr[0][1:0] = a; y = arr[1][0];")
                .contains("out of range")
        );
        assert!(
            elab_err("input a[1:0]; output y; arr[0][1:0] = a; y = arr[0][2];")
                .contains("out of range")
        );
        assert!(
            elab_err("input a[1:0]; output y[1:0]; arr[0][1:0] = a; y = arr[0][2:1];")
                .contains("out of range")
        );

        // Bare 2D ref / outer slice / bare 2D lhs / outer slice lhs
        assert!(
            elab_err("input a[1:0]; output y[1:0]; arr[0][1:0] = a; y = arr;")
                .contains("requires an index")
        );
        assert!(
            elab_err("input a[1:0]; output y[1:0]; arr[0][1:0] = a; y = arr[0:0];")
                .contains("outer dimension")
        );
        assert!(
            elab_err("input a[1:0]; output y; arr[0][1:0] = a; arr = a; y = arr[0][0];")
                .contains("requires row index")
        );
        assert!(
            elab_err("input a[1:0]; output y; arr[0][1:0] = a; arr[0:0] = a; y = arr[0][0];")
                .contains("outer dimension")
        );

        // 2D indexing on non-2D signals (input, output, 1D intermediate)
        assert!(elab_err("input a[3:0]; output y; y = a[0][1];").contains("not a 2D array"));
        assert!(elab_err("input a; output y[3:0]; y[0][0] = a;").contains("not a 2D array"));
        assert!(elab_err("input a[3:0]; output y; a[0][0] = 1'b0; y = 0;")
            .contains("cannot assign to input"));
        assert!(
            elab_err("input a[1:0]; output y; t[1:0] = a; y = t[0][0];").contains("not a 2D array")
        );
    }

    #[test]
    fn eco_array2d_records_per_bit_aliases() {
        let r = elab(
            "input a, b, c, d; output y;
             eco_mat[0][0] = a & b;
             eco_mat[0][1] = c | d;
             y = eco_mat[0][0] ^ eco_mat[0][1];",
        );
        let mut labels: Vec<&str> = r.net_aliases.values().map(|s| s.as_str()).collect();
        labels.sort();
        assert_eq!(labels, ["eco_mat[0][0]", "eco_mat[0][1]"]);
    }

    #[test]
    fn array2d_extreme_bounds_overflow_and_large_offset() {
        // Range width overflow (u32::MAX - 0 + 1) on unified bit bounds and explicit slice
        assert!(elab_err(
            "input a, b; output y;
             arr[0][0] = a;
             arr[1][4294967295] = b;
             y = arr[0];"
        )
        .contains("width overflow"));
        assert!(elab_err("output y; arr[0][4294967295:0] = 0; y = 0;").contains("width overflow"));

        // Large row offset with narrow dynamic selector folds to const0 without OOM
        let r_narrow = elab(
            "input a, sel; output y;
             arr[4294967295][0] = a;
             y = arr[sel][0];",
        );
        assert_eq!(r_narrow.aig.outputs()[0].1, r_narrow.aig.const0());

        // Large row offset with 32-bit dynamic selector succeeds without OOM and is non-const0
        let r_wide = elab(
            "input a, sel[31:0]; output y;
             arr[4294967295][0] = a;
             y = arr[sel][0];",
        );
        assert_ne!(r_wide.aig.outputs()[0].1, r_wide.aig.const0());

        // Large column offset with narrow dynamic selector folds to const0 without OOM
        let r_col = elab(
            "input a, sel; output y;
             arr[0][4294967295] = a;
             y = arr[0][sel];",
        );
        assert_eq!(r_col.aig.outputs()[0].1, r_col.aig.const0());

        // Large row offset (> 64) with reachable 8-bit dynamic selector succeeds and is non-const0
        let r_off100 = elab(
            "input a[1:0], b[1:0], sel[7:0]; output y[1:0];
             arr[100][1:0] = a;
             arr[101][1:0] = b;
             y = arr[sel];",
        );
        assert_eq!(r_off100.aig.outputs().len(), 2);
        assert_ne!(r_off100.aig.outputs()[0].1, r_off100.aig.const0());
        assert_ne!(r_off100.aig.outputs()[1].1, r_off100.aig.const0());
    }

    #[test]
    fn array2d_reversed_range_lhs_and_rhs() {
        let r = elab("input a[2:0]; output y[2:0]; arr[0][1:3] = a; y = arr[0][1:3];");
        assert_eq!(r.aig.outputs().len(), 3);
        for (_, edge) in r.aig.outputs() {
            assert_ne!(*edge, r.aig.const0());
        }
    }

    #[test]
    fn array2d_additional_error_paths() {
        // Partial row read via dynamic column and via dynamic row + static bit
        assert!(elab_err(
            "input a[3:0], b[1:0], c_idx[1:0]; output y;
             arr[0][3:0] = a; arr[1][1:0] = b; y = arr[1][c_idx];"
        )
        .contains("used before assignment"));
        assert!(elab_err(
            "input a[3:0], b[1:0], sel; output y;
             arr[0][3:0] = a; arr[1][1:0] = b; y = arr[sel][2];"
        )
        .contains("used before assignment"));

        // Static single-bracket OOB row read
        assert!(
            elab_err("input a[1:0]; output y[1:0]; arr[0][1:0] = a; y = arr[1];")
                .contains("out of range")
        );

        // Undefined signal in Index2D
        assert!(elab_err("output y; y = ghost[0][0];").contains("undefined signal"));

        // 2D single-bit assignment width mismatch
        assert!(
            elab_err("input a[1:0]; output y; arr[0][0] = a; y = arr[0][0];")
                .contains("width mismatch")
        );

        // 2D row as mux selector width > 1 and mux branch width mismatch with 2D rows
        assert!(elab_err(
            "input a[1:0], x, z; output y;
             arr[0][1:0] = a; y = arr[0] ? x : z;"
        )
        .contains("mux selector must be 1 bit"));
        assert!(elab_err(
            "input a[1:0], b[2:0], s; output y[2:0];
             arr[0][1:0] = a; y = s ? arr[0] : b;"
        )
        .contains("mux branch width mismatch"));

        // Self-reference before assignment
        assert!(elab_err("output y[1:0]; arr[0][1:0] = arr[0]; y = arr[0];")
            .contains("used before assignment"));
    }
}
