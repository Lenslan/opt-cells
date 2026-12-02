pub mod aig;
pub mod cli;
pub mod error;
pub mod frontend;
pub mod mapper;
pub mod match_npn;
pub mod report;

use std::collections::HashMap;

use crate::error::OptCellsError;

pub struct RunInputs {
    pub input_path: String,
    pub input_text: String,
    pub library_path: String,
    /// Optional tag for this run: created cells and nets are named `eco_<prefix>_*`
    /// instead of `eco_*`.
    pub prefix: Option<String>,
}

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
