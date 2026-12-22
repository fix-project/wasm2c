use anyhow::{Result, anyhow, ensure};
use clap::{CommandFactory, FromArgMatches, Parser};
use clio::Output;
use std::{collections::HashMap, ffi::OsStr, io::BufWriter, path::PathBuf};
use wasm_tools::InputArg;
use wasm2c::{MemoryMode, OutputSpec, wasm2c};

#[derive(Parser)]
struct Args {
    #[clap(flatten)]
    src: InputArg,

    #[arg(num_args = 0..=2)]
    dest_files: Vec<Output>,

    #[arg(long, value_enum)]
    memory_mode: MemoryMode,

    #[arg(short, long)]
    name: Option<String>,

    #[arg(
        long = "import-header",
        value_name = "MODULE=HEADER",
        num_args = 1..,
        help = "Override MODULE.hh for one or more imports. Place this option after the filenames"
    )]
    import_headers: Vec<String>,
}

fn main() -> Result<()> {
    let matches = Args::command().get_matches();
    let args = Args::from_arg_matches(&matches)?;

    let mut output = match args.dest_files.as_slice() {
        [] => OutputSpec::Unified(BufWriter::new(Output::std())),
        [out] => OutputSpec::Unified(BufWriter::new(out.to_owned())),
        [hh, cc] => OutputSpec::Split {
            hh_include: hh
                .path()
                .file_name()
                .and_then(OsStr::to_str)
                .ok_or(anyhow!("invalid filename: {}", hh.path()))?
                .to_string(),
            hh: BufWriter::new(hh.to_owned()),
            cc: BufWriter::new(cc.to_owned()),
        },
        _ => unimplemented!("unexpected argument count from clap"),
    };

    let name = args.name.as_deref().unwrap_or_else(|| {
        match matches
            .get_one("input")
            .and_then(|x: &PathBuf| x.file_stem().and_then(OsStr::to_str))
        {
            None => "module",
            Some("-") => "stdin",
            Some(x) => x,
        }
    });

    let mut import_headers = HashMap::new();
    for mapping in &args.import_headers {
        let (module, header) = mapping
            .rsplit_once('=')
            .ok_or_else(|| anyhow!("expected --import-header MODULE=HEADER, got {mapping}"))?;
        ensure!(
            import_headers.insert(module, header).is_none(),
            "duplicate --import-header for {module:?}"
        );
    }

    wasm2c(
        name,
        &args.src.get_binary_wasm(None)?,
        &mut output,
        args.memory_mode,
        &import_headers,
    )?;
    output.flush()?;
    Ok(())
}
