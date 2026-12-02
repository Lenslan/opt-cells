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
    assert_eq!(
        words(&out.tcl)
            .into_iter()
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>(),
        tcl_commands(&out.report)
    );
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
