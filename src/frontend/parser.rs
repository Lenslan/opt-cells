use crate::error::Span as MySpan;
use crate::frontend::ast::*;
use chumsky::prelude::*;

fn to_span(r: SimpleSpan) -> MySpan {
    MySpan::new(r.start, r.end)
}

fn uint_parser<'src>() -> impl Parser<'src, &'src str, u32, extra::Err<Rich<'src, char>>> + Copy {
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
        return Err(Rich::custom(
            span,
            "vector literal width must be at least 1",
        ));
    }
    let mut chars = body.chars();
    let Some(radix_ch) = chars.next() else {
        return Err(Rich::custom(
            span,
            format!("missing radix and digits in vector literal '{width_s}''"),
        ));
    };
    let (radix, radix_name) = match radix_ch {
        'b' | 'B' => (2, "binary"),
        'd' | 'D' => (10, "decimal"),
        'h' | 'H' => (16, "hexadecimal"),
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
            format!("value of literal '{width_s}'{body}' ({value}) does not fit in {width} bits"),
        ));
    }
    Ok(Expr::Lit {
        value: BitLiteral::Vector { width, value },
        span: to_span(span),
    })
}

pub fn expr_parser<'src>(
) -> impl Parser<'src, &'src str, Expr, extra::Err<Rich<'src, char>>> + Clone {
    recursive(|expr| {
        let raw_uint = text::int(10).map_with(|s: &str, e| (s, e.span()));

        // numeric literal: either sized vector literal `<width>'<radix><digits>`
        // or unsized decimal integer (rejecting trailing identifier chars like `0x10`, `123abc`)
        enum NumSuffix<'a> {
            Sized(&'a str),
            InvalidTrailing(&'a str),
            None,
        }
        let num_suffix =
            custom::<_, &'src str, _, extra::Err<Rich<'src, char>>>(|inp| match inp.peek() {
                Some('\'') => {
                    inp.next();
                    let start = inp.cursor();
                    while matches!(inp.peek(), Some(c) if c.is_ascii_alphanumeric() || c == '_') {
                        inp.next();
                    }
                    Ok(NumSuffix::Sized(inp.slice_since(&start..)))
                }
                Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                    let start = inp.cursor();
                    inp.next();
                    while matches!(inp.peek(), Some(c) if c.is_ascii_alphanumeric() || c == '_') {
                        inp.next();
                    }
                    Ok(NumSuffix::InvalidTrailing(inp.slice_since(&start..)))
                }
                _ => Ok(NumSuffix::None),
            });
        let number_lit = text::int(10).then(num_suffix).validate(
            |(s, suffix): (&str, NumSuffix<'_>), e, emitter| {
                let span = e.span();
                let res = match suffix {
                    NumSuffix::Sized(body) => parse_vec_lit(s, body, span),
                    NumSuffix::InvalidTrailing(rest) => Err(Rich::custom(
                        span,
                        format!("invalid number literal '{s}{rest}'"),
                    )),
                    NumSuffix::None => s
                        .parse::<u32>()
                        .map(|v| Expr::Lit {
                            value: BitLiteral::Unsized(u64::from(v)),
                            span: to_span(span),
                        })
                        .map_err(|_| {
                            Rich::custom(
                                span,
                                "unsized integer literal does not fit in 32 bits; use a sized literal",
                            )
                        }),
                };
                match res {
                    Ok(expr) => expr,
                    Err(err) => {
                        emitter.emit(err);
                        Expr::Lit {
                            value: BitLiteral::Unsized(0),
                            span: to_span(span),
                        }
                    }
                }
            },
        );

        // select: [hi:lo] with integer bounds, or [expr]
        #[derive(Clone)]
        enum Sel {
            Range(u32, u32),
            Expr(Expr),
        }
        // Intentionally omit trailing `.padded()` so diagnostic spans end tightly on `]`.
        let close_bracket = text::whitespace().ignore_then(just(']'));
        let range_sel = raw_uint
            .then_ignore(just(':').padded())
            .then(raw_uint)
            .delimited_by(just('[').padded(), close_bracket)
            .validate(|((hi_s, hi_span), (lo_s, lo_span)), _e, emitter| {
                let hi = match hi_s.parse::<u32>() {
                    Ok(v) => v,
                    Err(_) => {
                        emitter.emit(Rich::custom(
                            hi_span,
                            "integer literal does not fit in 32 bits",
                        ));
                        0
                    }
                };
                let lo = match lo_s.parse::<u32>() {
                    Ok(v) => v,
                    Err(_) => {
                        emitter.emit(Rich::custom(
                            lo_span,
                            "integer literal does not fit in 32 bits",
                        ));
                        0
                    }
                };
                Sel::Range(hi, lo)
            });
        let expr_sel = expr
            .clone()
            .delimited_by(just('[').padded(), close_bracket)
            .map(Sel::Expr);

        let sel = choice((range_sel, expr_sel));

        // identifier reference with 0, 1, or 2 selectors; plain integer indices stay static
        let signal_ref = text::ident()
            .then(sel.clone().then(sel.or_not()).or_not())
            .validate(
                |(name, sels): (&str, Option<(Sel, Option<Sel>)>), e, emitter| {
                    let name = name.to_string();
                    let span = to_span(e.span());
                    match sels {
                        None => Expr::Ref {
                            name,
                            sel: None,
                            span,
                        },
                        Some((sel1, None)) => match sel1 {
                            Sel::Range(hi, lo) => Expr::Ref {
                                name,
                                sel: Some(BitSel::Range { hi, lo }),
                                span,
                            },
                            Sel::Expr(Expr::Lit {
                                value: BitLiteral::Unsized(i),
                                ..
                            }) => Expr::Ref {
                                name,
                                sel: Some(BitSel::Index(i as u32)),
                                span,
                            },
                            Sel::Expr(index) => Expr::DynIndex {
                                name,
                                index: Box::new(index),
                                span,
                            },
                        },
                        Some((sel1, Some(sel2))) => {
                            let row = match sel1 {
                                Sel::Range(_, _) => {
                                    emitter.emit(Rich::custom(
                                        e.span(),
                                        "cannot slice outer dimension of 2D array",
                                    ));
                                    ArrayIndex::Static(0)
                                }
                                Sel::Expr(Expr::Lit {
                                    value: BitLiteral::Unsized(i),
                                    ..
                                }) => ArrayIndex::Static(i as u32),
                                Sel::Expr(index) => ArrayIndex::Dynamic(Box::new(index)),
                            };
                            let col = match sel2 {
                                Sel::Range(hi, lo) => ColSel::Range { hi, lo },
                                Sel::Expr(Expr::Lit {
                                    value: BitLiteral::Unsized(i),
                                    ..
                                }) => ColSel::Bit(i as u32),
                                Sel::Expr(index) => ColSel::Dynamic(Box::new(index)),
                            };
                            Expr::Index2D {
                                name,
                                row,
                                col,
                                span,
                            }
                        }
                    }
                },
            );

        let parens = expr
            .clone()
            .delimited_by(just('(').padded(), just(')').padded());

        enum BraceBody {
            Repeat(u32, Vec<Expr>),
            Concat(Vec<Expr>),
        }
        let concat_items = expr
            .clone()
            .separated_by(just(',').padded())
            .at_least(1)
            .collect::<Vec<_>>();
        let repeat_body = raw_uint
            .padded()
            .then(
                concat_items
                    .clone()
                    .delimited_by(just('{').padded(), just('}').padded()),
            )
            .validate(|((count_s, count_span), items), _e, emitter| {
                let count = match count_s.parse::<u32>() {
                    Ok(v) => v,
                    Err(_) => {
                        emitter.emit(Rich::custom(
                            count_span,
                            "replication count does not fit in 32 bits",
                        ));
                        0
                    }
                };
                BraceBody::Repeat(count, items)
            });
        let braces = choice((repeat_body, concat_items.map(BraceBody::Concat)))
            .delimited_by(just('{').padded(), just('}').padded())
            .map_with(|body, e| {
                let span = to_span(e.span());
                match body {
                    BraceBody::Repeat(count, items) => Expr::Repeat { count, items, span },
                    BraceBody::Concat(items) => Expr::Concat { items, span },
                }
            });

        // Box `primary` to prevent exponential combinator type growth across precedence levels
        // (which otherwise overflows MSVC PDB symbol length limits during linking).
        let primary = choice((parens, braces, number_lit, signal_ref))
            .padded()
            .boxed();

        // unary: ! (logical) or ~ (bitwise)  (right-associative via recursive)
        let unary = recursive(|unary| {
            choice((
                one_of("!~")
                    .padded()
                    .then(unary)
                    .map_with(|(op, inner), e| {
                        let inner = Box::new(inner);
                        let span = to_span(e.span());
                        if op == '!' {
                            Expr::Not { inner, span }
                        } else {
                            Expr::BitNot { inner, span }
                        }
                    }),
                primary.clone(),
            ))
        });

        let binary = |lhs: Expr, (op, rhs): (BinOp, Expr), span: MySpan| Expr::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
            span,
        };

        // mul_expr: unary ("*" unary)*
        let mul_op = just('*').to(BinOp::Mul).padded();
        let mul_expr = unary.clone().foldl_with(
            mul_op.then(unary.clone()).repeated(),
            move |lhs, rest, e| binary(lhs, rest, to_span(e.span())),
        );

        // add_expr: mul_expr (("+" | "-") mul_expr)*
        let add_op = choice((just('+').to(BinOp::Add), just('-').to(BinOp::Sub))).padded();
        let add_expr = mul_expr.clone().foldl_with(
            add_op.then(mul_expr.clone()).repeated(),
            move |lhs, rest, e| binary(lhs, rest, to_span(e.span())),
        );

        // rel_expr: add_expr (("<=" | ">=" | "<" | ">") add_expr)*
        let rel_op = choice((
            just("<=").to(BinOp::Le),
            just(">=").to(BinOp::Ge),
            just("<").to(BinOp::Lt),
            just(">").to(BinOp::Gt),
        ))
        .padded();
        let rel_expr = add_expr.clone().foldl_with(
            rel_op.then(add_expr.clone()).repeated(),
            move |lhs, rest, e| binary(lhs, rest, to_span(e.span())),
        );

        // eq_expr: rel_expr (("==" | "!=") rel_expr)?
        let eq_op = choice((just("==").to(0u8), just("!=").to(1u8))).padded();

        let eq_expr = rel_expr
            .clone()
            .then(eq_op.then(rel_expr.clone()).or_not())
            .map_with(|(lhs, rest), e| match rest {
                None => lhs,
                Some((op, rhs)) => {
                    let span = to_span(e.span());
                    if op == 0 {
                        Expr::Eq {
                            lhs: Box::new(lhs),
                            rhs: Box::new(rhs),
                            span,
                        }
                    } else {
                        Expr::Neq {
                            lhs: Box::new(lhs),
                            rhs: Box::new(rhs),
                            span,
                        }
                    }
                }
            })
            .boxed();

        // and_expr: eq_expr ("&" eq_expr)*  (left-associative)
        let and_expr = eq_expr.clone().foldl_with(
            just('&').padded().ignore_then(eq_expr.clone()).repeated(),
            |lhs, rhs, e| Expr::And {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span: to_span(e.span()),
            },
        );

        // xor_expr: and_expr ("^" and_expr)*
        let xor_expr = and_expr.clone().foldl_with(
            just('^').padded().ignore_then(and_expr.clone()).repeated(),
            |lhs, rhs, e| Expr::Xor {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span: to_span(e.span()),
            },
        );

        // or_expr: xor_expr ("|" xor_expr)*
        let or_expr = xor_expr.clone().foldl_with(
            just('|').padded().ignore_then(xor_expr.clone()).repeated(),
            |lhs, rhs, e| Expr::Or {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span: to_span(e.span()),
            },
        );

        // conditional expression: cond ? if_true : if_false
        // This is the lowest-precedence expression form and is right-associative
        // because each branch is parsed as a full expression.
        or_expr
            .clone()
            .then(
                just('?')
                    .padded()
                    .ignore_then(expr.clone())
                    .then_ignore(just(':').padded())
                    .then(expr.clone())
                    .or_not(),
            )
            .map_with(|(sel, arms), e| match arms {
                Some((if_true, if_false)) => Expr::Mux {
                    sel: Box::new(sel),
                    if_true: Box::new(if_true),
                    if_false: Box::new(if_false),
                    span: to_span(e.span()),
                },
                None => sel,
            })
            .padded()
    })
}

fn one_decl<'src>() -> impl Parser<'src, &'src str, Vec<Decl>, extra::Err<Rich<'src, char>>> + Clone
{
    let ident = text::ident().padded().map(|s: &str| s.to_string());
    let uint = uint_parser().padded();

    let width = uint
        .then_ignore(just(':').padded())
        .then(uint)
        .delimited_by(just('[').padded(), just(']').padded())
        .map(|(hi, lo)| Width::Vector { hi, lo })
        .or_not()
        .map(|w| w.unwrap_or(Width::Bit));

    let name_with_width = ident.then(width);

    // Reusable input declaration body
    let one_input = text::keyword("input")
        .padded()
        .ignore_then(
            name_with_width
                .map_with(|(name, w), e| Decl::Input {
                    name,
                    width: w,
                    span: to_span(e.span()),
                })
                .separated_by(just(',').padded())
                .at_least(1)
                .collect::<Vec<_>>(),
        )
        .then_ignore(just(';').padded());

    // Reusable output declaration body
    let one_output = text::keyword("output")
        .padded()
        .ignore_then(
            name_with_width
                .map_with(|(name, w), e| Decl::Output {
                    name,
                    width: w,
                    span: to_span(e.span()),
                })
                .separated_by(just(',').padded())
                .at_least(1)
                .collect::<Vec<_>>(),
        )
        .then_ignore(just(';').padded());

    choice((one_input, one_output))
}

pub fn decl_parser<'src>(
) -> impl Parser<'src, &'src str, Vec<Decl>, extra::Err<Rich<'src, char>>> + Clone {
    one_decl()
        .repeated()
        .collect::<Vec<Vec<Decl>>>()
        .map(|v| v.into_iter().flatten().collect())
}

pub fn stmt_parser<'src>(
) -> impl Parser<'src, &'src str, Stmt, extra::Err<Rich<'src, char>>> + Clone {
    let ident = text::ident().map(|s: &str| s.to_string());
    let uint = uint_parser().padded();

    // target: name, name[i], name[hi:lo], name[row][i], or name[row][hi:lo]
    // Intentionally omit trailing `.padded()` on `]` so diagnostic spans end tightly on `]`.
    let sel = uint
        .then(just(':').padded().ignore_then(uint).or_not())
        .delimited_by(just('[').padded(), just(']'))
        .map(|(a, b)| match b {
            Some(lo) => BitSel::Range { hi: a, lo },
            None => BitSel::Index(a),
        });

    let lvalue =
        ident
            .then(sel.then(sel.or_not()).or_not())
            .validate(|(name, sels), e, emitter| {
                let span = to_span(e.span());
                let sel = match sels {
                    None => None,
                    Some((s1, None)) => Some(LvalueSel::One(s1)),
                    Some((BitSel::Index(row), Some(col))) => Some(LvalueSel::Two { row, col }),
                    Some((BitSel::Range { .. }, Some(col))) => {
                        emitter.emit(Rich::custom(
                            e.span(),
                            "cannot slice outer dimension of 2D array",
                        ));
                        Some(LvalueSel::Two { row: 0, col })
                    }
                };
                Lvalue { name, sel, span }
            });

    text::whitespace().ignore_then(
        lvalue
            .then_ignore(just('=').padded())
            .then(expr_parser())
            .then_ignore(just(';'))
            .map_with(|(lhs, rhs), e| Stmt {
                lhs,
                rhs,
                span: to_span(e.span()),
            })
            .then_ignore(text::whitespace()),
    )
}

pub fn program_parser<'src>(
) -> impl Parser<'src, &'src str, Program, extra::Err<Rich<'src, char>>> + Clone {
    decl_parser()
        .then(stmt_parser().repeated().collect::<Vec<_>>())
        .then_ignore(text::whitespace())
        .then_ignore(end())
        .map(|(decls, stmts)| Program { decls, stmts })
}

/// Recover at semicolons so unfinished statements don't hide unrelated symbols.
/// Input must already have its comments masked. The CLI stays fail-fast.
pub fn parse_recovering(code: &str) -> (Program, Vec<(MySpan, String)>) {
    enum Item {
        Ports(Vec<Decl>, MySpan),
        Assignment(Stmt),
        Invalid(MySpan),
    }
    let skip = none_of(';')
        .repeated()
        .at_least(1)
        .then_ignore(just(';').or_not())
        .or(just(';').ignored())
        .map_with(|_, e| Item::Invalid(to_span(e.span())));
    let item = choice((
        one_decl().map_with(|ports, e| Item::Ports(ports, to_span(e.span()))),
        stmt_parser().map(Item::Assignment),
    ))
    .recover_with(via_parser(skip))
    .then_ignore(text::whitespace());
    let (items, errors) = text::whitespace()
        .ignore_then(item.repeated().collect::<Vec<_>>())
        .parse(code)
        .into_output_errors();
    let mut errors: Vec<_> = errors
        .into_iter()
        .map(|err| (to_span(*err.span()), err.reason().to_string()))
        .collect();
    let mut program = Program {
        decls: Vec::new(),
        stmts: Vec::new(),
    };
    let mut saw_assignment = false;
    for item in items.unwrap_or_default() {
        match item {
            Item::Ports(ports, span) => {
                if saw_assignment {
                    errors.push((span, "declarations must precede assignments".into()));
                }
                program.decls.extend(ports);
            }
            Item::Assignment(s) => {
                saw_assignment = true;
                program.stmts.push(s);
            }
            Item::Invalid(span) => {
                saw_assignment = true;
                // Keep the recovery span available for future diagnostics.
                let _ = span;
            }
        }
    }
    (program, errors)
}

pub struct MaskedSource {
    pub code: String,
    pub comments: Vec<MySpan>,
    pub unterminated: Option<MySpan>,
}

/// Replace `// ...` and `/* ... */` comments with ASCII spaces while preserving
/// every `\r` and `\n` and exact byte length (including across multi-byte UTF-8
/// comment text), so downstream parser spans index directly into `source`.
pub fn mask_comments(source: &str) -> MaskedSource {
    let bytes = source.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut comments = Vec::new();
    let mut unterminated = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            let start = i;
            out.push(b' ');
            out.push(b' ');
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(if bytes[i] == b'\r' { b'\r' } else { b' ' });
                i += 1;
            }
            comments.push(MySpan::new(start, i));
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let start = i;
            out.push(b' ');
            out.push(b' ');
            i += 2;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    out.push(b' ');
                    out.push(b' ');
                    i += 2;
                    closed = true;
                    break;
                }
                let b = bytes[i];
                out.push(if b == b'\n' || b == b'\r' { b } else { b' ' });
                i += 1;
            }
            comments.push(MySpan::new(start, i));
            if !closed {
                unterminated = Some(MySpan::new(start, start + 2));
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    // We only ever replace ASCII delimiters and whole comment runs (bounded by
    // ASCII `//`, `/*`, `*/`, `\n`) with single-byte ASCII spaces.
    MaskedSource {
        code: String::from_utf8(out).expect("mask_comments preserves UTF-8"),
        comments,
        unterminated,
    }
}

pub fn parse_program(
    source: &str,
    source_name: &str,
) -> Result<Program, crate::error::OptCellsError> {
    let cleaned = mask_comments(source);
    if let Some(span) = cleaned.unterminated {
        return Err(crate::error::OptCellsError::ParseDsl {
            message: "unterminated block comment".into(),
            span,
            source_name: source_name.into(),
            source_text: source.into(),
        });
    }
    let parsed = program_parser()
        .parse(cleaned.code.as_str())
        .into_result()
        .map_err(|errs| {
            let first = errs.into_iter().next().unwrap();
            crate::error::OptCellsError::ParseDsl {
                message: format!("{}", first.reason()),
                span: to_span(*first.span()),
                source_name: source_name.into(),
                source_text: source.into(),
            }
        });
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Expr {
        expr_parser()
            .parse(src)
            .into_result()
            .expect("parse failed")
    }

    #[test]
    fn single_bit_literal_0() {
        let e = parse("0");
        assert!(matches!(
            e,
            Expr::Lit {
                value: BitLiteral::Unsized(0),
                ..
            }
        ));
    }

    #[test]
    fn single_bit_literal_1() {
        let e = parse("1");
        assert!(matches!(
            e,
            Expr::Lit {
                value: BitLiteral::Unsized(1),
                ..
            }
        ));
    }

    #[test]
    fn identifier() {
        let e = parse("abc");
        if let Expr::Ref { name, sel, .. } = e {
            assert_eq!(name, "abc");
            assert!(sel.is_none());
        } else {
            panic!("not a ref");
        }
    }

    #[test]
    fn indexed_signal() {
        let e = parse("state[3]");
        if let Expr::Ref {
            name,
            sel: Some(BitSel::Index(i)),
            ..
        } = e
        {
            assert_eq!(name, "state");
            assert_eq!(i, 3);
        } else {
            panic!("not indexed ref");
        }
    }

    #[test]
    fn range_select() {
        let e = parse("state[3:0]");
        if let Expr::Ref {
            sel: Some(BitSel::Range { hi, lo }),
            ..
        } = e
        {
            assert_eq!((hi, lo), (3, 0));
        } else {
            panic!("not range ref");
        }
    }

    #[test]
    fn vector_literal_binary() {
        let e = parse("4'b0111");
        if let Expr::Lit {
            value: BitLiteral::Vector { width, value },
            ..
        } = e
        {
            assert_eq!((width, value), (4, 0b0111));
        } else {
            panic!("not vector lit");
        }
    }

    #[test]
    fn vector_literal_hex() {
        let e = parse("8'hFF");
        if let Expr::Lit {
            value: BitLiteral::Vector { width, value },
            ..
        } = e
        {
            assert_eq!((width, value), (8, 0xFF));
        } else {
            panic!("not vector lit");
        }
    }

    #[test]
    fn not_expression() {
        let e = parse("!a");
        assert!(matches!(e, Expr::Not { .. }));
    }

    #[test]
    fn and_expression() {
        let e = parse("a & b");
        assert!(matches!(e, Expr::And { .. }));
    }

    #[test]
    fn precedence_not_before_and() {
        let e = parse("!a & b");
        if let Expr::And { lhs, rhs, .. } = e {
            assert!(matches!(*lhs, Expr::Not { .. }));
            assert!(matches!(*rhs, Expr::Ref { .. }));
        } else {
            panic!("not AND");
        }
    }

    #[test]
    fn precedence_and_before_or() {
        let e = parse("a | b & c");
        assert!(matches!(e, Expr::Or { .. }));
    }

    #[test]
    fn equality_expression() {
        let e = parse("state == 4'b0111");
        assert!(matches!(e, Expr::Eq { .. }));
    }

    #[test]
    fn conditional_expression() {
        let e = parse("sel ? a : b");
        if let Expr::Mux {
            sel,
            if_true,
            if_false,
            ..
        } = e
        {
            assert!(matches!(*sel, Expr::Ref { ref name, .. } if name == "sel"));
            assert!(matches!(*if_true, Expr::Ref { ref name, .. } if name == "a"));
            assert!(matches!(*if_false, Expr::Ref { ref name, .. } if name == "b"));
        } else {
            panic!("not mux");
        }
    }

    #[test]
    fn conditional_has_lower_precedence_than_or() {
        let e = parse("a | sel ? b : c");
        if let Expr::Mux { sel, .. } = e {
            assert!(matches!(*sel, Expr::Or { .. }));
        } else {
            panic!("not mux");
        }
    }

    #[test]
    fn parens_override_precedence() {
        let e = parse("(a | b) & c");
        if let Expr::And { lhs, .. } = e {
            assert!(matches!(*lhs, Expr::Or { .. }));
        } else {
            panic!("expected outer AND");
        }
    }

    #[test]
    fn nand_expression_from_motivating_example() {
        let e = parse("!(a & b)");
        if let Expr::Not { inner, .. } = e {
            assert!(matches!(*inner, Expr::And { .. }));
        } else {
            panic!("expected NOT");
        }
    }

    fn bin(e: &Expr) -> (BinOp, &Expr, &Expr) {
        match e {
            Expr::Binary { op, lhs, rhs, .. } => (*op, lhs, rhs),
            other => panic!("not a binary op: {other:?}"),
        }
    }

    #[test]
    fn unsized_integer_literal() {
        assert!(matches!(
            parse("10"),
            Expr::Lit {
                value: BitLiteral::Unsized(10),
                ..
            }
        ));
    }

    #[test]
    fn tilde_is_bitwise_and_bang_is_logical() {
        assert!(matches!(parse("~a"), Expr::BitNot { .. }));
        assert!(matches!(parse("!a"), Expr::Not { .. }));
    }

    #[test]
    fn mul_binds_tighter_than_add_and_add_is_left_associative() {
        let e = parse("a - b + c * d");
        let (op, lhs, rhs) = bin(&e);
        assert_eq!(op, BinOp::Add);
        assert_eq!(bin(lhs).0, BinOp::Sub);
        assert_eq!(bin(rhs).0, BinOp::Mul);
    }

    #[test]
    fn relational_operators() {
        for (src, want) in [
            ("a < b", BinOp::Lt),
            ("a <= b", BinOp::Le),
            ("a > b", BinOp::Gt),
            ("a >= b", BinOp::Ge),
        ] {
            assert_eq!(bin(&parse(src)).0, want, "{src}");
        }
    }

    #[test]
    fn precedence_add_then_relational_then_equality_then_and() {
        // parses as   a & (((b + c) < d) == e)
        let e = parse("a & b + c < d == e");
        let Expr::And { rhs, .. } = e else {
            panic!("expected AND at the top");
        };
        let Expr::Eq { lhs, .. } = *rhs else {
            panic!("expected == under AND");
        };
        let (op, sum, _) = bin(&lhs);
        assert_eq!(op, BinOp::Lt);
        assert_eq!(bin(sum).0, BinOp::Add);
    }

    #[test]
    fn dynamic_index_takes_an_expression() {
        let e = parse("bitmap[idx + 1]");
        let Expr::DynIndex { name, index, .. } = e else {
            panic!("expected dynamic index");
        };
        assert_eq!(name, "bitmap");
        assert_eq!(bin(&index).0, BinOp::Add);
    }

    #[test]
    fn slice_assignment_target() {
        let p = parse_full("output y[3:0]; y[2:1] = 2'b10;");
        assert_eq!(
            p.stmts[0].lhs.sel,
            Some(LvalueSel::One(BitSel::Range { hi: 2, lo: 1 }))
        );
    }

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
                row: ArrayIndex::Dynamic(row_expr),
                col: ColSel::Bit(2),
                ..
            } => {
                assert_eq!(name, "arr");
                assert!(matches!(
                    *row_expr,
                    Expr::Ref {
                        ref name,
                        sel: None,
                        ..
                    } if name == "r"
                ));
            }
            other => panic!("unexpected {other:?}"),
        }

        match parse("arr[r][3:1]") {
            Expr::Index2D {
                name,
                row: ArrayIndex::Dynamic(row_expr),
                col: ColSel::Range { hi: 3, lo: 1 },
                ..
            } => {
                assert_eq!(name, "arr");
                assert!(matches!(
                    *row_expr,
                    Expr::Ref {
                        ref name,
                        sel: None,
                        ..
                    } if name == "r"
                ));
            }
            other => panic!("unexpected {other:?}"),
        }

        match parse("arr[0][c + 1]") {
            Expr::Index2D {
                name,
                row: ArrayIndex::Static(0),
                col: ColSel::Dynamic(col_expr),
                ..
            } => {
                assert_eq!(name, "arr");
                assert_eq!(bin(&col_expr).0, BinOp::Add);
            }
            other => panic!("unexpected {other:?}"),
        }

        match parse("arr[r][c]") {
            Expr::Index2D {
                name,
                row: ArrayIndex::Dynamic(row_expr),
                col: ColSel::Dynamic(col_expr),
                ..
            } => {
                assert_eq!(name, "arr");
                assert!(matches!(
                    *row_expr,
                    Expr::Ref {
                        ref name,
                        sel: None,
                        ..
                    } if name == "r"
                ));
                assert!(matches!(
                    *col_expr,
                    Expr::Ref {
                        ref name,
                        sel: None,
                        ..
                    } if name == "c"
                ));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn outer_range_in_2d_index_is_rejected() {
        let src1 = "input a; output y; arr[1:0][2] = a; y = 0;";
        let err = parse_program(src1, "bad2d.dsl").unwrap_err();
        assert!(format!("{err}").contains("outer dimension"), "{err}");
        if let crate::error::OptCellsError::ParseDsl { span, .. } = &err {
            assert_eq!(&src1[span.as_range()], "arr[1:0][2]");
        } else {
            panic!("expected ParseDsl, got {err:?}");
        }

        let src2 = "input a; output y; y = arr[1:0][2];";
        let err = parse_program(src2, "bad2d.dsl").unwrap_err();
        assert!(format!("{err}").contains("outer dimension"), "{err}");
        if let crate::error::OptCellsError::ParseDsl { span, .. } = &err {
            assert_eq!(&src2[span.as_range()], "arr[1:0][2]");
        } else {
            panic!("expected ParseDsl, got {err:?}");
        }

        let src3 = "input a; output y; y = arr[1:0][2] ;";
        let err = parse_program(src3, "bad2d.dsl").unwrap_err();
        assert!(format!("{err}").contains("outer dimension"), "{err}");
        if let crate::error::OptCellsError::ParseDsl { span, .. } = &err {
            assert_eq!(&src3[span.as_range()], "arr[1:0][2]");
        } else {
            panic!("expected ParseDsl, got {err:?}");
        }
    }

    #[test]
    fn spaced_2d_selectors_parse_on_lhs_and_rhs() {
        let p = parse_full("input a; output y; arr[ 0 ] [ 1 ] = a; y = arr[ 0 ] [ 1 ];");
        assert_eq!(
            p.stmts[0].lhs.sel,
            Some(LvalueSel::Two {
                row: 0,
                col: BitSel::Index(1),
            })
        );
        assert!(matches!(
            p.stmts[1].rhs,
            Expr::Index2D {
                ref name,
                row: ArrayIndex::Static(0),
                col: ColSel::Bit(1),
                ..
            } if name == "arr"
        ));
    }

    #[test]
    fn three_dimensional_indexing_is_rejected_on_lhs_and_rhs() {
        for src in [
            "input a; output y; arr[0][1][2] = a; y = 0;",
            "input a; output y; y = arr[0][1][2];",
        ] {
            let err =
                parse_program(src, "bad3d.dsl").expect_err(&format!("{src} should fail to parse"));
            assert!(
                matches!(err, crate::error::OptCellsError::ParseDsl { .. }),
                "{src}: expected ParseDsl, got {err:?}"
            );
        }
    }

    #[test]
    fn integer_overflow_in_2d_selectors_returns_parse_error() {
        for (src, expected_substr) in [
            (
                "input a; output y; arr[99999999999][0] = a; y = 0;",
                "integer literal does not fit in 32 bits",
            ),
            (
                "input a; output y; arr[0][99999999999:0] = a; y = 0;",
                "integer literal does not fit in 32 bits",
            ),
            (
                "input a; output y; y = arr[99999999999][0];",
                "unsized integer literal does not fit in 32 bits",
            ),
            (
                "input a; output y; y = arr[0][99999999999:0];",
                "integer literal does not fit in 32 bits",
            ),
        ] {
            let err = parse_program(src, "overflow2d.dsl")
                .expect_err(&format!("{src} should fail to parse"));
            match err {
                crate::error::OptCellsError::ParseDsl { message, span, .. } => {
                    assert!(
                        message.contains(expected_substr),
                        "{src}: expected '{expected_substr}' in '{message}'"
                    );
                    assert!(span.end > span.start, "{src}: empty span {span:?}");
                }
                other => panic!("{src}: expected ParseDsl, got {other:?}"),
            }
        }
    }

    fn parse_full(src: &str) -> Program {
        program_parser()
            .parse(src)
            .into_result()
            .expect("parse failed")
    }

    #[test]
    fn input_bit_decl() {
        let p = parse_full("input a;");
        assert_eq!(p.decls.len(), 1);
        assert!(matches!(
            p.decls[0],
            Decl::Input {
                width: Width::Bit,
                ..
            }
        ));
    }

    #[test]
    fn input_vector_decl() {
        let p = parse_full("input state[3:0];");
        if let Decl::Input {
            width: Width::Vector { hi, lo },
            ..
        } = &p.decls[0]
        {
            assert_eq!((*hi, *lo), (3, 0));
        } else {
            panic!();
        }
    }

    #[test]
    fn multiple_inputs_comma() {
        let p = parse_full("input a, b, c;");
        assert_eq!(p.decls.len(), 3);
    }

    #[test]
    fn output_decl() {
        let p = parse_full("output y;");
        assert!(matches!(p.decls[0], Decl::Output { .. }));
    }

    #[test]
    fn simple_assignment() {
        let p = parse_full("input a, b; output y; y = a & b;");
        assert_eq!(p.stmts.len(), 1);
        assert_eq!(p.stmts[0].lhs.name, "y");
    }

    #[test]
    fn motivating_example_one() {
        let p = parse_full("input a, b; output y; y = !(a & b);");
        assert_eq!(p.stmts.len(), 1);
        assert!(matches!(p.stmts[0].rhs, Expr::Not { .. }));
    }

    #[test]
    fn motivating_example_two() {
        let p = parse_full("input state[3:0]; output decoded; decoded = (state == 4'b0111);");
        assert_eq!(p.stmts.len(), 1);
        assert!(matches!(p.stmts[0].rhs, Expr::Eq { .. }));
    }

    #[test]
    fn line_and_block_comments_are_ignored() {
        let src = "\
// leading comment
input a, /* inline */ b; // trailing comment
/* multi-line
   block comment with 中文注释 */
output y;
y = a /* between tokens */ & b; // end without newline";
        let p = parse_program(src, "comments.dsl").expect("parse failed");
        assert_eq!(p.decls.len(), 3);
        assert_eq!(p.stmts.len(), 1);
        assert!(matches!(p.stmts[0].rhs, Expr::And { .. }));
    }

    #[test]
    fn comment_delimiter_interactions_follow_c_rules() {
        // `// /*` must not open a block comment; `/* // */` closes at `*/`.
        let src = "\
// /* not a block comment
input a, b;
/* // still inside block comment */
output y;
y = a/*split*/&/*split*/b;
";
        let p = parse_program(src, "mix.dsl").expect("parse failed");
        assert_eq!(p.decls.len(), 3);
        assert_eq!(p.stmts.len(), 1);
    }

    #[test]
    fn comment_only_program_parses_as_empty() {
        let p = parse_program("  // just a comment\n  /* and block */\n", "empty.dsl")
            .expect("empty comment-only program should parse");
        assert!(p.decls.is_empty());
        assert!(p.stmts.is_empty());
    }

    #[test]
    fn unterminated_block_comment_errors_at_opening_span() {
        let src = "input a;\n/* never closed\noutput y;";
        let err = parse_program(src, "bad.dsl").unwrap_err();
        match err {
            crate::error::OptCellsError::ParseDsl { message, span, .. } => {
                assert!(message.contains("unterminated block comment"), "{message}");
                assert_eq!(&src[span.as_range()], "/*");
            }
            other => panic!("expected ParseDsl, got {other:?}"),
        }
    }

    #[test]
    fn parse_error_after_utf8_comment_keeps_exact_source_span() {
        let src = "// 中文注释一行\n/* 第二行中文 */\ninput a; output y; y = @;";
        let err = parse_program(src, "utf8.dsl").unwrap_err();
        match err {
            crate::error::OptCellsError::ParseDsl { span, .. } => {
                let at_pos = src.find('@').unwrap();
                assert_eq!(span.start, at_pos);
            }
            other => panic!("expected ParseDsl, got {other:?}"),
        }
    }

    #[test]
    fn concat_and_repeat_expressions() {
        let e = parse("{a, b, 2'b01}");
        match e {
            Expr::Concat { items, .. } => assert_eq!(items.len(), 3),
            other => panic!("expected Concat, got {other:?}"),
        }

        let e = parse("{4{a}}");
        match e {
            Expr::Repeat { count, items, .. } => {
                assert_eq!(count, 4);
                assert_eq!(items.len(), 1);
            }
            other => panic!("expected Repeat, got {other:?}"),
        }

        let e = parse("{2{a, b}}");
        match e {
            Expr::Repeat { count, items, .. } => {
                assert_eq!(count, 2);
                assert_eq!(items.len(), 2);
            }
            other => panic!("expected Repeat, got {other:?}"),
        }
    }

    #[test]
    fn nested_concat_and_sized_literal_first_item() {
        // `{1'b0, a}` starts with a digit followed by `'` (not `{`) and must parse as Concat.
        let e = parse("{1'b0, {2{a, b}}, c}");
        match e {
            Expr::Concat { items, .. } => {
                assert_eq!(items.len(), 3);
                assert!(matches!(items[0], Expr::Lit { .. }));
                assert!(matches!(items[1], Expr::Repeat { count: 2, .. }));
            }
            other => panic!("expected Concat, got {other:?}"),
        }

        // Replication inside concat as first item
        let e = parse("{{3{a}}, b}");
        match e {
            Expr::Concat { items, .. } => {
                assert_eq!(items.len(), 2);
                assert!(matches!(items[0], Expr::Repeat { count: 3, .. }));
            }
            other => panic!("expected Concat, got {other:?}"),
        }
    }

    #[test]
    fn empty_concat_and_trailing_comma_fail_to_parse() {
        assert!(expr_parser().parse("{}").into_result().is_err());
        assert!(expr_parser().parse("{a,}").into_result().is_err());
        assert!(expr_parser().parse("{2{}}").into_result().is_err());
    }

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
            ("a[4'b15]", "invalid binary digit '5'"),
            (
                "4294967296",
                "unsized integer literal does not fit in 32 bits",
            ),
            (
                "{99999999999, a}",
                "unsized integer literal does not fit in 32 bits",
            ),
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
        for (src, expected_substr) in [
            (
                "input a[99999999999:0]; output y; y = 0;",
                "integer literal does not fit in 32 bits",
            ),
            (
                "input a[3:0]; output y[3:0]; y[99999999999] = a[0];",
                "integer literal does not fit in 32 bits",
            ),
            (
                "input a[3:0]; output y; y = a[99999999999];",
                "unsized integer literal does not fit in 32 bits",
            ),
            (
                "input a[3:0]; output y; y = a[99999999999:0];",
                "integer literal does not fit in 32 bits",
            ),
            (
                "input a[3:0]; output y; y = a[3:99999999999];",
                "integer literal does not fit in 32 bits",
            ),
            (
                "input a; output y; y = {99999999999{a}};",
                "replication count does not fit in 32 bits",
            ),
        ] {
            let err = parse_program(src, "overflow.dsl")
                .expect_err(&format!("{src} should fail to parse"));
            match err {
                crate::error::OptCellsError::ParseDsl { message, span, .. } => {
                    assert!(
                        message.contains(expected_substr),
                        "{src}: expected '{expected_substr}' in '{message}'"
                    );
                    assert!(span.end > span.start, "{src}: empty span {span:?}");
                }
                other => panic!("{src}: expected ParseDsl, got {other:?}"),
            }
        }
    }

    #[test]
    fn syntax_error_after_number_literal_reports_actual_token_not_eof() {
        for expr_src in ["(1", "(4'b0101"] {
            let src = format!("input a; output y; y = {expr_src};");
            let err = parse_program(&src, "syntax.dsl")
                .expect_err(&format!("{expr_src} should fail to parse"));
            match err {
                crate::error::OptCellsError::ParseDsl { message, span, .. } => {
                    assert!(
                        message.contains("';'"),
                        "{expr_src}: expected ';' in '{message}'"
                    );
                    assert!(
                        !message.contains("end of input"),
                        "{expr_src}: unexpected 'end of input' in '{message}'"
                    );
                    assert!(span.end > span.start, "{expr_src}: empty span {span:?}");
                }
                other => panic!("{expr_src}: expected ParseDsl, got {other:?}"),
            }
        }
    }
}
