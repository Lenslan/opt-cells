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

fn read_input(arg: &str) -> std::io::Result<(String, String)> {
    if arg == "-" {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        Ok((buf, "<stdin>".to_string()))
    } else {
        let text = std::fs::read_to_string(arg)?;
        Ok((text, arg.to_string()))
    }
}
