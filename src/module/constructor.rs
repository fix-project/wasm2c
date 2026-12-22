use super::{Module, RUNTIME_NAMESPACE, print_result_type};
use crate::{MemoryMode, ccname::CCName, indent::IndentWriter};
use anyhow::{Result, bail};
use itertools::Itertools;
use std::io::Write;
use wasmparser::{Data, DataKind, Element, ElementItems, ElementKind, SectionLimited};

impl<'a> Module<'a> {
    pub(super) fn needs_constructor(&self) -> bool {
        !self.import_modules.is_empty()
            || !self.data.is_empty()
            || !self.elements.is_empty()
            || self.start_function.is_some()
    }

    pub(super) fn constructor_params(&self) -> String {
        self.import_modules
            .iter()
            .enumerate()
            .map(|(i, module)| format!("{}& arg{i}", module.class))
            .join(", ")
    }

    // copies segments into memories/tables in order
    pub(super) fn print_constructor(
        &self,
        class_name: &str,
        output: &mut IndentWriter<impl Write>,
    ) -> Result<()> {
        write!(
            output,
            "{class_name}::{class_name}({})",
            self.constructor_params()
        )?;

        // imported module references in initializer list
        if !self.import_modules.is_empty() {
            let inits = self
                .import_modules
                .iter()
                .enumerate()
                .map(|(i, module)| format!("{}(arg{i})", CCName::Import(module.name)));
            write!(output, " : {}", inits.format(", "))?;
        }
        writeln!(output, " {{")?;
        output.indent();
        self.print_import_checks(output)?;

        // segments that don't fit must leave imported memories/tables unchanged in wasm 1.0
        if !self.memory_imports.is_empty() || !self.table_imports.is_empty() {
            self.print_segment_checks(output)?;
        }
        self.print_elements(class_name, output)?;
        self.print_data(output)?;

        if let Some(start_function) = self.start_function {
            let name = self.func_name(start_function);
            if self.memory_mode == MemoryMode::Bounds {
                writeln!(output, "{name}();")?;
            } else {
                writeln!(
                    output,
                    "{RUNTIME_NAMESPACE}::wrap_export(this, &{class_name}::{name});"
                )?;
            }
        }
        output.dedent();
        writeln!(output, "}}")?;
        Ok(())
    }

    // wasm 1.0 requires checking all segments before modifying imported memories or tables
    // TODO: remove this pass when updating to wasm 2.0
    fn print_segment_checks(&self, output: &mut impl Write) -> Result<()> {
        for segment in &self.elements {
            let (table, offset, indices) = self.active_element(segment)?;
            writeln!(output, "{table}.check_init({offset}, {});", indices.count())?;
        }
        for segment in &self.data {
            let (memory, offset) = self.active_data(segment)?;
            writeln!(
                output,
                "{memory}.check_init({offset}, {});",
                segment.data.len()
            )?;
        }
        Ok(())
    }

    fn print_elements(
        &self,
        class_name: &str,
        output: &mut IndentWriter<impl Write>,
    ) -> Result<()> {
        for (i, segment) in self.elements.iter().enumerate() {
            let (table, offset, indices) = self.active_element(segment)?;

            // check valid offset for empty segment
            if indices.count() == 0 {
                writeln!(output, "{table}.init({offset}, this, {{}});")?;
                continue;
            }

            writeln!(
                output,
                "static const {RUNTIME_NAMESPACE}::function {}[] = {{",
                CCName::Elem(i)
            )?;
            output.indent();
            for index in indices {
                let index = index?;
                let ty = self.func_type(index);
                let name = self.func_name(index);
                let params = ty.params().iter().format(", ");
                write!(output, "{{&{RUNTIME_NAMESPACE}::signature<")?;
                print_result_type(ty, output)?;
                // store thunk pointers as void (*)() and cast back in call_indirect
                writeln!(
                    output,
                    "({params})>, reinterpret_cast<void(*)()>(&{RUNTIME_NAMESPACE}::thunk<&{class_name}::{name}>::call)}},"
                )?;
            }
            output.dedent();
            writeln!(output, "}};")?;
            writeln!(output, "{table}.init({offset}, this, {});", CCName::Elem(i))?;
        }
        Ok(())
    }

    fn print_data(&self, output: &mut IndentWriter<impl Write>) -> Result<()> {
        for (i, segment) in self.data.iter().enumerate() {
            let (memory, offset) = self.active_data(segment)?;

            // check valid offset for empty segment
            if segment.data.is_empty() {
                writeln!(output, "{memory}.init({offset}, {{}});")?;
                continue;
            }
            writeln!(
                output,
                "static constexpr uint8_t {}[] = {{",
                CCName::Data(i)
            )?;
            output.indent();
            for line in segment.data.chunks(16) {
                writeln!(
                    output,
                    "{},",
                    line.iter()
                        .format_with(", ", |b, f| f(&format_args!("{b:#04x}")))
                )?;
            }
            output.dedent();
            writeln!(output, "}};")?;
            writeln!(output, "{memory}.init({offset}, {});", CCName::Data(i))?;
        }
        Ok(())
    }

    // table name, offset and function indices of active element segment
    fn active_element(
        &self,
        segment: &Element<'a>,
    ) -> Result<(CCName<'a>, String, SectionLimited<'a, u32>)> {
        let ElementKind::Active {
            table_index,
            offset_expr,
        } = &segment.kind
        else {
            bail!("unimplemented: other element segments");
        };
        let ElementItems::Functions(indices) = &segment.items else {
            bail!("unimplemented: element segment expressions");
        };
        let table = self.table_name(table_index.unwrap_or(0));
        Ok((table, self.const_expr(offset_expr)?, indices.clone()))
    }

    // memory name and offset of active data segment
    fn active_data(&self, segment: &Data<'a>) -> Result<(CCName<'a>, String)> {
        let DataKind::Active {
            memory_index,
            offset_expr,
        } = &segment.kind
        else {
            bail!("unimplemented: passive data segments");
        };
        Ok((
            self.memory_name(*memory_index),
            self.const_expr(offset_expr)?,
        ))
    }
}
