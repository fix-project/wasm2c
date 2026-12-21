use crate::{
    MemoryMode, OutputSpec,
    indent::IndentWriter,
    mangle::{SafeCCName, WasmName, mangle},
    operators::{ExpressionPrinter, const_literal},
};
use anyhow::{Result, bail};
use itertools::Itertools;
use std::{collections::HashMap, fmt::Display, io::Write, mem::take};
use wasmparser::{
    ConstExpr, CustomSectionReader, Data, DataKind, Element, ElementItems, ElementKind, Export,
    ExternalKind, FuncToValidate, FuncType, FuncValidatorAllocations, FunctionBody, Global, Import,
    Imports, IndirectNameMap, KnownCustom, MemoryType, Name, NameMap, Naming, Parser, Payload,
    RefType, SectionLimited, Table, TableInit, TypeRef, ValType, ValidPayload, Validator,
    ValidatorResources, WasmModuleResources,
};

/* STRING CONSTANTS */
// namespace for generated module classes
pub(crate) const NAMESPACE: &str = "w2c";
// namespace for the runtime, nested inside NAMESPACE (i.e. w2c::runtime) (must match wasm-rt.hh)
pub(crate) const RUNTIME_NAMESPACE: &str = "runtime";

pub fn wasm2c<U: Write>(
    name: &str,
    wasm: &[u8],
    output: &mut OutputSpec<U>,
    memory_mode: MemoryMode,
) -> Result<String> {
    print_header_includes(output.header(), memory_mode)?;
    print_typedefs(output.header())?;

    if let OutputSpec::Split { hh_include, cc, .. } = output {
        writeln!(cc, "#include \"{hh_include}\"")?;
    }

    let class_name = mangle(name).to_string();

    let module = Module::new(wasm, memory_mode)?;

    // PRINT class declarations (header)
    module.print_declaration(&class_name, &mut IndentWriter::new(output.header()))?;

    // PRINT function definitions (body)
    print_source_includes(output.body())?;
    module.into_function_definitions(&class_name, &mut IndentWriter::new(output.body()))?;

    Ok(format!("{NAMESPACE}::{class_name}"))
}

pub(crate) fn print_header_includes(out: &mut impl Write, memory_mode: MemoryMode) -> Result<()> {
    writeln!(out, "#pragma once")?;
    writeln!(out)?;

    let header_includes = ["cstdint", "tuple", "bit", "cmath"];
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

fn print_typedefs(out: &mut impl Write) -> Result<()> {
    let typedefs = [
        ("uint32_t", &ValType::I32),
        ("uint64_t", &ValType::I64),
        ("float", &ValType::F32),
        ("double", &ValType::F64),
    ];

    for td in typedefs {
        writeln!(out, "typedef {} {};", td.0, td.1)?;
    }
    writeln!(out)?;
    Ok(())
}

// TODO: name collisions (need gensym, currently issue #23)
// TODO: handle valid names in wat / wasm but invalid in c++ (need mangling, currently issue #22)

// stolen from wasmprinter
pub struct NamingMap<'n> {
    names: HashMap<u32, WasmName<'n>>,
    prefix: &'static str,
}

impl<'n> NamingMap<'n> {
    fn new(prefix: &'static str) -> Self {
        Self {
            names: Default::default(),
            prefix,
        }
    }

    pub fn safe_cc_name(&self, key: u32) -> SafeCCName {
        match self.names.get(&key) {
            Some(name) => mangle(name),
            None => mangle(&format!("{}{key}", self.prefix)),
        }
    }

    fn read(&mut self, map: NameMap<'n>) -> Result<()> {
        for naming in map {
            let Naming { index, name } = naming?;
            self.names.insert(index, name);
        }
        Ok(())
    }
}

// special namimg map for locals keyed by (fn index, local index)
pub struct LocalNamingMap<'n> {
    names: HashMap<u32, NamingMap<'n>>,
    prefix: &'static str,
}

impl<'n> LocalNamingMap<'n> {
    fn new(prefix: &'static str) -> Self {
        Self {
            names: Default::default(),
            prefix,
        }
    }

    pub fn safe_cc_name(&self, func: u32, local: u32) -> SafeCCName {
        match self.names.get(&func) {
            Some(func_names) => func_names.safe_cc_name(local),
            None => mangle(&format!("{}{local}", self.prefix)),
        }
    }

    fn read(&mut self, map: IndirectNameMap<'n>) -> Result<()> {
        for func in map {
            let func = func?;
            let mut func_names = NamingMap::new(self.prefix);
            func_names.read(func.names)?;
            self.names.insert(func.index, func_names);
        }
        Ok(())
    }
}

pub struct Module<'a> {
    pub func_names: NamingMap<'a>,
    pub global_names: NamingMap<'a>,
    pub memory_names: NamingMap<'a>,
    pub local_names: LocalNamingMap<'a>,
    pub table_names: NamingMap<'a>,

    funcs: Vec<Func<'a>>,
    globals: Vec<Global<'a>>,
    memories: Vec<MemoryType>,
    tables: Vec<Table<'a>>,
    data: Vec<Data<'a>>,
    elements: Vec<Element<'a>>,
    exports: Vec<Export<'a>>,
    start_function: Option<u32>,

    pub(crate) num_func_imports: u32,
    num_global_imports: u32,

    memory_mode: MemoryMode,
}

struct Func<'a> {
    func: FuncToValidate<ValidatorResources>,
    body: FunctionBody<'a>,
}

impl<'a> Module<'a> {
    // pass to collect function bodies, function names, and local / param names only
    fn new(wasm: &'a [u8], memory_mode: MemoryMode) -> Result<Self> {
        let mut validator = Validator::new();
        let mut module = Module {
            func_names: NamingMap::new("func"),
            global_names: NamingMap::new("global"),
            memory_names: NamingMap::new("memory"),
            local_names: LocalNamingMap::new("local"),
            table_names: NamingMap::new("table"),

            funcs: Vec::new(),
            globals: Vec::new(),
            memories: Vec::new(),
            tables: Vec::new(),
            data: Vec::new(),
            elements: Vec::new(),
            exports: Vec::new(),
            start_function: None,
            num_func_imports: 0,
            num_global_imports: 0,
            memory_mode,
        };

        for payload in Parser::new(0).parse_all(wasm) {
            let payload = payload?;
            match validator.payload(&payload)? {
                ValidPayload::Func(func, body) => {
                    module.funcs.push(Func { func, body });
                    continue;
                }
                ValidPayload::Ok => {}
                ValidPayload::Parser(_) => unimplemented!("component model"),
                ValidPayload::End(_) => break,
            }
            match payload {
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
        Ok(module)
    }

    fn read_imports(&mut self, reader: SectionLimited<'_, Imports<'_>>) -> Result<()> {
        for import in reader {
            match import? {
                Imports::Single(_, Import { ty, .. }) => match ty {
                    TypeRef::Func { .. } => self.num_func_imports += 1, // TODO: actually use import,
                    TypeRef::Global { .. } => self.num_global_imports += 1, // TODO: actually use import,
                    _ => bail!("unimplemented import kind: {ty:?}"),
                },
                Imports::Compact1 { .. } | Imports::Compact2 { .. } => {
                    bail!("unimplemented: compact imports")
                }
            }
        }
        Ok(())
    }

    fn read_custom(&mut self, reader: CustomSectionReader<'a>) -> Result<()> {
        let KnownCustom::Name(reader) = reader.as_known() else {
            return Ok(());
        };
        for subsection in reader {
            match subsection? {
                Name::Function(map) => self.func_names.read(map)?,
                Name::Global(map) => self.global_names.read(map)?,
                Name::Memory(map) => self.memory_names.read(map)?,
                Name::Local(map) => self.local_names.read(map)?,
                Name::Table(map) => self.table_names.read(map)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn print_declaration(
        &self,
        class_name: &str,
        output: &mut IndentWriter<impl Write>,
    ) -> Result<()> {
        writeln!(output, "namespace {NAMESPACE} {{")?;
        writeln!(output, "class {class_name} {{")?;
        output.indent();

        // private globals
        for (index, g) in (self.num_global_imports..).zip(&self.globals) {
            self.print_global(index, g, output)?;
        }

        // private memories
        for (index, memory) in (0..).zip(&self.memories) {
            self.print_memory(index, memory, output)?;
        }

        for (index, table) in (0..).zip(&self.tables) {
            self.print_table(index, table, output)?;
        }

        // private functions signatures
        for (index, f) in (self.num_func_imports..).zip(&self.funcs) {
            self.print_signature(f, self.func_names.safe_cc_name(index), output)?;
            writeln!(output, ";")?;
        }

        output.dedent();
        writeln!(output, "\npublic:")?;
        output.indent();

        // constructor to copy segments into memories/tables
        if self.has_constructor() {
            writeln!(output, "{class_name}();")?;
        }

        // exports
        for Export { name, kind, index } in &self.exports {
            let name = &mangle(name);
            match kind {
                ExternalKind::Func => {
                    let Some(raw_index) = index.checked_sub(self.num_func_imports) else {
                        bail!("unsupported: export of func import");
                    };

                    let f = self.funcs.get(raw_index as usize).expect("valid export");
                    self.print_signature(f, name, output)?;
                    let func_name = self.func_names.safe_cc_name(*index);
                    let params = (0..f.ty().params().len())
                        .map(|i| self.local_names.safe_cc_name(*index, i as u32));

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
                    let Some(raw_index) = index.checked_sub(self.num_global_imports) else {
                        bail!("unsupported: export of global import");
                    };
                    // exported as getter
                    let ty = self.globals[raw_index as usize].ty.content_type;
                    let global_name = self.global_names.safe_cc_name(*index);
                    writeln!(output, "{ty} {name}() const {{ return {global_name}; }}",)?;
                }
                ExternalKind::Memory => {
                    // exported as a reference to the memory
                    let memory_name = self.memory_names.safe_cc_name(*index);
                    let memory_type = self.memory_mode.memory_type();
                    writeln!(
                        output,
                        "{RUNTIME_NAMESPACE}::{memory_type}& {name}() {{ return {memory_name}; }}"
                    )?;
                }
                ExternalKind::Table => {
                    let table_name = self.table_names.safe_cc_name(*index);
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
        writeln!(output, "namespace {NAMESPACE} {{")?;

        if self.has_constructor() {
            self.print_constructor(class_name, output)?;
        }

        let mut allocs = FuncValidatorAllocations::default();
        for (index, f) in (self.num_func_imports..).zip(take(&mut self.funcs)) {
            let name = self.func_names.safe_cc_name(index);
            self.print_signature(&f, format!("{class_name}::{name}"), output)?;
            writeln!(output, " {{")?;
            output.indent();
            allocs = self.print_body(f, take(&mut allocs), output)?;
            output.dedent();
            writeln!(output, "}}")?;
        }

        writeln!(output, "}}")?; // namespace
        Ok(())
    }

    fn print_global(&self, index: u32, global: &Global<'_>, output: &mut impl Write) -> Result<()> {
        let name = self.global_names.safe_cc_name(index);
        let value = const_expr(&global.init_expr)?;
        let ty = global.ty.content_type;
        writeln!(output, "{ty} {name} = {value};")?;
        Ok(())
    }

    fn print_memory(&self, index: u32, memory: &MemoryType, output: &mut impl Write) -> Result<()> {
        if memory.memory64 || memory.shared || memory.page_size_log2.is_some() {
            bail!("unimplemented: memory type {memory:?}");
        }
        let name = self.memory_names.safe_cc_name(index);
        let max_pages = memory.maximum.unwrap_or(65536); // default to 4 GiB limit
        let memory_type = self.memory_mode.memory_type();
        writeln!(
            output,
            "{RUNTIME_NAMESPACE}::{memory_type} {name}{{{}, {max_pages}}};",
            memory.initial
        )?;
        Ok(())
    }

    fn print_signature(&self, f: &Func, name: impl Display, output: &mut impl Write) -> Result<()> {
        let ty = f.ty();
        f.print_result_type(output)?;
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
                    fmt(&format_args!(
                        "{pty} {}",
                        self.local_names.safe_cc_name(f.func.index, i as u32)
                    ))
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

        // {} initializations to 0 (i32, i64) and 0.0 (f32, f64) (wasm defaults)
        // TODO: maybe relying on c++ defaults is a bit hacky, and a separate map
        // should hardcode wasm defaults

        // num_params to total locals = non-param locals
        for i in num_params..f.len_locals() {
            let ty = f.get_local_type(i).unwrap();
            writeln!(
                output,
                "{ty} {}{{}};",
                self.local_names.safe_cc_name(f.index(), i)
            )?;
        }

        let mut printer = ExpressionPrinter::new(self, f.index(), output);
        let mut reader = body.get_operators_reader()?;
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
        if ty.element_type != RefType::FUNCREF || ty.table64 || ty.shared {
            bail!("unimplemented: table type {ty:?}");
        }
        if let TableInit::Expr(_) = table.init {
            bail!("unimplemented: initialize table expression");
        }
        let name = self.table_names.safe_cc_name(index);
        writeln!(
            output,
            "{RUNTIME_NAMESPACE}::table {name}{{{}}};",
            ty.initial
        )?;
        Ok(())
    }

    fn has_constructor(&self) -> bool {
        !self.data.is_empty() || !self.elements.is_empty() || self.start_function.is_some()
    }

    fn print_elements(
        &self,
        class_name: &str,
        output: &mut IndentWriter<impl Write>,
    ) -> Result<()> {
        for (i, segment) in self.elements.iter().enumerate() {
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
            let table = self.table_names.safe_cc_name(table_index.unwrap_or(0));
            let offset = const_expr(offset_expr)?;

            // check valid offset for empty segment
            if indices.count() == 0 {
                writeln!(output, "{table}.init({offset}, this, {{}});")?;
                continue;
            }

            writeln!(
                output,
                "static const {RUNTIME_NAMESPACE}::function elem{i}[] = {{"
            )?;
            output.indent();
            for index in indices.clone() {
                let index = index?;
                let Some(local_index) = index.checked_sub(self.num_func_imports) else {
                    bail!("unimplemented: reference to imported function");
                };
                let func = &self.funcs[local_index as usize];
                let name = self.func_names.safe_cc_name(index);
                let params = func.ty().params().iter().format(", ");
                write!(output, "{{&{RUNTIME_NAMESPACE}::signature<")?;
                func.print_result_type(output)?;
                // store thunk pointers as void (*)() and cast back in call_indirect
                writeln!(
                    output,
                    "({params})>, reinterpret_cast<void(*)()>(&{RUNTIME_NAMESPACE}::thunk<&{class_name}::{name}>::call)}},"
                )?;
            }
            output.dedent();
            writeln!(output, "}};")?;
            writeln!(output, "{table}.init({offset}, this, elem{i});")?;
        }
        Ok(())
    }

    // copies segments into memories/tables in order
    fn print_constructor(
        &self,
        class_name: &str,
        output: &mut IndentWriter<impl Write>,
    ) -> Result<()> {
        writeln!(output, "{class_name}::{class_name}() {{")?;
        output.indent();
        self.print_elements(class_name, output)?;
        for (i, segment) in self.data.iter().enumerate() {
            let DataKind::Active {
                memory_index,
                offset_expr,
            } = &segment.kind
            else {
                bail!("unimplemented: passive data segments");
            };
            let memory = self.memory_names.safe_cc_name(*memory_index);
            let offset = const_expr(offset_expr)?;

            // check empty segments as well
            if segment.data.is_empty() {
                writeln!(output, "{memory}.init({offset}, {{}});")?;
                continue;
            }
            writeln!(output, "static constexpr uint8_t data{i}[] = {{")?;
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
            writeln!(output, "{memory}.init({offset}, data{i});")?;
        }
        if let Some(start_function) = self.start_function {
            if start_function < self.num_func_imports {
                bail!("unimplemented call to imported start function");
            }
            let name = self.func_names.safe_cc_name(start_function);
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
}

// converts a constant into a C++ literal
fn const_expr(expr: &ConstExpr<'_>) -> Result<String> {
    let mut reader = expr.get_operators_reader();
    let value = const_literal(&reader.read()?);
    if !reader.is_end_then_eof() {
        bail!("unimplemented: extended constant expressions");
    }
    value
}

impl<'a> Func<'a> {
    fn print_result_type(&self, output: &mut impl Write) -> Result<()> {
        match self.ty().results() {
            [] => write!(output, "void")?,
            [vty] => write!(output, "{}", vty)?,
            vtys => write!(output, "std::tuple<{}>", vtys.iter().format(", "))?,
        }
        Ok(())
    }

    fn ty(&self) -> &FuncType {
        self.func
            .resources
            .sub_type_at(self.func.ty)
            .unwrap()
            .unwrap_func()
    }
}
