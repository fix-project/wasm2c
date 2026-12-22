mod ccname;
mod indent;
mod module;
mod operators;
mod script;

pub use module::wasm2c;
pub use script::wast2c;

use anyhow::Result;
use std::io::{self, Write};

pub enum OutputSpec<T: Write> {
    Unified(T),
    Split { hh_include: String, hh: T, cc: T },
}

impl<T: Write> OutputSpec<T> {
    pub fn header(&mut self) -> &mut T {
        match self {
            OutputSpec::Unified(hh) | OutputSpec::Split { hh, .. } => hh,
        }
    }

    pub fn body(&mut self) -> &mut T {
        match self {
            OutputSpec::Unified(cc) | OutputSpec::Split { cc, .. } => cc,
        }
    }

    pub fn flush(&mut self) -> io::Result<()> {
        if let Self::Split { hh, .. } = self {
            hh.flush()?;
        }
        self.body().flush()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum MemoryMode {
    /// Software bounds checks
    Bounds,
    /// Guard pages without strict ordering for memory access operations
    Guard,
    /// Guard pages with strict memory access ordering for full spec compliance
    StrictGuard,
}

impl MemoryMode {
    pub(crate) fn memory_type(self) -> &'static str {
        // these must match class names in wasm-rt files
        match self {
            MemoryMode::Bounds => "bounds_checked_memory",
            MemoryMode::Guard => "guarded_memory",
            MemoryMode::StrictGuard => "strict_guarded_memory",
        }
    }

    // must match files in src/runtime/
    pub(crate) fn runtime_header(self) -> &'static str {
        match self {
            MemoryMode::Bounds => "wasm-rt.hh",
            MemoryMode::Guard | MemoryMode::StrictGuard => "wasm-rt-guard.hh",
        }
    }
}

pub fn print_includes(out: &mut impl Write, memory_mode: MemoryMode) -> Result<()> {
    module::print_header_includes(out, memory_mode)?;
    module::print_source_includes(out)?;
    script::print_includes(out)?;
    Ok(())
}
