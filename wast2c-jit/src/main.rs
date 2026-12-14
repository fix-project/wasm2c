mod jit;

use crate::jit::{init, run};
use anyhow::{Result, ensure};
use clap::Parser;
use clio::ClioPath;
use rayon::prelude::*;
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;
use wasm2c::{MemoryMode, OutputSpec, print_includes, wast2c};

#[derive(Parser)]
struct Args {
    /// One or more wast files, or directories containing wast files (will not descend directories)
    #[arg(required = true, value_parser = clap::value_parser!(ClioPath).exists())]
    paths: Vec<ClioPath>,

    #[arg(long, value_enum)]
    memory_mode: MemoryMode,
}

fn main() -> Result<()> {
    let args = Args::parse();

    // Collect all scripts
    let mut files: Vec<PathBuf> = Vec::new();
    for path in &args.paths {
        for entry in WalkDir::new(path.as_os_str()).max_depth(1) {
            let entry = entry?;
            if entry.file_type().is_file() {
                if matches!(
                    entry.path().extension().and_then(OsStr::to_str),
                    Some("wat") | Some("wast")
                ) {
                    files.push(entry.into_path());
                } else {
                    eprintln!("Skipping {}...", entry.path().display());
                }
            }
        }
    }

    files.sort();
    files.dedup();
    ensure!(!files.is_empty(), "no .wat or .wast files found");

    let mut useful_includes = Vec::new();
    print_includes(&mut useful_includes, args.memory_mode)?;
    init(&useful_includes)?;

    // 8 MiB stack per thread
    rayon::ThreadPoolBuilder::new()
        .stack_size(8 * 1024 * 1024)
        .build_global()?;

    // Collect results in sorted order
    let reports: Vec<Result<String>> = files
        .par_iter()
        .map(|file| run_script(file, args.memory_mode))
        .collect();
    for report in reports {
        println!("{}", report?);
    }
    Ok(())
}

// Converts one .wast file to C++, JIT-compiles and runs it, and returns summary
fn run_script(file: &Path, memory_mode: MemoryMode) -> Result<String> {
    let script = fs::read_to_string(file)?;
    let mut header = Vec::new();
    let mut body = Vec::new();

    let mut output = OutputSpec::Split {
        hh_include: String::from("input.hh"), // must match kHeaderPath in jit.cc
        hh: &mut header,
        cc: &mut body,
    };

    let name = file.file_name().unwrap_or_default().to_string_lossy();

    let allow_confusing_unicode = name == "names.wast"; // spec test with a lot of confusing Unicode

    match wast2c(&script, &mut output, allow_confusing_unicode, memory_mode) {
        Ok(num_directives) => {
            header.push(0); // NUL-terminate for clang
            body.push(0);
            let num_successes = run(&header, &body);
            match num_successes {
                Ok(n) => Ok(format!("{name}: {n}/{num_directives} tests passed.")),
                Err(e) => Ok(format!("{name} error: {e}.")),
            }
        }
        Err(e) => Ok(format!("{name} error: {e}.")),
    }
}
