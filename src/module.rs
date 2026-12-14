use crate::{
    MemoryMode, OutputSpec,
    operators::{ExpressionPrinter, const_literal},
};
use anyhow::{Result, bail};
use convert_case::ccase;
use itertools::Itertools;
use std::{collections::HashMap, io::Write, mem::take};
use wasmparser::{
    ConstExpr, CustomSectionReader, Data, DataKind, Export, ExternalKind, FuncToValidate, FuncType,
    FuncValidatorAllocations, FunctionBody, Global, Import, Imports, KnownCustom, MemoryType, Name,
    NameMap, Naming, Parser, Payload, SectionLimited, TypeRef, ValType, ValidPayload, Validator,
    ValidatorResources, WasmModuleResources,
};

/* STRING CONSTANTS */
static W2CC: &str = "w2cc_";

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

    let class_name = format!("{W2CC}{}", ccase!(snake, name));

    let module = Module::new(wasm, memory_mode)?;

    // PRINT class declarations (header)
    module.print_declaration(&class_name, output.header())?;

    // PRINT function definitions (body)
    print_source_includes(output.body())?;
    module.into_function_definitions(&class_name, output.body())?;

    Ok(class_name)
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
pub struct NamingMap {
    names: HashMap<u32, String>,
    prefix: &'static str,
}

impl NamingMap {
    fn new(prefix: &'static str) -> Self {
        Self {
            names: Default::default(),
            prefix,
        }
    }

    pub fn get(&self, key: u32) -> String {
        self.names
            .get(&key)
            .cloned()
            .unwrap_or_else(|| format!("{}{key}", self.prefix))
    }

    fn read(&mut self, map: NameMap<'_>) -> Result<()> {
        for naming in map {
            let Naming { index, name } = naming?;
            self.names.insert(index, name.to_owned());
        }
        Ok(())
    }
}

pub struct Module<'a> {
    pub func_names: NamingMap,
    pub global_names: NamingMap,
    pub memory_names: NamingMap,

    funcs: Vec<Func<'a>>,
    globals: Vec<Global<'a>>,
    memories: Vec<MemoryType>,
    data: Vec<Data<'a>>,
    exports: Vec<Export<'a>>,

    num_func_imports: u32,
    num_global_imports: u32,

    memory_mode: MemoryMode,
}

struct Func<'a> {
    func: FuncToValidate<ValidatorResources>,
    body: FunctionBody<'a>,
    local_names: NamingMap,
}

impl<'a> Module<'a> {
    // pass to collect function bodies, function names, and local / param names only
    fn new(wasm: &'a [u8], memory_mode: MemoryMode) -> Result<Self> {
        let mut validator = Validator::new();
        let mut module = Module {
            func_names: NamingMap::new("func"),
            global_names: NamingMap::new("global"),
            memory_names: NamingMap::new("memory"),
            funcs: Vec::new(),
            globals: Vec::new(),
            memories: Vec::new(),
            data: Vec::new(),
            exports: Vec::new(),
            num_func_imports: 0,
            num_global_imports: 0,
            memory_mode,
        };

        for payload in Parser::new(0).parse_all(wasm) {
            let payload = payload?;
            match validator.payload(&payload)? {
                ValidPayload::Func(func, body) => {
                    module.funcs.push(Func {
                        func,
                        body,
                        local_names: NamingMap::new("local"),
                    });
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
                Payload::DataSection(reader) => {
                    module.data = reader.into_iter().collect::<Result<_, _>>()?
                }
                Payload::ExportSection(reader) => {
                    module.exports = reader.into_iter().collect::<Result<_, _>>()?
                }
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

    fn read_custom(&mut self, reader: CustomSectionReader<'_>) -> Result<()> {
        let KnownCustom::Name(reader) = reader.as_known() else {
            return Ok(());
        };
        for subsection in reader {
            match subsection? {
                Name::Function(map) => self.func_names.read(map)?,
                Name::Global(map) => self.global_names.read(map)?,
                Name::Memory(map) => self.memory_names.read(map)?,
                Name::Local(map) => {
                    for func in map {
                        let func = func?;
                        let Some(i) = func.index.checked_sub(self.num_func_imports) else {
                            bail!("local names for imported function");
                        };
                        self.funcs
                            .get_mut(i as usize)
                            .expect("func index in range")
                            .local_names
                            .read(func.names)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn print_declaration(&self, class_name: &str, output: &mut impl Write) -> Result<()> {
        writeln!(output, "class {class_name} {{")?;

        // private globals
        for (index, g) in (self.num_global_imports..).zip(&self.globals) {
            self.print_global(index, g, output)?;
        }

        // private memories
        for (index, memory) in (0..).zip(&self.memories) {
            self.print_memory(index, memory, output)?;
        }

        // private functions signatures
        for (index, f) in (self.num_func_imports..).zip(&self.funcs) {
            f.print_signature(&self.func_names.get(index), output)?;
            writeln!(output, ";")?;
        }

        writeln!(output, "\npublic:")?;

        // constructor to copy data segments into memory
        if !self.data.is_empty() {
            writeln!(output, "{class_name}();")?;
        }

        // exports
        for Export { name, kind, index } in &self.exports {
            match kind {
                ExternalKind::Func => {
                    let Some(raw_index) = index.checked_sub(self.num_func_imports) else {
                        bail!("unsupported: export of func import");
                    };

                    let f = self.funcs.get(raw_index as usize).expect("valid export");
                    f.print_signature(name, output)?;
                    let func_name = self.func_names.get(*index);
                    let params = (0..f.ty().params().len()).map(|i| f.local_names.get(i as u32));
                    if self.memory_mode == MemoryMode::Bounds {
                        writeln!(
                            output,
                            " {{ return {func_name}({}); }}",
                            params.format(", ")
                        )?;
                    } else {
                        let args = ["this".to_owned(), format!("&{class_name}::{func_name}")]
                            .into_iter()
                            .chain(params);
                        writeln!(
                            output,
                            " {{ return w2cc::wrap_export({}); }}",
                            args.format(", ")
                        )?;
                    }
                }
                ExternalKind::Global => {
                    let Some(raw_index) = index.checked_sub(self.num_global_imports) else {
                        bail!("unsupported: export of global import");
                    };
                    // exported as getter
                    let ty = self.globals[raw_index as usize].ty.content_type;
                    let global_name = self.global_names.get(*index);
                    writeln!(output, "{ty} {name}() const {{ return {global_name}; }}",)?;
                }
                ExternalKind::Memory => {
                    // exported as a reference to the memory
                    let memory_name = self.memory_names.get(*index);
                    let memory_type = self.memory_mode.memory_type();
                    writeln!(
                        output,
                        "{memory_type}& {name}() {{ return {memory_name}; }}"
                    )?;
                }

                _ => bail!("unimplemented export kind: {kind:?}"),
            }
        }

        writeln!(output, "}};")?;
        Ok(())
    }

    fn into_function_definitions(
        mut self,
        class_name: &str,
        output: &mut impl Write,
    ) -> Result<()> {
        if !self.data.is_empty() {
            self.print_constructor(class_name, output)?;
        }

        let mut allocs = FuncValidatorAllocations::default();
        for (index, f) in (self.num_func_imports..).zip(take(&mut self.funcs)) {
            let name = self.func_names.get(index);
            f.print_signature(&format!("{class_name}::{name}"), output)?;
            writeln!(output, " {{")?;
            allocs = f.print_body(&self, take(&mut allocs), output)?;
            writeln!(output, "}}")?;
        }
        Ok(())
    }

    fn print_global(&self, index: u32, global: &Global<'_>, output: &mut impl Write) -> Result<()> {
        let name = self.global_names.get(index);
        let value = const_expr(&global.init_expr)?;
        let ty = global.ty.content_type;
        writeln!(output, "{ty} {name} = {value};")?;
        Ok(())
    }

    fn print_memory(&self, index: u32, memory: &MemoryType, output: &mut impl Write) -> Result<()> {
        if memory.memory64 || memory.shared || memory.page_size_log2.is_some() {
            bail!("unimplemented: memory type {memory:?}");
        }
        let name = self.memory_names.get(index);
        let max_pages = memory.maximum.unwrap_or(65536); // default to 4 GiB limit
        let memory_type = self.memory_mode.memory_type();
        writeln!(
            output,
            "{memory_type} {name}{{{}, {max_pages}}};",
            memory.initial
        )?;
        Ok(())
    }

    // copies data segments into memory in order.
    fn print_constructor(&self, class_name: &str, output: &mut impl Write) -> Result<()> {
        writeln!(output, "{class_name}::{class_name}() {{")?;
        for (i, segment) in self.data.iter().enumerate() {
            let DataKind::Active {
                memory_index,
                offset_expr,
            } = &segment.kind
            else {
                bail!("unimplemented: passive data segments");
            };
            let memory = self.memory_names.get(*memory_index);
            let offset = const_expr(offset_expr)?;

            // check empty segments as well
            if segment.data.is_empty() {
                writeln!(output, "{memory}.init({offset}, {{}});")?;
                continue;
            }
            writeln!(output, "static constexpr uint8_t data{i}[] = {{")?;
            for line in segment.data.chunks(16) {
                writeln!(
                    output,
                    "{},",
                    line.iter()
                        .format_with(", ", |b, f| f(&format_args!("{b:#04x}")))
                )?;
            }
            writeln!(output, "}};")?;
            writeln!(output, "{memory}.init({offset}, data{i});")?;
        }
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
    fn print_signature(&self, name: &str, output: &mut impl Write) -> Result<()> {
        let ty = self.ty();
        match ty.results() {
            [] => write!(output, "void")?,
            [vty] => write!(output, "{}", vty)?,
            vtys => write!(output, "std::tuple<{}>", vtys.iter().format(", "))?,
        }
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
                    fmt(&format_args!("{pty} {}", self.local_names.get(i as u32)))
                })
        )?;
        write!(output, ")")?;
        Ok(())
    }

    fn print_body(
        self,
        module: &Module,
        allocs: FuncValidatorAllocations,
        output: &mut impl Write,
    ) -> Result<FuncValidatorAllocations> {
        let Func {
            func,
            body,
            local_names,
        } = self;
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
            writeln!(output, "{ty} {}{{}};", local_names.get(i))?;
        }

        let mut printer = ExpressionPrinter::new(module, output);
        let mut reader = body.get_operators_reader()?;
        while !reader.eof() {
            let (op, offset) = reader.read_with_offset()?;
            printer.op(&mut f, &op, offset)?;
        }
        reader.finish()?;
        printer.finish()?;
        Ok(f.into_allocations())
    }

    fn ty(&self) -> &FuncType {
        self.func
            .resources
            .sub_type_at(self.func.ty)
            .unwrap()
            .unwrap_func()
    }
}
