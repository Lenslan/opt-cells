//! Type and driver checks for interactive clients. Reuse elaboration's type
//! rules, but store one interval per successful assignment instead of logic.
use std::collections::BTreeMap;

use super::*;

pub struct CheckResult {
    pub shapes: HashMap<String, SignalShape>,
    pub errors: Vec<(Span, String)>,
}

/// Check as many statements as possible. A failed assignment drives no bits.
pub fn check_program(program: &Program) -> CheckResult {
    let mut el = Elaborator {
        drivers: Some(Drivers::default()),
        ..Default::default()
    };
    let mut errors = Vec::new();
    let mut collect = |result| {
        if let Err(OptCellsError::Elaborate { span, message, .. }) = result {
            errors.push((span, message));
        }
    };
    for d in &program.decls {
        collect(el.declare(d));
    }
    el.prescan_intermediates(&program.stmts);
    for s in &program.stmts {
        collect(el.assign_stmt(s));
    }
    CheckResult {
        shapes: el.decl_shapes,
        errors,
    }
}

// Non-overlapping intervals keyed by inclusive upper bound. Row zero is
// also used for 1D signals. The first missing row terminates dynamic reads.
type Intervals = BTreeMap<u32, u32>;
#[derive(Default)]
pub(super) struct Drivers(HashMap<String, BTreeMap<u32, Intervals>>);

impl Drivers {
    pub(super) fn insert(&mut self, name: &str, row: u32, lo: u32, hi: u32) -> Option<u32> {
        let intervals = self
            .0
            .entry(name.into())
            .or_default()
            .entry(row)
            .or_default();
        for (&end, &start) in intervals.iter() {
            if end >= lo && start <= hi {
                return Some(lo.max(start));
            }
        }
        intervals.insert(hi, lo);
        None
    }

    fn missing_rows(&self, name: &str, rows: (u32, u32), bits: (u32, u32)) -> Option<(u32, u32)> {
        let Some(assigned) = self.0.get(name) else {
            return Some((rows.0, bits.0));
        };
        let mut expected = rows.0;
        for (&row, intervals) in assigned.range(rows.0..=rows.1) {
            if row > expected {
                return Some((expected, bits.0));
            }
            if let Some(bit) = Self::missing_in_row(intervals, bits.0, bits.1) {
                return Some((row, bit));
            }
            match row.checked_add(1) {
                Some(next) => expected = next,
                None => return None,
            }
        }
        (expected <= rows.1).then_some((expected, bits.0))
    }

    fn missing_in_row(intervals: &Intervals, lo: u32, hi: u32) -> Option<u32> {
        let mut next = lo;
        for (&end, &start) in intervals {
            if end < next {
                continue;
            }
            if start > next {
                return Some(next);
            }
            if end >= hi {
                return None;
            }
            next = end + 1;
        }
        Some(next)
    }
}

impl Elaborator {
    fn label(&self, name: &str, row: u32, bit: u32) -> String {
        match self.decl_shapes[name] {
            SignalShape::Bit => name.to_string(),
            SignalShape::Vector { .. } => bit_label(name, bit),
            SignalShape::Array2D { .. } => bit_label_2d(name, row, bit),
        }
    }

    pub(super) fn check_read(
        &self,
        name: &str,
        rows: (u32, u32),
        bits: (u32, u32),
        span: Span,
    ) -> Result<(), OptCellsError> {
        let Some(drivers) = &self.drivers else {
            return Ok(());
        };
        if !self.inputs.contains(name) {
            if let Some((row, bit)) = drivers.missing_rows(name, rows, bits) {
                let label = self.label(name, row, bit);
                return Err(self.err(format!("signal '{label}' used before assignment"), span));
            }
        }
        Ok(())
    }

    pub(super) fn check_write(
        &mut self,
        s: &Stmt,
        row: u32,
        lo: u32,
        hi: u32,
    ) -> Result<(), OptCellsError> {
        let name = &s.lhs.name;
        let drivers = self.drivers.as_mut().expect("check-only mode");
        if let Some(bit) = drivers.insert(name, row, lo, hi) {
            let label = self.label(name, row, bit);
            let kind = if self.intermediates.contains(name) {
                "intermediate signal"
            } else {
                "output"
            };
            return Err(self.err(
                format!("duplicate assignment to {kind} '{label}'"),
                s.lhs.span,
            ));
        }
        Ok(())
    }
}
