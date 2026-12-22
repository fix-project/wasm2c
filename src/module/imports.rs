use super::{Module, RUNTIME_NAMESPACE, check_memory_type, check_table_type};
use crate::ccname::{CCName, WasmName};
use crate::indent::IndentWriter;
use anyhow::{Result, bail, ensure};
use itertools::Itertools;
use std::{
    collections::{HashMap, HashSet},
    fmt::{Display, Write as _},
    io::Write,
};
use wasmparser::{Import, ImportSectionReader, TypeRef};

pub struct ImportModule<'a> {
    pub name: WasmName<'a>,
    pub class: String,
}

impl ImportModule<'_> {
    fn default_header(&self) -> String {
        let mut header = String::new();
        for byte in self.name.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.') {
                header.push(byte as char);
            } else {
                write!(header, "%{byte:02X}").unwrap();
            }
        }
        header.push_str(".hh");
        header
    }
}

pub(super) struct Imported<'a, T> {
    module: &'a str,
    field: &'a str,
    pub(super) ty: T,
}

impl<T> Display for Imported<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}.{}",
            CCName::Import(self.module),
            CCName::Export(self.field)
        )
    }
}

pub(crate) fn check_header_name(header: &str) -> Result<()> {
    ensure!(
        !header.is_empty()
            && !header.ends_with('/')
            && !header.contains("//")
            && header.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'%' | b' ' | b'/')
            }),
        "invalid header name {header:?}"
    );
    Ok(())
}

impl<'a> Module<'a> {
    pub(super) fn read_imports(&mut self, reader: ImportSectionReader<'a>) -> Result<()> {
        let mut seen = HashSet::new();
        for import in reader.into_imports() {
            let Import {
                module,
                name: field,
                ty,
            } = import?;
            // only deduplicate modules passed to constructor
            // repeated imports of the same field still get separate wasm indices
            if seen.insert(module) {
                self.import_modules.push(ImportModule {
                    name: module,
                    class: CCName::Class(module).to_string(),
                });
            }
            match ty {
                TypeRef::Func(ty) => self.func_imports.push(Imported { module, field, ty }),
                TypeRef::Global(ty) => self.global_imports.push(Imported { module, field, ty }),
                TypeRef::Memory(ty) => {
                    check_memory_type(&ty)?;
                    self.memory_imports.push(Imported { module, field, ty });
                }
                TypeRef::Table(ty) => {
                    check_table_type(&ty)?;
                    self.table_imports.push(Imported { module, field, ty });
                }
                _ => bail!("unimplemented import kind: {ty:?}"),
            }
        }
        Ok(())
    }

    // one include per imported module unless overridden with --import-header
    pub(super) fn print_import_includes(
        &self,
        import_headers: &HashMap<&str, &str>,
        output: &mut impl Write,
    ) -> Result<()> {
        let headers =
            self.import_modules
                .iter()
                .map(|import| match import_headers.get(import.name) {
                    Some(header) => header.to_string(),
                    None => import.default_header(),
                });
        for header in headers.unique() {
            writeln!(output, "#include \"{header}\"")?;
        }
        Ok(())
    }

    // check current sizes since imported memories may have grown
    pub(super) fn print_import_checks(&self, output: &mut IndentWriter<impl Write>) -> Result<()> {
        let memories = (0..).zip(&self.memory_imports).map(|(index, import)| {
            let name = self.memory_name(index);
            (format!("{name}.pages()"), import.ty.initial)
        });
        let tables = (0..).zip(&self.table_imports).map(|(index, import)| {
            let name = self.table_name(index);
            (format!("{name}.size()"), import.ty.initial)
        });
        let conditions = memories
            .chain(tables)
            .filter(|(_, minimum)| *minimum > 0)
            .map(|(size, minimum)| format!("{size} < {minimum}"))
            .join(" || ");
        if conditions.is_empty() {
            return Ok(());
        }
        writeln!(output, "if ({conditions}) {{")?;
        output.indent();
        writeln!(
            output,
            "{RUNTIME_NAMESPACE}::trap(\"incompatible import type\");"
        )?;
        output.dedent();
        writeln!(output, "}}")?;
        Ok(())
    }
}
