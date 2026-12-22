use crate::{
    MemoryMode, OutputSpec,
    ccname::CCName,
    indent::IndentWriter,
    operators::{ExpressionPrinter, const_literal},
};
use anyhow::{Result, bail};
use itertools::Itertools;
use std::{collections::HashMap, fmt::Display, io::Write, mem::take};
use wasmparser::types::Types;
use wasmparser::{
    ConstExpr, Data, Element, Export, ExternalKind, FuncToValidate, FuncType,
    FuncValidatorAllocations, FunctionBody, Global, GlobalType, MemoryType, Operator,
    OperatorsReader, Parser, Payload, RefType, Table, TableInit, TableType, ValType, ValidPayload,
    Validator, ValidatorResources, WasmFeatures, WasmModuleResources,
};

mod constructor;
mod imports;
mod names;

pub(crate) use imports::check_header_name;
use imports::{ImportModule, Imported};
use names::{LocalNamingMap, NamingMap};

/* STRING CONSTANTS */
// namespace for generated module classes
pub(crate) const NAMESPACE: &str = "w2c";
// namespace for the runtime, nested inside NAMESPACE (i.e. w2c::runtime) (must match wasm-rt.hh)
pub(crate) const RUNTIME_NAMESPACE: &str = "runtime";

pub(crate) const FEATURES: WasmFeatures =
    WasmFeatures::WASM1.union(WasmFeatures::SATURATING_FLOAT_TO_INT);

pub fn wasm2c<U: Write>(
    name: &str,
    wasm: &[u8],
    output: &mut OutputSpec<U>,
    memory_mode: MemoryMode,
    import_headers: &HashMap<&str, &str>,
) -> Result<String> {
    if let OutputSpec::Split { hh_include, .. } = output {
        check_header_name(hh_include)?;
    }
    for header in import_headers.values() {
        check_header_name(header)?;
    }

    let (module, _) = Module::parse(wasm, memory_mode)?;
    print_header_includes(output.header(), memory_mode)?;
    module.print_import_includes(import_headers, output.header())?;
    print_type_aliases(output.header())?;

    if let OutputSpec::Split { hh_include, cc, .. } = output {
        writeln!(cc, "#include \"{hh_include}\"")?;
    }

    module.print(name, output)
}

pub(crate) fn print_header_includes(out: &mut impl Write, memory_mode: MemoryMode) -> Result<()> {
    writeln!(out, "#pragma once")?;
    writeln!(out)?;

    let header_includes = ["bit", "cmath", "cstdint", "tuple"];
    for inc in header_includes {
        writeln!(out, "#include <{}>", inc)?;
    }
    writeln!(out)?;

    writeln!(out, "#include \"{}\"", memory_mode.runtime_header())?;
    Ok(())
}

pub(crate) fn print_source_includes(out: &mut impl Write) -> Result<()> {
    let source_includes = [""; 0]; // no source includes yet
    for inc in source_includes {
        writeln!(out, "#include <{}>", inc)?;
    }
    writeln!(out)?;
    Ok(())
}

pub(crate) fn print_type_aliases(out: &mut impl Write) -> Result<()> {
    let aliases = [
        (ValType::I32, "uint32_t"),
        (ValType::I64, "uint64_t"),
        (ValType::F32, "float"),
        (ValType::F64, "double"),
    ];

    for (name, ty) in aliases {
        writeln!(out, "using {name} = {ty};")?;
    }
    writeln!(out)?;
    Ok(())
}

pub struct Module<'a> {
    func_names: NamingMap<'a>,
    global_names: NamingMap<'a>,
    memory_names: NamingMap<'a>,
    local_names: LocalNamingMap<'a>,
    table_names: NamingMap<'a>,

    funcs: Vec<Func<'a>>,
    globals: Vec<Global<'a>>,
    memories: Vec<MemoryType>,
    tables: Vec<Table<'a>>,
    data: Vec<Data<'a>>,
    elements: Vec<Element<'a>>,
    exports: Vec<Export<'a>>,
    start_function: Option<u32>,

    types: Vec<FuncType>,
    pub import_modules: Vec<ImportModule<'a>>,
    func_imports: Vec<Imported<'a, u32>>,
    global_imports: Vec<Imported<'a, GlobalType>>,
    memory_imports: Vec<Imported<'a, MemoryType>>,
    table_imports: Vec<Imported<'a, TableType>>,

    memory_mode: MemoryMode,
}

struct Func<'a> {
    func: FuncToValidate<ValidatorResources>,
    body: FunctionBody<'a>,
}

impl<'a> Module<'a> {
    // collect module sections and types needed to check imports
    pub fn parse(wasm: &'a [u8], memory_mode: MemoryMode) -> Result<(Self, Types)> {
        let mut validator = Validator::new_with_features(FEATURES);
        let mut module = Module {
            func_names: NamingMap::default(),
            global_names: NamingMap::default(),
            memory_names: NamingMap::default(),
            local_names: LocalNamingMap::default(),
            table_names: NamingMap::default(),

            funcs: Vec::new(),
            globals: Vec::new(),
            memories: Vec::new(),
            tables: Vec::new(),
            data: Vec::new(),
            elements: Vec::new(),
            exports: Vec::new(),
            start_function: None,
            types: Vec::new(),
            import_modules: Vec::new(),
            func_imports: Vec::new(),
            global_imports: Vec::new(),
            memory_imports: Vec::new(),
            table_imports: Vec::new(),
            memory_mode,
        };

        let mut parser = Parser::new(0);
        parser.set_features(FEATURES);
        for payload in parser.parse_all(wasm) {
            let payload = payload?;
            // function bodies are validated during translation
            match validator.payload(&payload)? {
                ValidPayload::Func(func, body) => {
                    module.funcs.push(Func { func, body });
                    continue;
                }
                ValidPayload::Ok => {}
                ValidPayload::Parser(_) => unimplemented!("component model"),
                ValidPayload::End(types) => return Ok((module, types)),
            }
            match payload {
                Payload::TypeSection(reader) => {
                    module.types = reader
                        .into_iter_err_on_gc_types()
                        .collect::<Result<_, _>>()?
                }
                Payload::GlobalSection(reader) => {
                    module.globals = reader.into_iter().collect::<Result<_, _>>()?
                }
                Payload::MemorySection(reader) => {
                    module.memories = reader.into_iter().collect::<Result<_, _>>()?
                }
                Payload::TableSection(reader) => {
                    module.tables = reader.into_iter().collect::<Result<_, _>>()?
                }
                Payload::DataSection(reader) => {
                    module.data = reader.into_iter().collect::<Result<_, _>>()?
                }
                Payload::ElementSection(reader) => {
                    module.elements = reader.into_iter().collect::<Result<_, _>>()?
                }
                Payload::ExportSection(reader) => {
                    module.exports = reader.into_iter().collect::<Result<_, _>>()?
                }
                Payload::StartSection { func, .. } => module.start_function = Some(func),
                Payload::ImportSection(reader) => module.read_imports(reader)?,
                Payload::CustomSection(reader) => module.read_custom(reader)?,
                _ => {}
            }
        }
        bail!("missing end of module")
    }

    pub fn print(self, name: &str, output: &mut OutputSpec<impl Write>) -> Result<String> {
        let class_name = CCName::Class(name).to_string();
        // PRINT class declarations (header)
        self.print_declaration(&class_name, &mut IndentWriter::new(output.header()))?;
        // PRINT function definitions (body)
        print_source_includes(output.body())?;
        self.into_function_definitions(&class_name, &mut IndentWriter::new(output.body()))?;
        Ok(format!("{NAMESPACE}::{class_name}"))
    }

    fn num_func_imports(&self) -> u32 {
        self.func_imports.len() as u32
    }

    fn func_type(&self, index: u32) -> &FuncType {
        match self.func_imports.get(index as usize) {
            Some(import) => &self.types[import.ty as usize],
            None => self.funcs[(index - self.num_func_imports()) as usize].ty(),
        }
    }

    fn global_type(&self, index: u32) -> GlobalType {
        match self.global_imports.get(index as usize) {
            Some(import) => import.ty,
            None => self.globals[index as usize - self.global_imports.len()].ty,
        }
    }

    fn print_declaration(
        &self,
        class_name: &str,
        output: &mut IndentWriter<impl Write>,
    ) -> Result<()> {
        writeln!(output, "namespace {NAMESPACE} {{")?;
        writeln!(output, "class {class_name} {{")?;
        output.indent();

        // declare module references first since other initializers can use them
        for module in &self.import_modules {
            writeln!(output, "{}& {};", module.class, CCName::Import(module.name))?;
        }

        // imported globals
        for (index, import) in (0..).zip(&self.global_imports) {
            let name = self.global_name(index);
            let ty = import.ty.content_type;
            let reference = if import.ty.mutable { "&" } else { "" };
            writeln!(output, "{ty}{reference} {name} = {import}();")?;
        }

        // imported memories
        for (index, import) in (0..).zip(&self.memory_imports) {
            let name = self.memory_name(index);
            let memory_type = self.memory_mode.memory_type();
            writeln!(
                output,
                "{RUNTIME_NAMESPACE}::{memory_type}& {name} = {import}();"
            )?;
        }

        // imported tables
        for (index, import) in (0..).zip(&self.table_imports) {
            let name = self.table_name(index);
            writeln!(output, "{RUNTIME_NAMESPACE}::table& {name} = {import}();")?;
        }

        // private globals
        for (index, g) in (self.global_imports.len() as u32..).zip(&self.globals) {
            self.print_global(index, g, output)?;
        }

        // private memories
        for (index, memory) in (self.memory_imports.len() as u32..).zip(&self.memories) {
            self.print_memory(index, memory, output)?;
        }

        // private tables
        for (index, table) in (self.table_imports.len() as u32..).zip(&self.tables) {
            self.print_table(index, table, output)?;
        }

        // imported functions use forwarding methods so calls and table entries can use same function name
        for (index, import) in (0..).zip(&self.func_imports) {
            let ty = self.func_type(index);
            self.print_signature(index, ty, self.func_name(index), output)?;
            let args = (0..ty.params().len() as u32).map(|i| self.local_name(index, i));
            writeln!(output, " {{ return {import}({}); }}", args.format(", "))?;
        }

        // private functions signatures
        for (index, f) in (self.num_func_imports()..).zip(&self.funcs) {
            self.print_signature(index, f.ty(), self.func_name(index), output)?;
            writeln!(output, ";")?;
        }

        output.dedent();
        writeln!(output, "\npublic:")?;
        output.indent();

        // bind imports, initialize active segments, and call start function
        if self.needs_constructor() {
            // don't implicitly construct module from one of its imports
            let explicit = if self.import_modules.is_empty() {
                ""
            } else {
                "explicit "
            };
            writeln!(
                output,
                "{explicit}{class_name}({});",
                self.constructor_params()
            )?;
        }

        // exports
        for Export { name, kind, index } in &self.exports {
            let name = &CCName::Export(name);
            match kind {
                ExternalKind::Func => {
                    let ty = self.func_type(*index);
                    self.print_signature(*index, ty, name, output)?;
                    let func_name = self.func_name(*index);
                    let params = (0..ty.params().len() as u32).map(|i| self.local_name(*index, i));

                    if self.memory_mode == MemoryMode::Bounds {
                        writeln!(
                            output,
                            " {{ return {func_name}({}); }}",
                            params.format(", ")
                        )?;
                    } else {
                        // guard page faults can throw C++ exceptions not visible to the compiler so call exports through wrap_export
                        write!(
                            output,
                            " {{ return {RUNTIME_NAMESPACE}::wrap_export(this, &{class_name}::{func_name}"
                        )?;
                        for param in params {
                            write!(output, ", {param}")?;
                        }
                        writeln!(output, "); }}")?;
                    }
                }
                ExternalKind::Global => {
                    // exported as getter
                    let ty = self.global_type(*index);
                    let content_type = ty.content_type;
                    let global_name = self.global_name(*index);
                    if ty.mutable {
                        writeln!(
                            output,
                            "{content_type}& {name}() {{ return {global_name}; }}"
                        )?;
                    } else {
                        writeln!(
                            output,
                            "{content_type} {name}() const {{ return {global_name}; }}"
                        )?;
                    }
                }
                ExternalKind::Memory => {
                    // exported as a reference to the memory
                    let memory_name = self.memory_name(*index);
                    let memory_type = self.memory_mode.memory_type();
                    writeln!(
                        output,
                        "{RUNTIME_NAMESPACE}::{memory_type}& {name}() {{ return {memory_name}; }}"
                    )?;
                }
                ExternalKind::Table => {
                    let table_name = self.table_name(*index);
                    writeln!(
                        output,
                        "{RUNTIME_NAMESPACE}::table& {name}() {{ return {table_name}; }}"
                    )?;
                }

                _ => bail!("unimplemented export kind: {kind:?}"),
            }
        }

        output.dedent();
        writeln!(output, "}};")?; // class
        writeln!(output, "}}")?; // namespace
        Ok(())
    }

    fn into_function_definitions(
        mut self,
        class_name: &str,
        output: &mut IndentWriter<impl Write>,
    ) -> Result<()> {
        writeln!(output, "namespace {NAMESPACE} {{\n")?;

        if self.needs_constructor() {
            self.print_constructor(class_name, output)?;
            writeln!(output)?;
        }

        let mut allocs = FuncValidatorAllocations::default();
        for (index, f) in (self.num_func_imports()..).zip(take(&mut self.funcs)) {
            let name = self.func_name(index);
            self.print_signature(index, f.ty(), format_args!("{class_name}::{name}"), output)?;
            writeln!(output, " {{")?;
            output.indent();
            allocs = self.print_body(f, take(&mut allocs), output)?;
            output.dedent();
            writeln!(output, "}}\n")?;
        }

        writeln!(output, "}}")?; // namespace
        Ok(())
    }

    fn print_global(&self, index: u32, global: &Global<'_>, output: &mut impl Write) -> Result<()> {
        let name = self.global_name(index);
        let value = self.const_expr(&global.init_expr)?;
        let ty = global.ty.content_type;
        writeln!(output, "{ty} {name} = {value};")?;
        Ok(())
    }

    fn print_memory(&self, index: u32, memory: &MemoryType, output: &mut impl Write) -> Result<()> {
        check_memory_type(memory)?;
        let name = self.memory_name(index);
        let max_pages = memory.maximum.unwrap_or(65536); // default to 4 GiB limit
        let memory_type = self.memory_mode.memory_type();
        writeln!(
            output,
            "{RUNTIME_NAMESPACE}::{memory_type} {name}{{{}, {max_pages}}};",
            memory.initial
        )?;
        Ok(())
    }

    fn print_signature(
        &self,
        index: u32,
        ty: &FuncType,
        name: impl Display,
        output: &mut impl Write,
    ) -> Result<()> {
        print_result_type(ty, output)?;
        // function name
        write!(output, " {name}(")?;

        // params
        write!(
            output,
            "{}",
            ty.params()
                .iter()
                .enumerate()
                .format_with(", ", |(i, pty), fmt| {
                    fmt(&format_args!("{pty} {}", self.local_name(index, i as u32)))
                })
        )?;
        write!(output, ")")?;
        Ok(())
    }

    fn print_body(
        &self,
        f: Func,
        allocs: FuncValidatorAllocations,
        output: &mut IndentWriter<impl Write>,
    ) -> Result<FuncValidatorAllocations> {
        let Func { func, body } = f;
        let mut reader = body.get_binary_reader();
        let mut f = func.into_validator(allocs);

        let num_params = f.len_locals();
        f.read_locals(&mut reader)?;

        writeln!(
            output,
            "{RUNTIME_NAMESPACE}::stack_frame frame({});",
            f.len_locals()
        )?;

        // {} initializations to 0 (i32, i64) and 0.0 (f32, f64) (wasm defaults)
        // TODO: maybe relying on c++ defaults is a bit hacky, and a separate map
        // should hardcode wasm defaults

        // num_params to total locals = non-param locals
        for i in num_params..f.len_locals() {
            let ty = f.get_local_type(i).unwrap();
            writeln!(output, "{ty} {}{{}};", self.local_name(f.index(), i))?;
        }

        let mut printer = ExpressionPrinter::new(self, f.index(), output);
        let mut reader = OperatorsReader::new(reader);
        while !reader.eof() {
            let (op, offset) = reader.read_with_offset()?;
            printer.op(&mut f, &op, offset)?;
        }
        reader.finish()?;
        printer.finish()?;
        Ok(f.into_allocations())
    }

    fn print_table(&self, index: u32, table: &Table<'_>, output: &mut impl Write) -> Result<()> {
        let ty = &table.ty;
        check_table_type(ty)?;
        if let TableInit::Expr(_) = table.init {
            bail!("unimplemented: initialize table expression");
        }
        let name = self.table_name(index);
        writeln!(
            output,
            "{RUNTIME_NAMESPACE}::table {name}{{{}}};",
            ty.initial
        )?;
        Ok(())
    }

    // evaluates a constant expression to a C++ literal or global reference
    fn const_expr(&self, expr: &ConstExpr<'_>) -> Result<String> {
        let mut reader = expr.get_operators_reader();
        let value = match reader.read()? {
            Operator::GlobalGet { global_index } => self.global_name(global_index).to_string(),
            op => const_literal(&op)?,
        };
        if !reader.is_end_then_eof() {
            bail!("unimplemented: extended constant expressions");
        }
        Ok(value)
    }
}

fn check_memory_type(memory: &MemoryType) -> Result<()> {
    if memory.memory64 || memory.shared || memory.page_size_log2.is_some() {
        bail!("unimplemented: memory type {memory:?}");
    }
    Ok(())
}

fn check_table_type(table: &TableType) -> Result<()> {
    if table.element_type != RefType::FUNCREF || table.table64 || table.shared {
        bail!("unimplemented: table type {table:?}");
    }
    Ok(())
}

fn print_result_type(ty: &FuncType, output: &mut impl Write) -> Result<()> {
    match ty.results() {
        [] => write!(output, "void")?,
        [vty] => write!(output, "{}", vty)?,
        vtys => write!(output, "std::tuple<{}>", vtys.iter().format(", "))?,
    }
    Ok(())
}

impl<'a> Func<'a> {
    fn ty(&self) -> &FuncType {
        self.func
            .resources
            .sub_type_at(self.func.ty)
            .unwrap()
            .unwrap_func()
    }
}
