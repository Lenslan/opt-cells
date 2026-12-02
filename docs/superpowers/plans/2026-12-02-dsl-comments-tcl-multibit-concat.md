# DSL Comments, `--tcl` Output, Multi-Bit Intermediates & Bit Concatenation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add C/Verilog comments (`//`, `/* */`), `-t/--tcl <FILE>` standalone Tcl output, LHS-indexed/sliced multi-bit intermediate variables, and bit concatenation/replication (`{a, b}`, `{N{a, b}}`) to `opt-cells`.

**Architecture:** All four additions stay within the DSL frontend (`src/frontend/`) and CLI/reporting layer (`src/cli.rs`, `src/main.rs`, `src/lib.rs`, `src/report/mod.rs`), leaving `aig`, `match_npn`, and `mapper` untouched. Comments are stripped byte-preservingly before `chumsky` parsing so `ariadne` spans stay exact without enlarging parser stack frames; `-t/--tcl` uses a new structured `run_pipeline_detailed` API while keeping `run_pipeline` backwards compatible; multi-bit intermediates pre-scan LHS bit ranges before statement-order elaboration; concatenation/replication lower to LSB-first AIG bit vectors with Verilog self-determined operand widths.

**Tech Stack:** Rust 2021, `clap` 4, `chumsky` 0.10, `ariadne` 0.4, `tempfile` (dev).

> **Windows/MSVC build note:** On this machine, debug `cargo test` / `cargo clippy` commands require `RUSTFLAGS="-C symbol-mangling-version=v0"` to avoid MSVC `LNK1318` PDB symbol length errors. Always build `cargo build --release` at the end so `target/release/opt-cells.exe` picks up CLI changes.

---

## File Structure

| File | Responsibility |
|---|---|
| `src/frontend/parser.rs` | `strip_comments` preprocessor, `program_parser` trailing whitespace handling, `{a, b}` and `{N{a, b}}` expression parsing |
| `src/frontend/ast.rs` | `Expr::Concat` and `Expr::Repeat` AST variants + `Expr::span` |
| `src/frontend/elaborate.rs` | Stage 1 pre-scan of indexed/sliced undeclared intermediates, Stage 2 intermediate bit/slice assignment, `Concat`/`Repeat` type-checking and AIG elaboration |
| `src/frontend/library.rs` | Reject `Expr::Concat` and `Expr::Repeat` in cell library `function` |
| `src/report/mod.rs` | `render_report_and_tcl` returning `(report, tcl)` without double-rendering |
| `src/lib.rs` | `RunOutput` struct and `run_pipeline_detailed` (with `run_pipeline` delegating to it) |
| `src/cli.rs` | `-t, --tcl <FILE>` CLI option |
| `src/main.rs` | Write `-t` Tcl file, use `run_pipeline_detailed`, return clean exit code 1 on file write errors |
| `tests/tcl_output.rs` | Real-binary CLI & API integration tests for `-t, --tcl` |
| `tests/dsl_extensions.rs` | Exhaustive AIG + mapped netlist simulation tests for comments, multi-bit intermediates, and concatenation/replication |
| `README.md` | Document comments, `-t/--tcl`, multi-bit intermediate slicing, bit concatenation/replication, and `run_pipeline_detailed` |

---

### Task 1: DSL Comment Syntax (`//` and `/* ... */`)

**Files:**
- Modify: `src/frontend/parser.rs:328-353` (add `strip_comments`, allow whitespace before `end()`, wire into `parse_program`)
- Test: `src/frontend/parser.rs` (unit tests inside `mod tests`)

- [ ] **Step 1: Write failing unit tests for comments in `src/frontend/parser.rs`**

Append these tests inside `mod tests` at the bottom of `src/frontend/parser.rs`:

```rust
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
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib frontend::parser::tests::line_and_block_comments_are_ignored`
Expected: FAIL with parse error on `/`

- [ ] **Step 3: Implement `strip_comments` and update `program_parser` and `parse_program` in `src/frontend/parser.rs`**

Update `program_parser` and `parse_program` around lines 328-353 of `src/frontend/parser.rs`:

```rust
pub fn program_parser<'src>(
) -> impl Parser<'src, &'src str, Program, extra::Err<Rich<'src, char>>> + Clone {
    decl_parser()
        .then(stmt_parser().repeated().collect::<Vec<_>>())
        .then_ignore(text::whitespace())
        .then_ignore(end())
        .map(|(decls, stmts)| Program { decls, stmts })
}

/// Replace `// ...` and `/* ... */` comments with ASCII spaces while preserving
/// every `\r` and `\n` and exact byte length (including across multi-byte UTF-8
/// comment text), so downstream parser spans index directly into `source`.
fn strip_comments(
    source: &str,
    source_name: &str,
) -> Result<String, crate::error::OptCellsError> {
    let bytes = source.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            out.push(b' ');
            out.push(b' ');
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(if bytes[i] == b'\r' { b'\r' } else { b' ' });
                i += 1;
            }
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
            if !closed {
                return Err(crate::error::OptCellsError::ParseDsl {
                    message: "unterminated block comment".into(),
                    span: MySpan::new(start, start + 2),
                    source_name: source_name.into(),
                    source_text: source.into(),
                });
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    // Safety: we only ever replaced ASCII delimiters and whole comment runs
    // (bounded by ASCII `//`, `/*`, `*/`, `\n`) with single-byte ASCII spaces.
    Ok(String::from_utf8(out).expect("strip_comments preserves UTF-8"))
}

pub fn parse_program(
    source: &str,
    source_name: &str,
) -> Result<Program, crate::error::OptCellsError> {
    let cleaned = strip_comments(source, source_name)?;
    program_parser()
        .parse(cleaned.as_str())
        .into_result()
        .map_err(|errs| {
            let first = errs.into_iter().next().unwrap();
            crate::error::OptCellsError::ParseDsl {
                message: format!("{}", first.reason()),
                span: to_span(*first.span()),
                source_name: source_name.into(),
                source_text: source.into(),
            }
        })
}
```

- [ ] **Step 4: Run parser unit tests to verify all pass**

Run: `RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib frontend::parser::tests`
Expected: all parser tests PASS

- [ ] **Step 5: Commit**

```bash
git add src/frontend/parser.rs
git commit -m "feat(parser): support // and /* */ comments in DSL

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 2: CLI `-t, --tcl <FILE>` Output & Structured Pipeline API

**Files:**
- Modify: `src/report/mod.rs:44-135` (add `render_report_and_tcl`, have `render` delegate to it, add unit test)
- Modify: `src/lib.rs:13-48` (add `RunOutput`, `run_pipeline_detailed`, keep `run_pipeline` as wrapper)
- Modify: `src/cli.rs:9-28` (add `-t, --tcl <FILE>`)
- Modify: `src/main.rs:1-47` (use `run_pipeline_detailed`, write `-t` file, handle write errors without panic)
- Create: `tests/tcl_output.rs`

- [ ] **Step 1: Write failing unit test in `src/report/mod.rs` and integration tests in `tests/tcl_output.rs`**

Add a unit test at the end of `mod tests` in `src/report/mod.rs`:

```rust
    #[test]
    fn render_report_and_tcl_matches_individual_renderers() {
        let mut aig = Aig::new();
        let a = aig.add_input("a");
        let b = aig.add_input("b");
        let ab = aig.and(a, b);
        aig.add_output("y", ab.inv());
        let lib = CellLib {
            cells: vec![CellDecl {
                id: CellId(0),
                name: "NAND2".into(),
                inputs: vec!["a".into(), "b".into()],
                output_pin: "y".into(),
                tt: Tt64(0x7),
                n_inputs: 2,
            }],
            notes: vec![],
        };
        let netlist = MappedNetlist {
            cells: vec![CellInstance {
                uid: 0,
                cell_id: CellId(0),
                aig_node: ab.node,
                pin_inputs: vec![
                    PinInput {
                        leaf: a.node,
                        leaf_negated: false,
                    },
                    PinInput {
                        leaf: b.node,
                        leaf_negated: false,
                    },
                ],
                output_negated: true,
            }],
            outputs: vec![("y".into(), ab.node, true)],
            total_cells: 1,
        };
        let display: HashMap<String, String> = HashMap::new();
        let aliases: HashMap<(NodeId, bool), String> = HashMap::new();
        let input = ReportInput {
            aig: &aig,
            lib: &lib,
            netlist: &netlist,
            input_path: "inline.dsl",
            library_path: "basic.toml",
            display_names: &display,
            net_aliases: &aliases,
            name_prefix: "eco_",
        };

        let (report, tcl) = render_report_and_tcl(&input);
        assert_eq!(report, render(&input));
        assert_eq!(tcl, render_tcl(&input));
    }
```

Create `tests/tcl_output.rs`:

```rust
//! `-t, --tcl <FILE>`: write only the pure ECO Tcl commands to a separate file
//! without changing stdout / `-o` / `-q` report output.

mod common;

use std::process::{Command, Output};

use common::{tcl_commands, words};
use opt_cells::{run_pipeline_detailed, RunInputs};
use tempfile::tempdir;

const NAND_DSL: &str = "tests/fixtures/inputs/nand.dsl";
const BASIC_LIB: &str = "tests/fixtures/libs/basic.toml";

fn opt_cells(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_opt-cells"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(args)
        .output()
        .expect("run opt-cells")
}

fn stdout_of(out: &Output) -> String {
    assert!(
        out.status.success(),
        "exit {:?}\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout.clone()).unwrap()
}

#[test]
fn pipeline_detailed_returns_pure_tcl_and_total_cells() {
    let out = run_pipeline_detailed(RunInputs {
        input_path: "inline.dsl".into(),
        input_text: "input a, b; output y; y = !(a & b);".into(),
        library_path: BASIC_LIB.into(),
        prefix: None,
    })
    .unwrap();

    assert_eq!(out.total_cells, 1);
    assert!(out.report.contains(&out.tcl));
    assert!(!out.tcl.contains("opt-cells mapping report"));
    assert!(!out.tcl.contains("Cell usage"));
    assert_eq!(words(&out.tcl).into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>(), tcl_commands(&out.report));
}

#[test]
fn cli_tcl_writes_pure_tcl_while_stdout_keeps_full_report() {
    let dir = tempdir().unwrap();
    let tcl_path = dir.path().join("eco.tcl");
    let tcl_arg = tcl_path.to_str().unwrap();

    let report = stdout_of(&opt_cells(&[NAND_DSL, "-l", BASIC_LIB, "--tcl", tcl_arg]));
    let tcl = std::fs::read_to_string(&tcl_path).unwrap();

    assert!(report.contains("opt-cells mapping report"));
    assert!(report.contains(&tcl));
    assert!(!tcl.contains("opt-cells mapping report"));
    assert!(!tcl.contains("-------"));
    let expected = "\
create_cell  eco_NAND2_u0  [get_lib_cells */NAND2]
connect_net  a             [get_pin eco_NAND2_u0/a]
connect_net  b             [get_pin eco_NAND2_u0/b]
connect_net  y             [get_pin eco_NAND2_u0/y]
";
    let non_empty: Vec<Vec<&str>> = words(&tcl).into_iter().filter(|w| !w.is_empty()).collect();
    assert_eq!(non_empty, words(expected), "{tcl}");
}

#[test]
fn cli_short_t_combines_with_quiet_and_prefix() {
    let dir = tempdir().unwrap();
    let tcl_path = dir.path().join("eco.tcl");
    let tcl_arg = tcl_path.to_str().unwrap();

    let summary = stdout_of(&opt_cells(&[
        NAND_DSL, "-l", BASIC_LIB, "-q", "-p", "fix1", "-t", tcl_arg,
    ]));
    assert_eq!(summary, "total cells: 1\n");

    let tcl = std::fs::read_to_string(&tcl_path).unwrap();
    assert!(tcl.contains("eco_fix1_NAND2_u0"), "{tcl}");
}

#[test]
fn cli_tcl_and_output_write_separate_files() {
    let dir = tempdir().unwrap();
    let report_path = dir.path().join("report.txt");
    let tcl_path = dir.path().join("eco.tcl");

    let stdout = stdout_of(&opt_cells(&[
        NAND_DSL,
        "-l",
        BASIC_LIB,
        "-o",
        report_path.to_str().unwrap(),
        "-t",
        tcl_path.to_str().unwrap(),
    ]));
    assert!(stdout.is_empty(), "{stdout}");

    let report = std::fs::read_to_string(&report_path).unwrap();
    let tcl = std::fs::read_to_string(&tcl_path).unwrap();
    assert!(report.contains("opt-cells mapping report"));
    assert!(report.contains(&tcl));
    assert!(!tcl.contains("Cell usage"));
}

#[test]
fn cli_tcl_writes_empty_file_for_zero_cell_circuit() {
    let dir = tempdir().unwrap();
    let dsl_path = dir.path().join("const.dsl");
    let tcl_path = dir.path().join("zero.tcl");
    std::fs::write(&dsl_path, "output y; y = 1'b0;\n").unwrap();

    let summary = stdout_of(&opt_cells(&[
        dsl_path.to_str().unwrap(),
        "-l",
        BASIC_LIB,
        "-q",
        "-t",
        tcl_path.to_str().unwrap(),
    ]));
    assert_eq!(summary, "total cells: 0\n");
    assert_eq!(std::fs::read_to_string(&tcl_path).unwrap(), "");
}

#[test]
fn cli_does_not_create_tcl_file_when_pipeline_fails() {
    let dir = tempdir().unwrap();
    let tcl_path = dir.path().join("should_not_exist.tcl");

    let out = opt_cells(&[
        NAND_DSL,
        "-l",
        BASIC_LIB,
        "--prefix",
        "bad/prefix",
        "-t",
        tcl_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!tcl_path.exists());
}

#[test]
fn cli_returns_exit_code_1_when_tcl_path_cannot_be_written() {
    let dir = tempdir().unwrap();
    let missing_dir_file = dir.path().join("no_such_dir").join("eco.tcl");

    let out = opt_cells(&[
        NAND_DSL,
        "-l",
        BASIC_LIB,
        "-t",
        missing_dir_file.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("failed to write"), "{stderr}");
}
```

- [ ] **Step 2: Run tests to verify they fail to compile**

Run: `RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --test tcl_output`
Expected: FAIL to compile (`run_pipeline_detailed` not found)

- [ ] **Step 3: Implement changes in `src/report/mod.rs`, `src/lib.rs`, `src/cli.rs`, `src/main.rs`**

In `src/report/mod.rs`, replace `pub fn render(r: &ReportInput) -> String` with:

```rust
pub fn render(r: &ReportInput) -> String {
    render_report_and_tcl(r).0
}

pub fn render_report_and_tcl(r: &ReportInput) -> (String, String) {
    let mut out = String::new();
    let hdr = "=".repeat(63);
    let sep = "-".repeat(63);

    out.push_str(&hdr);
    out.push('\n');
    out.push_str("  opt-cells mapping report\n");
    out.push_str(&hdr);
    out.push('\n');
    out.push_str(&format!("  Input file       : {}\n", r.input_path));
    out.push_str(&format!("  Cell library     : {}\n", r.library_path));
    out.push_str(&format!("  Total cells used : {}\n", r.netlist.total_cells));
    out.push_str(&sep);
    out.push('\n');
    out.push_str("  Mapped netlist\n");
    out.push_str(&sep);
    out.push('\n');

    let mut po_at: HashMap<(NodeId, bool), Vec<String>> = HashMap::new();
    for (name, node, invert) in &r.netlist.outputs {
        let label = r
            .display_names
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.clone());
        po_at.entry((*node, *invert)).or_default().push(label);
    }

    let mut signal_uid: HashMap<(NodeId, bool), u32> = HashMap::new();
    for c in &r.netlist.cells {
        signal_uid.insert((c.aig_node, c.output_negated), c.uid);
    }

    for c in &r.netlist.cells {
        let cell = r.lib.cells.iter().find(|x| x.id == c.cell_id);
        let cell_name = cell.map(|x| x.name.as_str()).unwrap_or("???");
        let mut pin_str = String::from("(");
        if let Some(cell) = cell {
            for (i, pi) in c.pin_inputs.iter().enumerate() {
                if i > 0 {
                    pin_str.push_str(", ");
                }
                let pin_name = cell.inputs.get(i).map(|s| s.as_str()).unwrap_or("?");
                let label = leaf_label(r, pi.leaf, pi.leaf_negated, &signal_uid);
                pin_str.push_str(&format!("{}={}", pin_name, label));
            }
        }
        pin_str.push(')');

        let out_label = if let Some(names) = po_at.get(&(c.aig_node, c.output_negated)) {
            names.join(", ")
        } else {
            alias_label(r, c.aig_node, c.output_negated)
                .unwrap_or_else(|| format!("n{}", c.aig_node.0))
        };
        out.push_str(&format!(
            "  u{} : {}  {}  -> {}\n",
            c.uid, cell_name, pin_str, out_label
        ));
    }

    let tcl = render_tcl(r);

    out.push('\n');
    out.push_str(&sep);
    out.push('\n');
    out.push_str("  Tcl script\n");
    out.push_str(&sep);
    out.push('\n');
    out.push_str(&tcl);
    out.push('\n');
    out.push_str(&sep);
    out.push('\n');
    out.push_str("  Cell usage\n");
    out.push_str(&sep);
    out.push('\n');

    let mut counts: HashMap<&str, u32> = HashMap::new();
    for c in &r.netlist.cells {
        let cell = r.lib.cells.iter().find(|x| x.id == c.cell_id);
        let name = cell.map(|x| x.name.as_str()).unwrap_or("???");
        *counts.entry(name).or_default() += 1;
    }
    let mut counts_vec: Vec<_> = counts.into_iter().collect();
    counts_vec.sort_by_key(|(name, _)| *name);
    for (name, n) in counts_vec {
        out.push_str(&format!("  {} x {}\n", name, n));
    }
    out.push_str(&hdr);
    out.push('\n');
    (out, tcl)
}
```

In `src/lib.rs`, add `RunOutput` and `run_pipeline_detailed`:

```rust
pub struct RunOutput {
    pub report: String,
    pub tcl: String,
    pub display_names: HashMap<String, String>,
    pub total_cells: usize,
}

pub fn run_pipeline_detailed(inputs: RunInputs) -> Result<RunOutput, OptCellsError> {
    let name_prefix = report::name_prefix(inputs.prefix.as_deref())?;
    let prog = frontend::parser::parse_program(&inputs.input_text, &inputs.input_path)?;
    let elab = frontend::elaborate::elaborate(&prog, &inputs.input_path, &inputs.input_text)?;
    let lib = frontend::library::load_library(&inputs.library_path)?;
    let mut aig = elab.aig;
    let mut netlist = mapper::map_aig(&aig, &lib)?;
    let mut rewritten_aig = aig.clone();
    if mapper::rewrite_for_library(&mut rewritten_aig, &lib) {
        let rewritten_netlist = mapper::map_aig(&rewritten_aig, &lib)?;
        if rewritten_netlist.total_cells < netlist.total_cells {
            aig = rewritten_aig;
            netlist = rewritten_netlist;
        }
    }
    let (report, tcl) = report::render_report_and_tcl(&report::ReportInput {
        aig: &aig,
        lib: &lib,
        netlist: &netlist,
        input_path: &inputs.input_path,
        library_path: &inputs.library_path,
        display_names: &elab.display_names,
        net_aliases: &elab.net_aliases,
        name_prefix: &name_prefix,
    });
    Ok(RunOutput {
        report,
        tcl,
        display_names: elab.display_names,
        total_cells: netlist.total_cells,
    })
}

pub fn run_pipeline(inputs: RunInputs) -> Result<(String, HashMap<String, String>), OptCellsError> {
    let out = run_pipeline_detailed(inputs)?;
    Ok((out.report, out.display_names))
}
```

In `src/cli.rs`, add `tcl` to `Args`:

```rust
    /// Write Tcl script to file.
    #[arg(short = 't', long = "tcl")]
    pub tcl: Option<String>,
```

In `src/main.rs`, update `main`:

```rust
use std::io::Read;
use std::process::ExitCode;

use clap::Parser;
use opt_cells::cli::Args;
use opt_cells::{run_pipeline_detailed, RunInputs};

fn main() -> ExitCode {
    let args = Args::parse();
    let (text, name) = match read_input(&args.input) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {}", e);
            return ExitCode::from(1);
        }
    };
    let result = run_pipeline_detailed(RunInputs {
        input_path: name,
        input_text: text,
        library_path: args.library.clone(),
        prefix: args.prefix.clone(),
    });
    match result {
        Ok(output) => {
            if let Some(tcl_path) = &args.tcl {
                if let Err(e) = std::fs::write(tcl_path, &output.tcl) {
                    eprintln!("error: failed to write '{}': {}", tcl_path, e);
                    return ExitCode::from(1);
                }
            }
            let final_text = if args.quiet {
                format!("total cells: {}\n", output.total_cells)
            } else {
                output.report
            };
            if let Some(out_path) = &args.output {
                if let Err(e) = std::fs::write(out_path, &final_text) {
                    eprintln!("error: failed to write '{}': {}", out_path, e);
                    return ExitCode::from(1);
                }
            } else {
                print!("{}", final_text);
            }
            ExitCode::from(0)
        }
        Err(err) => {
            let _ = err.render(&mut std::io::stderr());
            ExitCode::from(1)
        }
    }
}
```

- [ ] **Step 4: Run report unit tests and `tcl_output` integration tests**

Run: `RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib report::tests && RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --test tcl_output`
Expected: all PASS

- [ ] **Step 5: Commit**

```bash
git add src/report/mod.rs src/lib.rs src/cli.rs src/main.rs tests/tcl_output.rs
git commit -m "feat(cli): add -t/--tcl option to write Tcl script to a file

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 3: Multi-Bit Intermediate Variables via LHS Indexing/Slicing

**Files:**
- Modify: `src/frontend/elaborate.rs:413-547` (add `prescan_intermediates`, generalize intermediate assignment in `assign_stmt`, add unit tests)

- [ ] **Step 1: Write failing unit tests in `src/frontend/elaborate.rs`**

Append these tests inside `mod tests` of `src/frontend/elaborate.rs`:

```rust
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
        assert!(elab_err("input a, b; output y; t[0] = a; t[0] = b; y = t[0];")
            .contains("duplicate assignment"));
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
        assert!(elab_err("input a[3:0]; output y; t[1:0] = a; y = t[0];").contains("width mismatch"));
        assert!(elab_err("input a; output y; t[0] = a; y = t[1];").contains("out of range"));
    }
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib frontend::elaborate::tests::explicit_range_intermediate_preserves_carry`
Expected: FAIL with `"assignment to undeclared signal 'tmp'"`

- [ ] **Step 3: Implement `prescan_intermediates` and intermediate slice/bit assignment in `src/frontend/elaborate.rs`**

Add `prescan_intermediates` on `Elaborator` and update `assign_stmt` + `elaborate` in `src/frontend/elaborate.rs`:

```rust
    /// Stage 1: pre-scan statements for undeclared signals assigned with bit/slice
    /// selectors (`tmp[i] = ...` or `tmp[hi:lo] = ...`) and register each as a
    /// vector intermediate spanning its `[max_hi:min_lo]` assigned bounds.
    fn prescan_intermediates(&mut self, stmts: &[Stmt]) {
        let mut bounds: HashMap<String, (u32, u32)> = HashMap::new();
        for s in stmts {
            let name = &s.lhs.name;
            if self.decl_widths.contains_key(name) {
                continue;
            }
            let Some(sel) = s.lhs.sel else {
                continue;
            };
            let (lo, hi) = match sel {
                BitSel::Index(i) => (i, i),
                BitSel::Range { hi, lo } => (lo.min(hi), lo.max(hi)),
            };
            bounds
                .entry(name.clone())
                .and_modify(|(cur_lo, cur_hi)| {
                    *cur_lo = (*cur_lo).min(lo);
                    *cur_hi = (*cur_hi).max(hi);
                })
                .or_insert((lo, hi));
        }
        for (name, (lo, hi)) in bounds {
            self.decl_widths
                .insert(name.clone(), Width::Vector { hi, lo });
            self.intermediates.insert(name);
        }
    }
```

Update `assign_stmt` in `src/frontend/elaborate.rs`:

```rust
    fn assign_stmt(&mut self, s: &Stmt) -> Result<(), OptCellsError> {
        let rhs_ty = self.ty(&s.rhs)?;
        let name = &s.lhs.name;
        let Some(target_w) = self.decl_widths.get(name).copied() else {
            return self.define_intermediate(s, rhs_ty);
        };
        if self.inputs.contains(name) {
            return Err(self.err(format!("cannot assign to input '{}'", name), s.lhs.span));
        }
        let is_intermediate = self.intermediates.contains(name);

        // (internal name, display label) of every bit driven, LSB first.
        let targets: Vec<(String, String)> = match (target_w, s.lhs.sel) {
            (Width::Bit, None) => vec![(name.clone(), name.clone())],
            (Width::Bit, Some(_)) => {
                return Err(self.err(
                    format!(
                        "signal '{}' is single-bit; cannot use bit index on lhs",
                        name
                    ),
                    s.lhs.span,
                ))
            }
            (Width::Vector { .. }, sel) => {
                let (lo, hi) = self
                    .resolve_sel(name, sel, s.lhs.span)?
                    .expect("vector signal resolves to a range");
                (lo..=hi)
                    .map(|i| (bit_key(name, i), bit_label(name, i)))
                    .collect()
            }
        };

        let lhs_width = targets.len() as u32;
        if !rhs_ty.flex && rhs_ty.width > lhs_width {
            return Err(self.err(
                format!(
                    "width mismatch: lhs is {} bits, rhs is {} bits",
                    lhs_width, rhs_ty.width
                ),
                s.span,
            ));
        }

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
```

And in `pub fn elaborate(...)`, call `el.prescan_intermediates(&program.stmts);` right after the `for d in &program.decls` loop and before `for s in &program.stmts`.

- [ ] **Step 4: Run elaborate unit tests to verify all pass**

Run: `RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib frontend::elaborate::tests`
Expected: all PASS

- [ ] **Step 5: Commit**

```bash
git add src/frontend/elaborate.rs
git commit -m "feat(elaborate): support indexed and sliced multi-bit intermediate variables

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 4: Bit Concatenation & Replication (`{a, b, c}` and `{N{a, b}}`)

**Files:**
- Modify: `src/frontend/ast.rs:53-165` (add `Expr::Concat`, `Expr::Repeat`, update `Expr::span`)
- Modify: `src/frontend/parser.rs:99-105` (parse `{items}` and `{N{items}}` as `primary`, add unit tests)
- Modify: `src/frontend/elaborate.rs:206-406` (type-check and elaborate `Concat` / `Repeat`, add unit tests)
- Modify: `src/frontend/library.rs:121-209` (reject `Concat` / `Repeat` in cell `function`, add unit test)

- [ ] **Step 1: Write failing unit tests across `parser.rs`, `elaborate.rs`, and `library.rs`**

In `src/frontend/parser.rs` (`mod tests`), add:

```rust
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
```

In `src/frontend/elaborate.rs` (`mod tests`), add:

```rust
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
```

In `src/frontend/library.rs` (`mod tests`), add:

```rust
    #[test]
    fn rejects_concat_in_cell_function() {
        let toml = r#"
[[cell]]
name = "X"
inputs = ["a", "b"]
output = "y"
function = "{a, b}"
"#;
        let f = write_tmp(toml);
        let err = load_library(f.path().to_str().unwrap()).unwrap_err();
        assert!(format!("{}", err).contains("concatenation"));
    }
```

- [ ] **Step 2: Run tests to verify they fail to compile**

Run: `RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib frontend::parser::tests::concat_and_repeat_expressions`
Expected: FAIL to compile (`Expr::Concat` / `Expr::Repeat` not defined)

- [ ] **Step 3: Implement `Expr::Concat` & `Expr::Repeat` across `ast.rs`, `parser.rs`, `elaborate.rs`, `library.rs`**

In `src/frontend/ast.rs`, add to `enum Expr`:

```rust
    /// Bit concatenation `{a, b, c}`, MSB first.
    Concat {
        items: Vec<Expr>,
        span: Span,
    },
    /// Replication `{count{a, b}}`: repeat the inner concatenation `count` times.
    Repeat {
        count: u32,
        items: Vec<Expr>,
        span: Span,
    },
```

And add `| Expr::Concat { span, .. } | Expr::Repeat { span, .. }` to `Expr::span(&self)`.

In `src/frontend/parser.rs`, inside `expr_parser`'s `recursive(|expr| { ... })`, right after `let parens = ...;` (around line 101):

```rust
        enum BraceBody {
            Repeat(u32, Vec<Expr>),
            Concat(Vec<Expr>),
        }
        let repeat_count = text::int(10).try_map(|s: &str, span| {
            s.parse::<u32>()
                .map_err(|_| Rich::custom(span, "replication count does not fit in 32 bits"))
        });
        let concat_items = expr
            .clone()
            .separated_by(just(',').padded())
            .at_least(1)
            .collect::<Vec<_>>();
        let braces = choice((
            repeat_count
                .padded()
                .then(
                    concat_items
                        .clone()
                        .delimited_by(just('{').padded(), just('}').padded()),
                )
                .map(|(count, items)| BraceBody::Repeat(count, items)),
            concat_items.map(BraceBody::Concat),
        ))
        .delimited_by(just('{').padded(), just('}').padded())
        .map_with(|body, e| {
            let span = to_span(e.span());
            match body {
                BraceBody::Repeat(count, items) => Expr::Repeat { count, items, span },
                BraceBody::Concat(items) => Expr::Concat { items, span },
            }
        });

        let primary = choice((parens, braces, vec_lit, int_lit, signal_ref)).padded();
```

In `src/frontend/elaborate.rs`:
1. Add helper on `Elaborator`:

```rust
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
```

2. Add arms to `Elaborator::ty`:

```rust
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
```

3. Add arms to `Elaborator::eval`:

```rust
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
```

In `src/frontend/library.rs`, add to `eval_expr_to_aig`:

```rust
        Concat { .. } | Repeat { .. } => Err("concatenation not allowed in cell function".into()),
```

- [ ] **Step 4: Run all library unit tests**

Run: `RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --lib`
Expected: all PASS

- [ ] **Step 5: Commit**

```bash
git add src/frontend/ast.rs src/frontend/parser.rs src/frontend/elaborate.rs src/frontend/library.rs
git commit -m "feat(dsl): support bit concatenation and replication ({a, b}, {N{a, b}})

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 5: End-to-End Exhaustive Simulation Integration Tests

**Files:**
- Create: `tests/dsl_extensions.rs`

- [ ] **Step 1: Write comprehensive end-to-end tests in `tests/dsl_extensions.rs`**

Create `tests/dsl_extensions.rs` testing AIG and mapped netlist equivalence exhaustively against integer reference models, plus `eco_` aliases and `--prefix` interaction:

```rust
//! End-to-end tests for DSL comments, multi-bit intermediate variables,
//! and bit concatenation / replication.
//!
//! Every positive functional case checks both the elaborated AIG and the mapped
//! netlist exhaustively against an integer reference model.

mod common;

use std::collections::HashMap;

use common::tcl_commands;
use opt_cells::frontend::elaborate::elaborate;
use opt_cells::frontend::library::load_library;
use opt_cells::frontend::parser::parse_program;
use opt_cells::mapper::map_aig;
use opt_cells::{run_pipeline_detailed, RunInputs};

type Port = (&'static str, u32);

fn lib_path() -> String {
    format!("{}/workspace/lib/basic.toml", env!("CARGO_MANIFEST_DIR"))
}

fn bit_names(ports: &[Port]) -> Vec<String> {
    let mut out = Vec::new();
    for (name, w) in ports {
        if *w == 0 {
            out.push(name.to_string());
        } else {
            for i in 0..*w {
                out.push(format!("{}__{}", name, i));
            }
        }
    }
    out
}

fn collect(values: &HashMap<String, bool>, port: &Port) -> u64 {
    let (name, w) = port;
    let get = |key: &str| -> u64 {
        *values
            .get(key)
            .unwrap_or_else(|| panic!("output bit '{key}' missing")) as u64
    };
    if *w == 0 {
        get(name)
    } else {
        (0..*w).map(|i| get(&format!("{}__{}", name, i)) << i).sum()
    }
}

fn check(src: &str, ins: &[Port], outs: &[Port], reference: impl Fn(&[u64]) -> Vec<u64>) {
    let prog = parse_program(src, "ext.dsl").unwrap_or_else(|e| panic!("parse failed: {e}\n{src}"));
    let elab =
        elaborate(&prog, "ext.dsl", src).unwrap_or_else(|e| panic!("elaborate failed: {e}\n{src}"));
    let lib = load_library(&lib_path()).expect("load library");
    let netlist = map_aig(&elab.aig, &lib).expect("map");

    let in_bits = bit_names(ins);
    assert!(in_bits.len() <= 10, "exhaustive simulation is bounded");
    for pattern in 0..(1u64 << in_bits.len()) {
        let mut assignment = HashMap::new();
        for (i, name) in in_bits.iter().enumerate() {
            assignment.insert(name.clone(), (pattern >> i) & 1 == 1);
        }
        let mut vals = Vec::new();
        let mut pos = 0;
        for (_, w) in ins {
            let nb = (*w).max(1);
            vals.push((pattern >> pos) & ((1u64 << nb) - 1));
            pos += nb;
        }
        let expected = reference(&vals);
        let aig_out = common::simulate_aig(&elab.aig, &assignment);
        let net_out = common::simulate_netlist(&elab.aig, &lib, &netlist, &assignment);
        for (idx, port) in outs.iter().enumerate() {
            let got_aig = collect(&aig_out, port);
            let got_net = collect(&net_out, port);
            assert_eq!(got_aig, expected[idx], "AIG mismatch on inputs {vals:?}");
            assert_eq!(got_net, expected[idx], "netlist mismatch on inputs {vals:?}");
        }
    }
}

#[test]
fn comments_in_full_pipeline_do_not_affect_logic() {
    let src = "\
// 4-bit adder with carry via multi-bit intermediate
/* 支持中文注释
   和多行块注释 */
input a[2:0], /* operand b */ b[2:0];
output sum[3:0]; // 4-bit output
tmp[3:0] = a + b; // 显式4位保留进位
sum = /* pass through */ tmp;
";
    check(src, &[("a", 3), ("b", 3)], &[("sum", 4)], |v| {
        vec![v[0] + v[1]]
    });
}

#[test]
fn multi_bit_intermediate_assembled_out_of_order_and_sliced() {
    let src = "\
input a[1:0], b[1:0], c;
output y[4:0];
// out-of-order bit and slice assembly + incremental read of assigned bit
bus[4:3] = a ^ b;
bus[0] = c;
bus[2:1] = a & b;
y = bus + {4'b0000, bus[0]};
";
    check(src, &[("a", 2), ("b", 2), ("c", 1)], &[("y", 5)], |v| {
        let (a, b, c) = (v[0], v[1], v[2]);
        let bus = ((a ^ b) << 3) | ((a & b) << 1) | c;
        vec![(bus + c) & 0x1F]
    });
}

#[test]
fn concat_and_replication_in_arithmetic_and_compare() {
    let src = "\
input a[1:0], b[1:0], s;
output packed[7:0], eq_flag;
// {2{a}} (4b), {s, 1'b0} (2b), b (2b) => 8 bits
packed = {{2{a}}, s, 1'b0, b};
// compare 3-bit zero-extended sum with 3-bit concat (3'b110 == 6)
eq_flag = ({1'b0, a} + {1'b0, b}) == {2'b11, 1'b0};
";
    check(
        src,
        &[("a", 2), ("b", 2), ("s", 1)],
        &[("packed", 8), ("eq_flag", 0)],
        |v| {
            let (a, b, s) = (v[0], v[1], v[2]);
            let packed = (a << 6) | (a << 4) | (s << 3) | b;
            let eq_flag = u64::from((a + b) == 6);
            vec![packed, eq_flag]
        },
    );
}

#[test]
fn repeat_multi_item_concat_sign_extension_pattern() {
    let src = "\
input x[2:0], sign;
output sext[5:0], dup[5:0];
sext = {{3{sign}}, x};
dup = {2{sign, x[1:0]}};
";
    check(
        src,
        &[("x", 3), ("sign", 1)],
        &[("sext", 6), ("dup", 6)],
        |v| {
            let (x, sign) = (v[0], v[1]);
            let hi = if sign == 1 { 0b111 } else { 0 };
            let sext = (hi << 3) | x;
            let unit = (sign << 2) | (x & 0b11);
            let dup = (unit << 3) | unit;
            vec![sext, dup]
        },
    );
}

#[test]
fn eco_indexed_intermediate_respects_custom_prefix_in_tcl() {
    let src = "\
// eco_ indexed intermediate should appear in Tcl under --prefix
input a, b, c, d;
output y;
eco_mid[0] = a & b;
eco_mid[1] = c | d;
y = eco_mid[0] ^ eco_mid[1];
";
    let out = run_pipeline_detailed(RunInputs {
        input_path: "eco_mid.dsl".into(),
        input_text: src.into(),
        library_path: "tests/fixtures/libs/basic.toml".into(),
        prefix: Some("p2".into()),
    })
    .unwrap();

    let cmds = tcl_commands(&out.report);
    assert!(cmds.contains(&vec!["create_net", "eco_p2_mid[0]"]), "{}", out.tcl);
    assert!(cmds.contains(&vec!["create_net", "eco_p2_mid[1]"]), "{}", out.tcl);
    assert!(out.tcl.contains("eco_p2_mid[0]"), "{}", out.tcl);
    assert!(out.tcl.contains("eco_p2_mid[1]"), "{}", out.tcl);
}
```

- [ ] **Step 2: Run the new integration tests**

Run: `RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --test dsl_extensions`
Expected: all PASS

- [ ] **Step 3: Commit**

```bash
git add tests/dsl_extensions.rs
git commit -m "test: add end-to-end simulation tests for comments, multi-bit intermediates, and concat

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 6: Update `README.md` & Run Full Verification + Release Build

**Files:**
- Modify: `README.md`

- [ ] **Step 1: Update `README.md` sections**

Update the following sections in `README.md`:
1. **主要功能**: mention DSL 注释（`//`、`/* ... */`）、多 bit 中间信号分位/切片赋值、位拼接与重复拼接（`{a, b}`、`{N{a, b}}`）以及 `-t, --tcl` 独立输出 Tcl 脚本。
2. **CLI 参数表 & 快速开始**: add `-t, --tcl <FILE>` row and usage example (`-t eco.tcl`, `-q -t eco.tcl`).
3. **DSL 语法**:
   - Add a **注释** subsection documenting `//` single-line and `/* ... */` non-nested block comments.
   - Update **赋值** subsection to document LHS bit/slice assignments on undeclared multi-bit intermediates (e.g. `sum[4:0] = a[3:0] + b[3:0];`, `bus[0] = a; bus[1] = b;`).
   - Update **表达式** table, precedence list, and **向量语义** to document `{a, b, c}` and `{N{a, b}}` (MSB-first, requires explicitly sized operands, `N >= 1`), and remove `拼接` from the "当前限制" line (`不支持 &&、||、移位、缩位运算...`).
   - Update **单元库格式** library function constraints to note that concatenation is not allowed in cell `function`.
4. **Rust API**: mention `run_pipeline_detailed` / `RunOutput` alongside `run_pipeline`.

- [ ] **Step 2: Run formatting, clippy, full test suite, and release build**

Run:
```bash
cargo fmt --all -- --check
RUSTFLAGS="-C symbol-mangling-version=v0" cargo clippy --all-targets -- -D warnings
RUSTFLAGS="-C symbol-mangling-version=v0" cargo test --all-targets
cargo build --release
```
Expected: all pass with 0 warnings and 0 failures.

- [ ] **Step 3: Smoke-test the release binary**

Run:
```bash
./target/release/opt-cells.exe --help
```
Verify `-t, --tcl <TCL>` appears in help output.

- [ ] **Step 4: Commit `README.md`**

```bash
git add README.md
git commit -m "README: document comments, --tcl, multi-bit intermediates, and concatenation

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```
