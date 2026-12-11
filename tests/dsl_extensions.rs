//! End-to-end tests for DSL comments, multi-bit intermediate variables,
//! bit concatenation / replication, 2D intermediate arrays, and literal validation.
//!
//! Every positive functional case checks both the elaborated AIG and the mapped
//! netlist exhaustively against an integer reference model.

mod common;

use std::collections::HashMap;
use std::process::Command;

use common::tcl_commands;
use opt_cells::frontend::elaborate::elaborate;
use opt_cells::frontend::library::load_library;
use opt_cells::frontend::parser::parse_program;
use opt_cells::mapper::map_aig;
use opt_cells::{run_pipeline_detailed, RunInputs};
use tempfile::tempdir;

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
            assert_eq!(
                got_net, expected[idx],
                "netlist mismatch on inputs {vals:?}"
            );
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
    check(src, &[("a", 2), ("b", 2), ("c", 0)], &[("y", 5)], |v| {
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
        &[("a", 2), ("b", 2), ("s", 0)],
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
        &[("x", 3), ("sign", 0)],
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
eco_mid[1] = c & d;
y = eco_mid[0] | eco_mid[1];
";
    let out = run_pipeline_detailed(RunInputs {
        input_path: "eco_mid.dsl".into(),
        input_text: src.into(),
        library_path: "tests/fixtures/libs/basic.toml".into(),
        prefix: Some("p2".into()),
    })
    .unwrap();

    let cmds = tcl_commands(&out.report);
    assert!(
        cmds.contains(&vec!["create_net", "eco_p2_mid[0]"]),
        "{}",
        out.tcl
    );
    assert!(
        cmds.contains(&vec!["create_net", "eco_p2_mid[1]"]),
        "{}",
        out.tcl
    );
    assert!(out.tcl.contains("eco_p2_mid[0]"), "{}", out.tcl);
    assert!(out.tcl.contains("eco_p2_mid[1]"), "{}", out.tcl);
}

#[test]
fn array2d_lut_dynamic_row_and_bit_selection() {
    let src = "\
input a[2:0], b[2:0], r_sel[1:0], c_sel[1:0];
output row_out[3:0], bit_out, dyn_slice[1:0];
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
            let row0 = (a + b) & 0xF;
            let row1 = (a ^ b) & 0x7;
            let row2 = ((((a >> 1) | (b >> 1)) & 0b11) << 2) | ((a & b) & 0b11);
            let row = match r_sel {
                0 => row0,
                1 => row1,
                2 => row2,
                _ => 0,
            };
            let bit = (row >> c_sel) & 1;
            let slice = (row >> 1) & 0b11;
            vec![row, bit, slice]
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
fn array2d_large_offset_dynamic_index_equivalence() {
    let src = "\
input a[1:0], b[1:0], off[1:0];
output y[1:0];
hi[100][1:0] = a;
hi[101][1:0] = b;
y = hi[off + 99];
";
    check(src, &[("a", 2), ("b", 2), ("off", 2)], &[("y", 2)], |v| {
        let (a, b, off) = (v[0], v[1], v[2]);
        let y = match off {
            1 => a,
            2 => b,
            _ => 0,
        };
        vec![y]
    });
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
    assert!(out.tcl.contains("eco_p3_grid[0][0]"), "{}", out.tcl);
    assert!(out.tcl.contains("eco_p3_grid[0][1]"), "{}", out.tcl);
}

#[test]
fn cli_reports_invalid_number_literal_cleanly_without_crashing() {
    let dir = tempdir().unwrap();
    for (idx, (lit, expected_substr)) in [
        ("4'b15", "invalid binary digit '5'"),
        ("4'd16", "does not fit in 4 bits"),
        ("4'o7", "unsupported radix 'o'"),
        ("0x10", "invalid number literal '0x10'"),
    ]
    .into_iter()
    .enumerate()
    {
        let dsl_path = dir.path().join(format!("bad_lit_{idx}.dsl"));
        std::fs::write(&dsl_path, format!("input a;\noutput y;\ny = {lit};\n")).unwrap();

        let out = Command::new(env!("CARGO_BIN_EXE_opt-cells"))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args([
                dsl_path.to_str().unwrap(),
                "-l",
                "tests/fixtures/libs/basic.toml",
            ])
            .output()
            .expect("run opt-cells");

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{lit}: expected exit code 1, got {:?}\nstderr:\n{stderr}",
            out.status.code()
        );
        assert!(
            stderr.contains(expected_substr),
            "{lit}: expected '{expected_substr}' in stderr:\n{stderr}"
        );
        assert!(
            !stderr.contains("panicked"),
            "{lit}: unexpected panic in stderr:\n{stderr}"
        );
    }
}
