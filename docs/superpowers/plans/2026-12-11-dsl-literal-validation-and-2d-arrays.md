# DSL Literal Validation and 2D Intermediate Arrays Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate numeric parsing panics with strict, source-located literal validation (including value-fits-in-width checks and case-insensitive radix support) and add full support for 2D intermediate variable arrays (with static and dynamic indexing and strict width checking).

**Architecture:** All changes live in the DSL frontend (`src/frontend/ast.rs`, `src/frontend/parser.rs`, `src/frontend/elaborate.rs`, `src/frontend/library.rs`), plus tests and `README.md`. Numeric parsing replaces every `.unwrap()` with `try_map` returning `Rich::custom` errors; 2D arrays reuse existing `Expr::Ref`/`Expr::DynIndex` for single-bracket row reads, add `Expr::Index2D` and `LvalueSel::Two` for double-bracket access, and upgrade `Elaborator` to track `SignalShape` (`Bit` / `Vector` / `Array2D`) with an isolated `signals_2d` map and a shared `select_row_slice` helper.

**Tech Stack:** Rust 2021, `chumsky` parser combinators, `ariadne` error rendering, existing AIG & `bitvec` lowering. Note on Windows/MSVC debug builds: prefix debug `cargo test`/`cargo clippy` commands with `RUSTFLAGS="-C symbol-mangling-version=v0"` to avoid MSVC `LNK1318` PDB symbol-length limits; release builds (`cargo build --release`) do not need it.

---

## File Map

- Modify: `src/frontend/parser.rs` — add `uint_parser()`, rewrite `vec_lit` and `int_lit` with strict validation and zero `.unwrap()`, extend `stmt_parser` and `expr_parser` for 2D indexing, add unit tests.
- Modify: `src/frontend/ast.rs` — add `LvalueSel`, `ArrayIndex`, `ColSel`, `Expr::Index2D`; update `Lvalue.sel` and `Expr::span()`.
- Modify: `src/frontend/library.rs` — reject `Expr::Index2D` in `eval_expr_to_aig`, add unit tests for invalid literals (`4'b15`) and 2D indexing in cell functions.
- Modify: `src/frontend/elaborate.rs` — upgrade `decl_widths` to `decl_shapes: HashMap<String, SignalShape>`, add `signals_2d`, two-pass `prescan_intermediates`, 2D assignment/width/duplicate checks, `get_bit_2d`, `select_row_slice`, 2D `ty`/`eval`, and unit tests.
- Modify: `tests/dsl_extensions.rs` — add exhaustive AIG + mapped netlist simulation tests for 2D intermediate arrays (including dynamic indexing and `eco_` + `--prefix` Tcl) and CLI binary error tests for invalid number literals.
- Modify: `README.md` — document case-insensitive radix, strict literal width validation, and 2D intermediate variable array syntax and rules.

---

### Task 1: Safe and Strict Number Literal & Integer Parsing

**Files:**
- Modify: `src/frontend/parser.rs:9-60,273-348,442-893`
- Modify: `src/frontend/library.rs:249-348`

- [ ] **Step 1: Write failing unit tests in `src/frontend/parser.rs` and `src/frontend/library.rs`**

Add these tests at the end of `mod tests` in `src/frontend/parser.rs` (just before the closing `}` on line 893):

```rust
    #[test]
    fn vector_literal_accepts_uppercase_radix_and_wide_values() {
        for (src, want_w, want_v) in [
            ("4'B0101", 4, 0b0101),
            ("8'Hff", 8, 0xFF),
            ("6'D42", 6, 42),
            ("64'hffffffffffffffff", 64, u64::MAX),
            ("128'd0", 128, 0),
        ] {
            let e = parse(src);
            match e {
                Expr::Lit {
                    value: BitLiteral::Vector { width, value },
                    ..
                } => assert_eq!((width, value), (want_w, want_v), "{src}"),
                other => panic!("{src}: expected vector lit, got {other:?}"),
            }
        }
    }

    #[test]
    fn invalid_number_literals_return_parse_errors_without_panicking() {
        for (expr_src, expected_substr) in [
            ("4'b15", "invalid binary digit '5'"),
            ("4'b2", "invalid binary digit '2'"),
            ("4'd9a", "invalid decimal digit 'a'"),
            ("8'hZZ", "invalid hexadecimal digit 'Z'"),
            ("4'b1_0", "invalid binary digit '_'"),
            ("4'o7", "unsupported radix 'o'"),
            ("4'x1", "unsupported radix 'x'"),
            ("4'b", "missing digits"),
            ("4'", "missing radix"),
            ("0'b0", "width must be at least 1"),
            ("4'b10101", "does not fit in 4 bits"),
            ("4'd16", "does not fit in 4 bits"),
            ("4'h1f", "does not fit in 4 bits"),
            ("99999999999'b1", "does not fit in 32 bits"),
            ("64'h10000000000000000", "exceeds 64-bit value limit"),
            ("0x10", "invalid number literal '0x10'"),
            ("123abc", "invalid number literal '123abc'"),
            ("{4'b15, a}", "invalid binary digit '5'"),
        ] {
            let src = format!("input a; output y; y = {expr_src};");
            let err = parse_program(&src, "bad_lit.dsl")
                .expect_err(&format!("{expr_src} should fail to parse"));
            match err {
                crate::error::OptCellsError::ParseDsl { message, span, .. } => {
                    assert!(
                        message.contains(expected_substr),
                        "{expr_src}: expected '{expected_substr}' in '{message}'"
                    );
                    assert!(span.end > span.start, "{expr_src}: empty span {span:?}");
                }
                other => panic!("{expr_src}: expected ParseDsl, got {other:?}"),
            }
        }
    }

    #[test]
    fn integer_overflow_in_decl_stmt_and_index_returns_parse_error() {
        for src in [
            "input a[99999999999:0]; output y; y = 0;",
            "input a[3:0]; output y[3:0]; y[99999999999] = a[0];",
            "input a[3:0]; output y; y = a[99999999999];",
            "input a[3:0]; output y; y = a[3:99999999999];",
        ] {
            let err = parse_program(src, "overflow.dsl")
                .expect_err(&format!("{src} should fail to parse"));
            assert!(
                matches!(err, crate::error::OptCellsError::ParseDsl { .. }),
                "{src}: expected ParseDsl, got {err:?}"
            );
        }
    }
```

And add this test at the end of `mod tests` in `src/frontend/library.rs` (just before the closing `}` on line 347):

```rust
    #[test]
    fn rejects_invalid_vector_literal_in_cell_function_without_panicking() {
        let toml = r#"
[[cell]]
name = "X"
inputs = ["a"]
output = "y"
function = "a & 4'b15"
"#;
        let f = write_tmp(toml);
        let err = load_library(f.path().to_str().unwrap()).unwrap_err();
        assert!(format!("{}", err).contains("invalid binary digit '5'"), "{err}");
    }
```

- [ ] **Step 2: Run the new tests to verify they fail (or panic on `4'b15`)**

Run:
```bash
RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib frontend::parser::tests::invalid_number_literals_return_parse_errors_without_panicking
```
Expected: FAIL (panics at `u64::from_str_radix(&digits, r).unwrap()` on `4'b15`).

- [ ] **Step 3: Implement `uint_parser`, `parse_vec_lit`, and safe `vec_lit` / `int_lit` in `src/frontend/parser.rs`**

Add these module-level helpers right after `to_span` in `src/frontend/parser.rs`:

```rust
fn uint_parser<'src>(
) -> impl Parser<'src, &'src str, u32, extra::Err<Rich<'src, char>>> + Clone {
    text::int(10).try_map(|s: &str, span| {
        s.parse::<u32>()
            .map_err(|_| Rich::custom(span, "integer literal does not fit in 32 bits"))
    })
}

fn parse_vec_lit<'src>(
    width_s: &str,
    body: &str,
    span: SimpleSpan,
) -> Result<Expr, Rich<'src, char>> {
    let width: u32 = width_s.parse().map_err(|_| {
        Rich::custom(
            span,
            format!("vector literal width '{width_s}' does not fit in 32 bits"),
        )
    })?;
    if width == 0 {
        return Err(Rich::custom(span, "vector literal width must be at least 1"));
    }
    let mut chars = body.chars();
    let Some(radix_ch) = chars.next() else {
        return Err(Rich::custom(
            span,
            format!("missing radix and digits in vector literal '{width_s}''"),
        ));
    };
    let (radix, radix_name) = match radix_ch.to_ascii_lowercase() {
        'b' => (2, "binary"),
        'd' => (10, "decimal"),
        'h' => (16, "hexadecimal"),
        _ => {
            return Err(Rich::custom(
                span,
                format!(
                    "unsupported radix '{radix_ch}' in vector literal '{width_s}'{body}'; expected 'b', 'd', or 'h'"
                ),
            ));
        }
    };
    let digits = chars.as_str();
    if digits.is_empty() {
        return Err(Rich::custom(
            span,
            format!("missing digits in {radix_name} literal '{width_s}'{radix_ch}'"),
        ));
    }
    if let Some(bad) = digits.chars().find(|c| !c.is_digit(radix)) {
        return Err(Rich::custom(
            span,
            format!("invalid {radix_name} digit '{bad}' in literal '{width_s}'{body}'"),
        ));
    }
    let value = u64::from_str_radix(digits, radix).map_err(|_| {
        Rich::custom(
            span,
            format!("vector literal '{width_s}'{body}' exceeds 64-bit value limit"),
        )
    })?;
    if width < 64 && value >= (1u64 << width) {
        return Err(Rich::custom(
            span,
            format!(
                "value of literal '{width_s}'{body}' ({value}) does not fit in {width} bits"
            ),
        ));
    }
    Ok(Expr::Lit {
        value: BitLiteral::Vector { width, value },
        span: to_span(span),
    })
}
```

Then update `expr_parser` lines 12-59 in `src/frontend/parser.rs` to use `uint_parser()`, `parse_vec_lit`, and the trailing-identifier check on `int_lit`:

```rust
        // unsigned integer (decimal)
        let uint = uint_parser();

        // vector literal: <width>'<radix><digits>
        let vec_lit = text::int(10)
            .then_ignore(just('\''))
            .then(
                any()
                    .filter(|c: &char| c.is_ascii_alphanumeric() || *c == '_')
                    .repeated()
                    .collect::<String>(),
            )
            .try_map(|(width_s, body): (&str, String), span| {
                parse_vec_lit(width_s, &body, span)
            });

        // unsized decimal integer (0, 1, 10, ...): only when not followed by '
        let int_lit = text::int(10)
            .then_ignore(just('\'').not().rewind())
            .then(
                any()
                    .filter(|c: &char| c.is_ascii_alphabetic() || *c == '_')
                    .then(
                        any()
                            .filter(|c: &char| c.is_ascii_alphanumeric() || *c == '_')
                            .repeated()
                            .collect::<String>(),
                    )
                    .or_not(),
            )
            .try_map(|(s, trailing): (&str, Option<(char, String)>), span| {
                if let Some((first, rest)) = trailing {
                    return Err(Rich::custom(
                        span,
                        format!("invalid number literal '{s}{first}{rest}'"),
                    ));
                }
                s.parse::<u64>()
                    .ok()
                    .filter(|v| *v <= u32::MAX as u64)
                    .map(|v| Expr::Lit {
                        value: BitLiteral::Unsized(v),
                        span: to_span(span),
                    })
                    .ok_or_else(|| {
                        Rich::custom(
                            span,
                            "unsized integer literal does not fit in 32 bits; use a sized literal",
                        )
                    })
            });
```

Also replace `let uint = text::int(10).padded().map(|s: &str| s.parse::<u32>().unwrap());` in both `decl_parser` and `stmt_parser` with `let uint = uint_parser().padded();`, and in `braces` replace `repeat_count` with `uint_parser()` (or keep its custom message `"replication count does not fit in 32 bits"`).

- [ ] **Step 4: Run tests to verify all Task 1 tests pass**

Run:
```bash
RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib frontend::parser frontend::library
```
Expected: All tests in `frontend::parser` and `frontend::library` PASS.

- [ ] **Step 5: Commit Task 1**

```bash
git add src/frontend/parser.rs src/frontend/library.rs
git commit -m "fix(parser): validate numeric literals without panicking

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 2: 2D Array AST, Parser Support, and Cell Library Guard

**Files:**
- Modify: `src/frontend/ast.rs:45-70,153-178`
- Modify: `src/frontend/parser.rs:60-98,328-360,700-710,890+`
- Modify: `src/frontend/library.rs:145-160,340+`
- Modify: `src/frontend/elaborate.rs:5,250-265,350-367,465-560` (minimal compile-preserving update for new AST variants; full 2D elaboration lands in Task 3)

- [ ] **Step 1: Write failing parser and library tests for 2D array syntax**

Add these tests to `mod tests` in `src/frontend/parser.rs`:

```rust
    #[test]
    fn lvalue_2d_index_and_slice() {
        let p = parse_full("arr[0][3:1] = a; arr[2][0] = b;");
        assert_eq!(
            p.stmts[0].lhs.sel,
            Some(LvalueSel::Two {
                row: 0,
                col: BitSel::Range { hi: 3, lo: 1 },
            })
        );
        assert_eq!(
            p.stmts[1].lhs.sel,
            Some(LvalueSel::Two {
                row: 2,
                col: BitSel::Index(0),
            })
        );
    }

    #[test]
    fn expr_2d_static_and_dynamic_indexing() {
        match parse("arr[1][2]") {
            Expr::Index2D {
                name,
                row: ArrayIndex::Static(1),
                col: ColSel::Bit(2),
                ..
            } => assert_eq!(name, "arr"),
            other => panic!("unexpected {other:?}"),
        }

        match parse("arr[1][3:0]") {
            Expr::Index2D {
                name,
                row: ArrayIndex::Static(1),
                col: ColSel::Range { hi: 3, lo: 0 },
                ..
            } => assert_eq!(name, "arr"),
            other => panic!("unexpected {other:?}"),
        }

        match parse("arr[r][2]") {
            Expr::Index2D {
                name,
                row: ArrayIndex::Dynamic(_),
                col: ColSel::Bit(2),
                ..
            } => assert_eq!(name, "arr"),
            other => panic!("unexpected {other:?}"),
        }

        match parse("arr[r][3:1]") {
            Expr::Index2D {
                name,
                row: ArrayIndex::Dynamic(_),
                col: ColSel::Range { hi: 3, lo: 1 },
                ..
            } => assert_eq!(name, "arr"),
            other => panic!("unexpected {other:?}"),
        }

        match parse("arr[0][c + 1]") {
            Expr::Index2D {
                name,
                row: ArrayIndex::Static(0),
                col: ColSel::Dynamic(_),
                ..
            } => assert_eq!(name, "arr"),
            other => panic!("unexpected {other:?}"),
        }

        match parse("arr[r][c]") {
            Expr::Index2D {
                name,
                row: ArrayIndex::Dynamic(_),
                col: ColSel::Dynamic(_),
                ..
            } => assert_eq!(name, "arr"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn outer_range_in_2d_index_is_rejected() {
        let err = parse_program("input a; output y; arr[1:0][2] = a; y = 0;", "bad2d.dsl")
            .unwrap_err();
        assert!(format!("{err}").contains("outer dimension"), "{err}");

        let err = parse_program("input a; output y; y = arr[1:0][2];", "bad2d.dsl").unwrap_err();
        assert!(format!("{err}").contains("outer dimension"), "{err}");
    }
```

And update existing `slice_assignment_target` in `src/frontend/parser.rs` to assert `Some(LvalueSel::One(BitSel::Range { hi: 2, lo: 1 }))`.

Add this test to `mod tests` in `src/frontend/library.rs`:

```rust
    #[test]
    fn rejects_2d_index_in_cell_function() {
        let toml = r#"
[[cell]]
name = "X"
inputs = ["a"]
output = "y"
function = "a[0][1]"
"#;
        let f = write_tmp(toml);
        let err = load_library(f.path().to_str().unwrap()).unwrap_err();
        assert!(format!("{}", err).contains("bit-select not allowed"), "{err}");
    }
```

- [ ] **Step 2: Run tests to verify compilation fails before AST/parser changes**

Run:
```bash
RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib frontend::parser
```
Expected: FAIL to compile (`LvalueSel`, `ArrayIndex`, `ColSel`, `Expr::Index2D` not defined).

- [ ] **Step 3: Update `src/frontend/ast.rs`, `src/frontend/parser.rs`, `src/frontend/library.rs`, and compile-preserve `src/frontend/elaborate.rs`**

In `src/frontend/ast.rs`:
1. Add `LvalueSel` and update `Lvalue`:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LvalueSel {
    /// `name[i]` or `name[hi:lo]`
    One(BitSel),
    /// `name[row][j]` or `name[row][hi:lo]`
    Two { row: u32, col: BitSel },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lvalue {
    pub name: String,
    /// `None` = whole signal, `One` = 1D bit/slice or 2D row, `Two` = 2D element bit/slice.
    pub sel: Option<LvalueSel>,
    pub span: Span,
}
```
2. Add `ArrayIndex`, `ColSel`, and `Expr::Index2D`:
```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArrayIndex {
    Static(u32),
    Dynamic(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColSel {
    Bit(u32),
    Range { hi: u32, lo: u32 },
    Dynamic(Box<Expr>),
}
```
Inside `pub enum Expr`:
```rust
    /// Two-dimensional indexing: `name[row][col]`.
    Index2D {
        name: String,
        row: ArrayIndex,
        col: ColSel,
        span: Span,
    },
```
And add `| Expr::Index2D { span, .. }` in `Expr::span()`.

In `src/frontend/parser.rs`:
1. Update `signal_ref` in `expr_parser`:
```rust
        // identifier reference; supports 0, 1, or 2 bracket selectors
        let any_sel = choice((range_sel, expr_sel));
        let signal_ref = text::ident()
            .then(any_sel.clone().then(any_sel.or_not()).or_not())
            .try_map(|(name, sels): (&str, Option<(Sel, Option<Sel>)>), span| {
                let name = name.to_string();
                let my_span = to_span(span);
                match sels {
                    None => Ok(Expr::Ref {
                        name,
                        sel: None,
                        span: my_span,
                    }),
                    Some((s1, None)) => {
                        let sel = match s1 {
                            Sel::Range(hi, lo) => Some(BitSel::Range { hi, lo }),
                            Sel::Expr(Expr::Lit {
                                value: BitLiteral::Unsized(i),
                                ..
                            }) => Some(BitSel::Index(i as u32)),
                            Sel::Expr(index) => {
                                return Ok(Expr::DynIndex {
                                    name,
                                    index: Box::new(index),
                                    span: my_span,
                                });
                            }
                        };
                        Ok(Expr::Ref {
                            name,
                            sel,
                            span: my_span,
                        })
                    }
                    Some((s1, Some(s2))) => {
                        let row = match s1 {
                            Sel::Range(_, _) => {
                                return Err(Rich::custom(
                                    span,
                                    "cannot slice outer dimension of 2D array",
                                ));
                            }
                            Sel::Expr(Expr::Lit {
                                value: BitLiteral::Unsized(i),
                                ..
                            }) => ArrayIndex::Static(i as u32),
                            Sel::Expr(e) => ArrayIndex::Dynamic(Box::new(e)),
                        };
                        let col = match s2 {
                            Sel::Range(hi, lo) => ColSel::Range { hi, lo },
                            Sel::Expr(Expr::Lit {
                                value: BitLiteral::Unsized(i),
                                ..
                            }) => ColSel::Bit(i as u32),
                            Sel::Expr(e) => ColSel::Dynamic(Box::new(e)),
                        };
                        Ok(Expr::Index2D {
                            name,
                            row,
                            col,
                            span: my_span,
                        })
                    }
                }
            });
```
2. Update `lvalue` in `stmt_parser`:
```rust
    let lvalue = ident
        .then(sel.clone().then(sel.or_not()).or_not())
        .try_map(|(name, sels), span| {
            let sel = match sels {
                None => None,
                Some((s1, None)) => Some(LvalueSel::One(s1)),
                Some((BitSel::Index(row), Some(col))) => Some(LvalueSel::Two { row, col }),
                Some((BitSel::Range { .. }, Some(_))) => {
                    return Err(Rich::custom(
                        span,
                        "cannot slice outer dimension of 2D array",
                    ));
                }
            };
            Ok(Lvalue {
                name,
                sel,
                span: to_span(span),
            })
        });
```

In `src/frontend/library.rs`:
Update `eval_expr_to_aig` match arm:
```rust
        DynIndex { name, .. } | Index2D { name, .. } => Err(format!(
            "bit-select not allowed in cell function on '{}'",
            name
        )),
```

In `src/frontend/elaborate.rs` (minimal compile-preserving bridge for Task 2):
- Import `LvalueSel` alongside `BitSel`.
- In `ty()` and `eval()`, add `Expr::Index2D { span, .. } => Err(self.err("2D array indexing not yet implemented", *span)),`.
- In `prescan_intermediates`, match `Some(LvalueSel::One(sel))` (ignoring `Two` for now).
- In `assign_stmt`, match `LvalueSel::One(sel)` for existing paths and return `Err(self.err("2D array assignment not yet implemented", s.lhs.span))` for `Some(LvalueSel::Two { .. })`.

- [ ] **Step 4: Run tests to verify Task 2 passes cleanly**

Run:
```bash
RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib
```
Expected: All unit tests PASS (including all new 2D parser and library tests).

- [ ] **Step 5: Commit Task 2**

```bash
git add src/frontend/ast.rs src/frontend/parser.rs src/frontend/library.rs src/frontend/elaborate.rs
git commit -m "feat(parser): parse 2D array lvalues and index expressions

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 3: 2D Intermediate Array Elaboration, Strict Width Checking, and Dynamic Indexing

**Files:**
- Modify: `src/frontend/elaborate.rs`

- [ ] **Step 1: Write failing unit tests in `src/frontend/elaborate.rs`**

Add these unit tests at the end of `mod tests` in `src/frontend/elaborate.rs`:

```rust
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
        assert!(
            elab_err("input a[3:0]; output y; t[0] = a; y = t[0];").contains("width mismatch")
        );
        // 2D element slice rejects wider RHS
        assert!(
            elab_err("input a[3:0]; output y; arr[0][1:0] = a; y = arr[0][0];")
                .contains("width mismatch")
        );
        // 2D whole-row assignment rejects RHS wider than unified bit width
        assert!(
            elab_err(
                "input a[2:0], b[3:0]; output y;
                 arr[0][2:0] = a;
                 arr[1] = b;
                 y = arr[0][0];"
            )
            .contains("width mismatch")
        );
        // 2D whole-row read width is checked in comparison and output assignment
        assert!(
            elab_err("input a[3:0]; output y; arr[0][3:0] = a; y = (arr[0] == 3'b010);")
                .contains("width mismatch")
        );
        assert!(
            elab_err(
                "input a[3:0], sel; output y[2:0];
                 arr[0][3:0] = a; arr[1][3:0] = ~a;
                 y = arr[sel];"
            )
            .contains("width mismatch")
        );
    }

    #[test]
    fn array2d_duplicate_unassigned_oob_and_invalid_shape_errors() {
        // Duplicate bit / overlapping slice / whole-row + bit mix
        assert!(
            elab_err("input a, b; output y; arr[0][0] = a; arr[0][0] = b; y = arr[0][0];")
                .contains("duplicate assignment")
        );
        assert!(
            elab_err(
                "input a[2:0], b[1:0]; output y;
                 arr[0][2:0] = a; arr[0][3:2] = b; y = arr[0][0];"
            )
            .contains("duplicate assignment")
        );
        assert!(
            elab_err(
                "input a[1:0], b; output y;
                 arr[0][1:0] = a; arr[0] = a; y = arr[0][0];"
            )
            .contains("duplicate assignment")
        );
        assert!(
            elab_err(
                "input a[1:0], b; output y;
                 arr[1][1:0] = a; arr[0] = a; arr[0][1] = b; y = arr[0][0];"
            )
            .contains("duplicate assignment")
        );

        // Partial row: reading assigned slice is OK, reading unassigned bit/row errors
        let ok = elab(
            "input a[3:0], b[1:0], sel; output y[1:0];
             arr[0][3:0] = a;
             arr[1][1:0] = b;
             y = arr[sel][1:0];",
        );
        assert_eq!(ok.aig.outputs().len(), 2);

        assert!(
            elab_err(
                "input a[3:0], b[1:0]; output y[3:0];
                 arr[0][3:0] = a; arr[1][1:0] = b; y = arr[1];"
            )
            .contains("used before assignment")
        );
        assert!(
            elab_err(
                "input a[3:0], b[3:0], sel; output y[3:0];
                 arr[0][3:0] = a; arr[2][3:0] = b; y = arr[sel];"
            )
            .contains("used before assignment")
        );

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
        assert!(
            elab_err("input a[3:0]; output y; y = a[0][1];").contains("not a 2D array")
        );
        assert!(
            elab_err("input a; output y[3:0]; y[0][0] = a;").contains("not a 2D array")
        );
        assert!(
            elab_err("input a[3:0]; output y; a[0][0] = 1'b0; y = 0;").contains("cannot assign to input")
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
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib frontend::elaborate::tests::array2d
```
Expected: FAIL (stub error `"2D array assignment not yet implemented"`).

- [ ] **Step 3: Implement full 2D intermediate array elaboration in `src/frontend/elaborate.rs`**

Update `src/frontend/elaborate.rs`:

1. Import `ArrayIndex, ColSel, LvalueSel`:
```rust
use crate::frontend::ast::{
    ArrayIndex, BinOp, BitLiteral, BitSel, ColSel, Decl, Expr, LvalueSel, Program, Stmt, Width,
};
```

2. Add `SignalShape` and `bit_label_2d`:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignalShape {
    Bit,
    Vector { hi: u32, lo: u32 },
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

fn bit_label_2d(name: &str, r: u32, b: u32) -> String {
    format!("{}[{}][{}]", name, r, b)
}
```

3. Update `Elaborator` struct fields:
   - `decl_shapes: HashMap<String, SignalShape>` (replacing `decl_widths`)
   - `signals_2d: HashMap<(String, u32, u32), Edge>` (new)

4. Add 2D lookup and selection helpers on `Elaborator`:
```rust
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

    fn select_row_slice(
        &mut self,
        name: &str,
        row_lo: u32,
        row_hi: u32,
        row: &ArrayIndex,
        b_lo: u32,
        b_hi: u32,
        span: Span,
    ) -> Result<Vec<Edge>, OptCellsError> {
        match row {
            ArrayIndex::Static(r) => {
                self.check_row_bounds(*r, row_lo, row_hi, span)?;
                (b_lo..=b_hi)
                    .map(|b| self.get_bit_2d(name, *r, b, span))
                    .collect()
            }
            ArrayIndex::Dynamic(r_idx) => {
                let idx_w = self.ty(r_idx)?.width;
                let idx_bits = self.eval(r_idx, idx_w)?;
                let mut out = Vec::with_capacity((b_hi - b_lo + 1) as usize);
                for b in b_lo..=b_hi {
                    let mut table = vec![self.aig.const0(); row_lo as usize];
                    for r in row_lo..=row_hi {
                        table.push(self.get_bit_2d(name, r, b, span)?);
                    }
                    out.push(bitvec::select(&mut self.aig, &table, &idx_bits));
                }
                Ok(out)
            }
        }
    }
```

5. Update `resolve_sel` (used for 1D `Bit`/`Vector` signals) and handle `SignalShape::Array2D` explicitly in `ty()` and `eval()`:
   - In `ty()`:
     - `Expr::Ref { name, sel, span }`:
       Look up `decl_shapes.get(name)`. If `Array2D { row_hi, row_lo, bit_hi, bit_lo }`:
       - `None` => Err `"2D array '{name}' requires an index"`
       - `Some(BitSel::Range { .. })` => Err `"cannot slice outer dimension of 2D array '{name}'"`
       - `Some(BitSel::Index(r))` => `self.check_row_bounds(r, row_lo, row_hi, *span)?; Ok(Ty::sized(bit_hi - bit_lo + 1))`
       Otherwise delegate to existing `resolve_sel`.
     - `Expr::DynIndex { name, index, span }`:
       Look up `decl_shapes.get(name)` (undefined -> `"undefined signal '{name}'"`).
       - `SignalShape::Bit` => Err `"signal '{name}' is single-bit; cannot index"`
       - `SignalShape::Vector { .. }` => `self.ty(index)?; Ok(Ty::sized(1))`
       - `SignalShape::Array2D { bit_hi, bit_lo, .. }` => `self.ty(index)?; Ok(Ty::sized(bit_hi - bit_lo + 1))`
     - `Expr::Index2D { name, row, col, span }`:
       Look up `decl_shapes.get(name)` (undefined -> `"undefined signal '{name}'"`).
       If not `SignalShape::Array2D { row_hi, row_lo, bit_hi, bit_lo }` => Err `"signal '{name}' is not a 2D array; cannot use 2D indexing"`.
       Check `row`:
       - `ArrayIndex::Static(r)` => `self.check_row_bounds(*r, row_lo, row_hi, *span)?;`
       - `ArrayIndex::Dynamic(idx)` => `self.ty(idx)?;`
       Check `col`:
       - `ColSel::Bit(b)` => if `*b < bit_lo || *b > bit_hi` return Err `"bit index {b} out of range [{bit_hi}:{bit_lo}]"`, else `Ok(Ty::sized(1))`
       - `ColSel::Range { hi, lo }` => let `(l2, h2) = ((*lo).min(*hi), (*lo).max(*hi))`; if `l2 < bit_lo || h2 > bit_hi` return Err `"slice [{h2}:{l2}] out of range [{bit_hi}:{bit_lo}]"`, else `Ok(Ty::sized(h2 - l2 + 1))`
       - `ColSel::Dynamic(idx)` => `self.ty(idx)?; Ok(Ty::sized(1))`
   - In `eval()`:
     - `Expr::Ref { name, sel, span }`:
       If `decl_shapes.get(name)` is `Some(&SignalShape::Array2D { row_hi, row_lo, bit_hi, bit_lo })`, extract `Some(BitSel::Index(r))`, call `self.select_row_slice(name, row_lo, row_hi, &ArrayIndex::Static(r), bit_lo, bit_hi, *span)?`, and resize to `w`. Otherwise existing `ref_bits`.
     - `Expr::DynIndex { name, index, span }`:
       If `decl_shapes.get(name)` is `Some(&SignalShape::Array2D { row_hi, row_lo, bit_hi, bit_lo })`, call `self.select_row_slice(name, row_lo, row_hi, &ArrayIndex::Dynamic(index.clone()), bit_lo, bit_hi, *span)?`, and resize to `w`. Otherwise existing 1D `DynIndex`.
     - `Expr::Index2D { name, row, col, span }`:
       Extract `SignalShape::Array2D { row_hi, row_lo, bit_hi, bit_lo }` from `decl_shapes`.
       Match `col`:
       - `ColSel::Bit(b)` => `let bits = self.select_row_slice(name, row_lo, row_hi, row, *b, *b, *span)?; Ok(bitvec::resize(&self.aig, bits, w))`
       - `ColSel::Range { hi, lo }` => `let (l2, h2) = ((*lo).min(*hi), (*lo).max(*hi)); let bits = self.select_row_slice(name, row_lo, row_hi, row, l2, h2, *span)?; Ok(bitvec::resize(&self.aig, bits, w))`
       - `ColSel::Dynamic(c_idx)` =>
         ```rust
         let row_bits = self.select_row_slice(name, row_lo, row_hi, row, bit_lo, bit_hi, *span)?;
         let mut table = vec![self.aig.const0(); bit_lo as usize];
         table.extend(row_bits);
         let c_w = self.ty(c_idx)?.width;
         let c_bits = self.eval(c_idx, c_w)?;
         let bit = bitvec::select(&mut self.aig, &table, &c_bits);
         Ok(bitvec::resize(&self.aig, vec![bit], w))
         ```

6. Implement two-pass `prescan_intermediates`:
```rust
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

        let mut bounds_2d: HashMap<String, (u32, u32, u32, u32)> = HashMap::new();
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
                            .and_modify(|(r_lo, r_hi, cur_b_lo, cur_b_hi)| {
                                *r_lo = (*r_lo).min(row);
                                *r_hi = (*r_hi).max(row);
                                *cur_b_lo = (*cur_b_lo).min(b_lo);
                                *cur_b_hi = (*cur_b_hi).max(b_hi);
                            })
                            .or_insert((row, row, b_lo, b_hi));
                    }
                    Some(LvalueSel::One(BitSel::Index(row))) => {
                        // Record row bound; inner bit bounds come from the Two assignment(s).
                        bounds_2d
                            .entry(name.clone())
                            .and_modify(|(r_lo, r_hi, _, _)| {
                                *r_lo = (*r_lo).min(row);
                                *r_hi = (*r_hi).max(row);
                            })
                            .or_insert((row, row, u32::MAX, 0));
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

        for (name, (row_lo, row_hi, bit_lo, bit_hi)) in bounds_2d {
            self.decl_shapes.insert(
                name.clone(),
                SignalShape::Array2D {
                    row_hi,
                    row_lo,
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
```

7. Update `assign_stmt` to handle `SignalShape::Array2D` cleanly (checking `inputs` first, rejecting `LvalueSel::Two` on `Bit`/`Vector`, handling `One(Index(row))` and `Two { row, col }` on `Array2D` with strict width check, duplicate check in `signals_2d`, and `record_net_alias(bit_label_2d(name, row, b), bit)`).

- [ ] **Step 4: Run all library unit tests to verify everything passes**

Run:
```bash
RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib
```
Expected: All unit tests in `elaborate`, `parser`, `library`, and the rest of the crate PASS.

- [ ] **Step 5: Commit Task 3**

```bash
git add src/frontend/elaborate.rs
git commit -m "feat(elaborate): support 2D intermediate variable arrays with strict width checks

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 4: End-to-End Simulation Tests, CLI Error Tests, README, and Full Verification

**Files:**
- Modify: `tests/dsl_extensions.rs`
- Modify: `README.md`

- [ ] **Step 1: Add end-to-end simulation and CLI tests to `tests/dsl_extensions.rs`**

Append the following tests to `tests/dsl_extensions.rs`:

```rust
#[test]
fn array2d_lut_dynamic_row_and_bit_selection() {
    let src = "\
input a[2:0], b[2:0], r_sel[1:0], c_sel[1:0];
output row_out[3:0], bit_out, dyn_slice[1:0];
// Row 0 defined with 2D slice (preserves 4-bit carry), Row 1 whole-row, Row 2 split slices
mat[0][3:0] = a + b;
mat[1] = {1'b0, a ^ b};
mat[2][1:0] = a[1:0] & b[1:0];
mat[2][3:2] = a[2:1] | b[2:1];
row_out = mat[r_sel];
bit_out = mat[r_sel][c_sel];
dyn_slice = mat[r_sel][2:1];
";
    check(
        src,
        &[("a", 3), ("b", 3), ("r_sel", 2), ("c_sel", 2)],
        &[("row_out", 4), ("bit_out", 0), ("dyn_slice", 2)],
        |v| {
            let (a, b, r_sel, c_sel) = (v[0], v[1], v[2], v[3]);
            let r0 = (a + b) & 0xF;
            let r1 = (a ^ b) & 0x7;
            let r2 = ((((a >> 1) | (b >> 1)) & 0x3) << 2) | ((a & b) & 0x3);
            let row_out = match r_sel {
                0 => r0,
                1 => r1,
                2 => r2,
                _ => 0,
            };
            let bit_out = (row_out >> c_sel) & 1;
            let dyn_slice = (row_out >> 1) & 0x3;
            vec![row_out, bit_out, dyn_slice]
        },
    );
}

#[test]
fn array2d_nonzero_bounds_and_static_dynamic_mix() {
    let src = "\
input x[1:0], y[1:0], r_idx[1:0], b_idx[1:0];
output s_bit, d_row[1:0], s_row_dbit;
tbl[1][3:2] = x;
tbl[2][3:2] = y;
s_bit = tbl[1][2] ^ tbl[2][3];
d_row = tbl[r_idx];
s_row_dbit = tbl[2][b_idx];
";
    check(
        src,
        &[("x", 2), ("y", 2), ("r_idx", 2), ("b_idx", 2)],
        &[("s_bit", 0), ("d_row", 2), ("s_row_dbit", 0)],
        |v| {
            let (x, y, r_idx, b_idx) = (v[0], v[1], v[2], v[3]);
            let s_bit = (x & 1) ^ ((y >> 1) & 1);
            let d_row = match r_idx {
                1 => x,
                2 => y,
                _ => 0,
            };
            let s_row_dbit = match b_idx {
                2 => y & 1,
                3 => (y >> 1) & 1,
                _ => 0,
            };
            vec![s_bit, d_row, s_row_dbit]
        },
    );
}

#[test]
fn eco_array2d_respects_custom_prefix_in_tcl() {
    let src = "\
input a, b, c, d;
output y;
eco_grid[0][0] = a & b;
eco_grid[0][1] = c & d;
y = eco_grid[0][0] | eco_grid[0][1];
";
    let out = run_pipeline_detailed(RunInputs {
        input_path: "eco_grid.dsl".into(),
        input_text: src.into(),
        library_path: "tests/fixtures/libs/basic.toml".into(),
        prefix: Some("p3".into()),
    })
    .unwrap();

    let cmds = tcl_commands(&out.report);
    assert!(
        cmds.contains(&vec!["create_net", "eco_p3_grid[0][0]"]),
        "{}",
        out.tcl
    );
    assert!(
        cmds.contains(&vec!["create_net", "eco_p3_grid[0][1]"]),
        "{}",
        out.tcl
    );
}

#[test]
fn cli_reports_invalid_number_literal_cleanly_without_crashing() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    for (name, dsl, expected) in [
        ("bad_bin.dsl", "input a[3:0]; output y; y = (a == 4'b15);\n", "invalid binary digit '5'"),
        ("too_wide.dsl", "input a[3:0]; output y; y = (a == 4'd16);\n", "does not fit in 4 bits"),
        ("bad_radix.dsl", "input a[3:0]; output y; y = (a == 4'o7);\n", "unsupported radix 'o'"),
    ] {
        let p = dir.path().join(name);
        std::fs::write(&p, dsl).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_opt-cells"))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args([p.to_str().unwrap(), "-l", "tests/fixtures/libs/basic.toml"])
            .output()
            .expect("run opt-cells");
        assert_eq!(out.status.code(), Some(1), "{name}: {:?}", out.status);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(expected), "{name}: {stderr}");
        assert!(!stderr.contains("panicked"), "{name}: {stderr}");
    }
}
```

- [ ] **Step 2: Run the new integration tests**

Run:
```bash
RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --test dsl_extensions
```
Expected: All tests in `tests/dsl_extensions.rs` PASS.

- [ ] **Step 3: Update `README.md`**

Update `README.md` to document:
- Feature list bullet: mention 2D intermediate variable arrays (`arr[i][hi:lo]`, `arr[idx]`, `arr[idx1][idx2]`).
- `赋值` section: document 2D intermediate arrays (inferred when at least one `arr[i][j]` / `arr[i][hi:lo]` LHS appears, subsequent whole-row `arr[k] = ...;` allowed with unified second-dimension width check, `eco_` alias format `eco_xxx[r][b]`).
- `表达式` table: note case-insensitive radix (`b`/`B`, `h`/`H`, `d`/`D`), strict literal validation (invalid digits or values exceeding declared bit width report parse errors), and 2D indexing (`arr[i]`, `arr[i][j]`, `arr[i][hi:lo]`, `arr[idx]`, `arr[idx][j]`, `arr[idx][hi:lo]`, `arr[i][idx]`, `arr[idx1][idx2]`).

- [ ] **Step 4: Run full verification suite and release build**

Run:
```bash
cargo fmt --all -- --check
RUSTFLAGS="-C symbol-mangling-version=v0" cargo clippy --all-targets -- -D warnings
RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --all-targets
cargo build --release
```
Expected: All commands succeed with zero warnings and zero failures.

- [ ] **Step 5: Commit Task 4**

```bash
git add tests/dsl_extensions.rs README.md
git commit -m "test(dsl): add end-to-end 2D array and CLI literal error tests; update README

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```
