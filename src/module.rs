use crate::{
    MemoryMode, OutputSpec,
    ccname::{CCName, WasmName},
    indent::IndentWriter,
    operators::{ExpressionPrinter, const_literal},
};
use anyhow::{Result, bail, ensure};
use itertools::Itertools;
use std::{
    collections::{HashMap, HashSet},
    fmt::{Display, Write as _},
    io::Write,
    mem::take,
};
use wasmparser::types::Types;
use wasmparser::{
    ConstExpr, CustomSectionReader, Data, DataKind, Element, ElementItems, ElementKind, Export,
    ExternalKind, FuncToValidate, FuncType, FuncValidatorAllocations, FunctionBody, Global,
    GlobalType, Import, ImportSectionReader, IndirectNameMap, KnownCustom, MemoryType, Name,
    NameMap, Naming, Operator, Parser, Payload, RefType, Table, TableInit, TableType, TypeRef,
    ValType, ValidPayload, Validator, ValidatorResources, WasmModuleResources,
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
    import_headers: &HashMap<&str, &str>,
) -> Result<String> {
    if let OutputSpec::Split { hh_include, .. } = output {
        check_header_name(hh_include)?;
    }
    for header in import_headers.values() {
        check_header_name(header)?;
    }

    let (module, _) = Module::parse(wasm, memory_mode, &mut Validator::new())?;
    print_header_includes(output.header(), memory_mode)?;
    let headers =
        module
            .import_modules
            .iter()
            .map(|import| match import_headers.get(import.name) {
                Some(header) => header.to_string(),
                None => import.default_header(),
            });
    for header in headers.unique() {
        writeln!(output.header(), "#include \"{header}\"")?;
    }
    print_typedefs(output.header())?;

    if let OutputSpec::Split { hh_include, cc, .. } = output {
        writeln!(cc, "#include \"{hh_include}\"")?;
    }

    module.print(name, output)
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

pub(crate) fn print_typedefs(out: &mut impl Write) -> Result<()> {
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

// stolen from wasmprinter
#[derive(Default)]
pub struct NamingMap<'n> {
    names: HashMap<u32, WasmName<'n>>,
}

impl<'n> NamingMap<'n> {
    pub fn get(&self, index: u32) -> Option<WasmName<'n>> {
        self.names.get(&index).copied()
    }

    fn read(&mut self, map: NameMap<'n>) -> Result<()> {
        for naming in map {
            let Naming { index, name } = naming?;
            self.names.insert(index, name);
        }
        Ok(())
    }
}

// special naming map for locals keyed by (fn index, local index)
#[derive(Default)]
pub struct LocalNamingMap<'n> {
    names: HashMap<u32, NamingMap<'n>>,
}

impl<'n> LocalNamingMap<'n> {
    pub fn get(&self, func: u32, local: u32) -> Option<WasmName<'n>> {
        self.names.get(&func)?.get(local)
    }

    fn read(&mut self, map: IndirectNameMap<'n>) -> Result<()> {
        for func in map {
            let func = func?;
            let mut func_names = NamingMap::default();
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

struct Imported<'a, T> {
    module: &'a str,
    field: &'a str,
    ty: T,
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

impl<'a> Module<'a> {
    // collect module sections and types needed to check imports
    pub fn parse(
        wasm: &'a [u8],
        memory_mode: MemoryMode,
        validator: &mut Validator,
    ) -> Result<(Self, Types)> {
        // reset preserves type ids across modules using the same validator
        validator.reset();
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

        for payload in Parser::new(0).parse_all(wasm) {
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

    fn read_imports(&mut self, reader: ImportSectionReader<'a>) -> Result<()> {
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

        // declare module references first since other initializers can use them
        for module in &self.import_modules {
            writeln!(output, "{}& {};", module.class, CCName::Import(module.name))?;
        }

        // imported globals
        for (index, import) in (0..).zip(&self.global_imports) {
            let name = CCName::Global(index, self.global_names.get(index));
            let ty = import.ty.content_type;
            let reference = if import.ty.mutable { "&" } else { "" };
            writeln!(output, "{ty}{reference} {name} = {import}();")?;
        }

        // imported memories
        for (index, import) in (0..).zip(&self.memory_imports) {
            let name = CCName::Memory(index, self.memory_names.get(index));
            let memory_type = self.memory_mode.memory_type();
            writeln!(
                output,
                "{RUNTIME_NAMESPACE}::{memory_type}& {name} = {import}();"
            )?;
        }

        // imported tables
        for (index, import) in (0..).zip(&self.table_imports) {
            let name = CCName::Table(index, self.table_names.get(index));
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
            self.print_signature(
                index,
                ty,
                CCName::Func(index, self.func_names.get(index)),
                output,
            )?;
            let args = (0..ty.params().len() as u32)
                .map(|i| CCName::Local(i, self.local_names.get(index, i)));
            writeln!(output, " {{ return {import}({}); }}", args.format(", "))?;
        }

        // private functions signatures
        for (index, f) in (self.num_func_imports()..).zip(&self.funcs) {
            self.print_signature(
                index,
                f.ty(),
                CCName::Func(index, self.func_names.get(index)),
                output,
            )?;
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
                    let func_name = CCName::Func(*index, self.func_names.get(*index));
                    let params = (0..ty.params().len())
                        .map(|i| CCName::Local(i as u32, self.local_names.get(*index, i as u32)));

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
                    let global_name = CCName::Global(*index, self.global_names.get(*index));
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
                    let memory_name = CCName::Memory(*index, self.memory_names.get(*index));
                    let memory_type = self.memory_mode.memory_type();
                    writeln!(
                        output,
                        "{RUNTIME_NAMESPACE}::{memory_type}& {name}() {{ return {memory_name}; }}"
                    )?;
                }
                ExternalKind::Table => {
                    let table_name = CCName::Table(*index, self.table_names.get(*index));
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

        if self.needs_constructor() {
            self.print_constructor(class_name, output)?;
        }

        let mut allocs = FuncValidatorAllocations::default();
        for (index, f) in (self.num_func_imports()..).zip(take(&mut self.funcs)) {
            let name = CCName::Func(index, self.func_names.get(index));
            let qualified_name = format!("{class_name}::{name}");
            self.print_signature(index, f.ty(), qualified_name, output)?;
            writeln!(output, " {{")?;
            output.indent();
            allocs = self.print_body(f, take(&mut allocs), output)?;
            output.dedent();
            writeln!(output, "}}")?;
        }

        writeln!(output, "}}")?; // namespace
        Ok(())
    }

    fn constructor_params(&self) -> String {
        self.import_modules
            .iter()
            .enumerate()
            .map(|(i, module)| format!("{}& arg{i}", module.class))
            .join(", ")
    }

    fn print_global(&self, index: u32, global: &Global<'_>, output: &mut impl Write) -> Result<()> {
        let name = CCName::Global(index, self.global_names.get(index));
        let value = self.const_expr(&global.init_expr)?;
        let ty = global.ty.content_type;
        writeln!(output, "{ty} {name} = {value};")?;
        Ok(())
    }

    fn print_memory(&self, index: u32, memory: &MemoryType, output: &mut impl Write) -> Result<()> {
        check_memory_type(memory)?;
        let name = CCName::Memory(index, self.memory_names.get(index));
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
                    fmt(&format_args!(
                        "{pty} {}",
                        CCName::Local(i as u32, self.local_names.get(index, i as u32))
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
            writeln!(
                output,
                "{ty} {}{{}};",
                CCName::Local(i, self.local_names.get(f.index(), i))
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
        check_table_type(ty)?;
        if let TableInit::Expr(_) = table.init {
            bail!("unimplemented: initialize table expression");
        }
        let name = CCName::Table(index, self.table_names.get(index));
        writeln!(
            output,
            "{RUNTIME_NAMESPACE}::table {name}{{{}}};",
            ty.initial
        )?;
        Ok(())
    }

    fn needs_constructor(&self) -> bool {
        !self.import_modules.is_empty()
            || !self.data.is_empty()
            || !self.elements.is_empty()
            || self.start_function.is_some()
    }

    // check current sizes since imported memories may have grown
    fn print_import_checks(&self, output: &mut IndentWriter<impl Write>) -> Result<()> {
        let memories = (0..).zip(&self.memory_imports).map(|(index, import)| {
            let name = CCName::Memory(index, self.memory_names.get(index));
            (format!("{name}.pages()"), import.ty.initial)
        });
        let tables = (0..).zip(&self.table_imports).map(|(index, import)| {
            let name = CCName::Table(index, self.table_names.get(index));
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

    // wasm 1.0 requires checking all segments before modifying imported memories or tables
    // TODO: remove this pass when updating to wasm 2.0
    fn print_segment_checks(&self, output: &mut impl Write) -> Result<()> {
        for segment in &self.elements {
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
            let table_index = table_index.unwrap_or(0);
            let table = CCName::Table(table_index, self.table_names.get(table_index));
            let offset = self.const_expr(offset_expr)?;
            writeln!(output, "{table}.check_init({offset}, {});", indices.count())?;
        }
        for segment in &self.data {
            let DataKind::Active {
                memory_index,
                offset_expr,
            } = &segment.kind
            else {
                bail!("unimplemented: passive data segments");
            };
            let memory = CCName::Memory(*memory_index, self.memory_names.get(*memory_index));
            let offset = self.const_expr(offset_expr)?;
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
            let table_index = table_index.unwrap_or(0);
            let table = CCName::Table(table_index, self.table_names.get(table_index));
            let offset = self.const_expr(offset_expr)?;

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
            for index in indices.clone() {
                let index = index?;
                let ty = self.func_type(index);
                let name = CCName::Func(index, self.func_names.get(index));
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
            let DataKind::Active {
                memory_index,
                offset_expr,
            } = &segment.kind
            else {
                bail!("unimplemented: passive data segments");
            };
            let memory = CCName::Memory(*memory_index, self.memory_names.get(*memory_index));
            let offset = self.const_expr(offset_expr)?;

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

    // copies segments into memories/tables in order
    fn print_constructor(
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
            let name = CCName::Func(start_function, self.func_names.get(start_function));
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

    // evaluates a constant expression to a C++ literal or global reference
    fn const_expr(&self, expr: &ConstExpr<'_>) -> Result<String> {
        let mut reader = expr.get_operators_reader();
        let value = match reader.read()? {
            Operator::GlobalGet { global_index } => {
                CCName::Global(global_index, self.global_names.get(global_index)).to_string()
            }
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
