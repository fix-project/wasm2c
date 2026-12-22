use crate::module::{NAMESPACE, RUNTIME_NAMESPACE};
use crate::{MemoryMode, OutputSpec, ccname::CCName, indent::IndentWriter, wasm2c};
use anyhow::{Context, Result, bail};
use indoc::writedoc;
use itertools::Itertools;
use std::{collections::HashMap, fmt::Display, io::Write};
use wasmparser::{Validator, WasmFeatures};
use wast::core::{NanPattern, WastArgCore, WastRetCore};
use wast::lexer::Lexer;
use wast::parser::{self, ParseBuffer};
use wast::token::Id;
use wast::{Wast, WastArg, WastDirective, WastExecute, WastInvoke, WastRet};

// Convert wast script to C. Returns number of directives/commands.
pub fn wast2c<U: Write>(
    text: &str,
    output: &mut OutputSpec<U>,
    allow_confusing_unicode: bool,
    memory_mode: MemoryMode,
) -> Result<usize> {
    let OutputSpec::Split { hh_include, hh, cc } = output else {
        bail!("cannot convert wast script to header-only output");
    };

    let mut lexer = Lexer::new(text);
    lexer.allow_confusing_unicode(allow_confusing_unicode);
    let buffer = ParseBuffer::new_with_lexer(lexer)?;
    let wast = parser::parse::<Wast>(&buffer)?;
    let num_directives = wast.directives.len();
    let mut module_output = OutputSpec::Unified(hh);
    let mut module_instances = ModuleInstances::default();

    // write preamble
    print_includes(cc)?;
    writedoc!(
        cc,
        "#include \"{hh_include}\"

         unsigned int g_success_count;

         void assert_true(bool cond, int line_no) {{
           if (cond) {{
             g_success_count++;
           }} else {{
             std::println(stderr, \"error, failed assertion on {{}}\", line_no);
           }}
         }}

         // custom C++ types for canonical and arithmetic NaNs
         template<std::floating_point F> struct canonical_nan {{}};
         template<std::floating_point F> struct arithmetic_nan {{}};

         // bits with the sign cleared
         uint32_t abs_bits(float x) {{ return std::bit_cast<uint32_t>(x) & 0x7fffffff; }}
         uint64_t abs_bits(double x) {{ return std::bit_cast<uint64_t>(x) & 0x7fffffffffffffff; }}

         // canonical NaN bits (sign = 0)
         // 0 11...1 100...0
         uint32_t canonical_bits(float) {{ return 0x7fc00000; }}
         uint64_t canonical_bits(double) {{ return 0x7ff8000000000000; }}

         // canonical NaN
         // ? 11111111 10000000000000000000000
         template<std::floating_point F>
         bool operator==(canonical_nan<F>, F x) {{
           return abs_bits(x) == canonical_bits(x);
         }}

         // arithmetic NaN
         // ? 11111111 1??????????????????????
         template<std::floating_point F>
         bool operator==(arithmetic_nan<F>, F x) {{
           auto q = canonical_bits(x);
           return (abs_bits(x) & q) == q;
         }}

         void assert_eq(auto x, auto y, int line_no) {{ assert_true(x == y, line_no); }}

         void assert_eq(float x, float y, int line_no) {{
           assert_true(std::bit_cast<uint32_t>(x) == std::bit_cast<uint32_t>(y), line_no);
         }}

         void assert_eq(double x, double y, int line_no) {{
           assert_true(std::bit_cast<uint64_t>(x) == std::bit_cast<uint64_t>(y), line_no);
         }}

         extern \"C\" unsigned int run(void) {{\n"
    )?;

    let mut cc = IndentWriter::new(cc);
    cc.indent();
    writeln!(cc, "g_success_count = 0;")?;
    writeln!(cc, "try {{")?;
    cc.indent();

    // loop through every directive/command in the Wast script.
    // right now we only support "module" and "assert_return" comamnds
    for (index, directive) in wast.directives.into_iter().enumerate() {
        let line_no = directive.span().linecol_in(text).0;
        match directive {
            WastDirective::Module(mut module) => {
                let name = format!("module{index}");
                let class_name = wasm2c(&name, &module.encode()?, &mut module_output, memory_mode)?;
                writeln!(cc, "{class_name} instance{index}{{}};")?; // TODO: provide imports
                writeln!(cc, "g_success_count++;")?;
                module_instances.last_module = Some(index);
                if let Some(id) = module.name() {
                    module_instances.names.insert(id, index);
                }
            }
            WastDirective::Invoke(invoke) => {
                let call = module_instances.call_expr(invoke.module, invoke.name, &invoke.args)?;
                writeln!(cc, "{call};")?;
                writeln!(cc, "g_success_count++;")?;
            }
            WastDirective::AssertReturn { exec, results, .. } => {
                let call =
                    module_instances.exec_expr(exec, index, &mut module_output, memory_mode)?;

                writeln!(cc, "{{")?;
                cc.indent();

                match results.iter().as_slice() {
                    [] => {} // do nothing
                    [val] => writeln!(cc, "auto expected = {};", ret_value(val))?,
                    vals => writeln!(
                        cc,
                        "auto expected = std::tuple{{{}}};",
                        vals.iter().map(ret_value).format(", ")
                    )?,
                };

                if results.is_empty() {
                    writedoc!(
                        cc,
                        "static_assert(std::is_same_v<void, decltype({call})>);
                         {call};
                         g_success_count++;\n"
                    )?;
                } else {
                    // type asserted by assert_return
                    // e.g. (assert_return (invoke "f32_zero_div") (f32.const nan:canonical))
                    // ty = f32
                    let ty = match results.as_slice() {
                        [val] => ret_type(val).to_string(),
                        vals => format!("std::tuple<{}>", vals.iter().map(ret_type).format(", ")),
                    };
                    writedoc!(
                        cc,
                        "auto actual = {call};
                         static_assert(std::is_same_v<decltype(actual), {ty}>);
                         assert_eq(expected, actual, {line_no});\n"
                    )?;
                }

                cc.dedent();
                writeln!(cc, "}}")?;
            }
            WastDirective::AssertTrap { exec, .. } => {
                let call =
                    module_instances.exec_expr(exec, index, &mut module_output, memory_mode)?;

                // passes if the call traps
                writedoc!(
                    cc,
                    "try {{
                       {call};
                       std::println(stderr, \"error, expected a trap on {line_no}\");
                     }} catch (const {NAMESPACE}::{RUNTIME_NAMESPACE}::trap_error&) {{
                       g_success_count++;
                     }}\n"
                )?;
            }

            // (yoinked from wasm-tools src/bin/wasm-tools/wast.rs)
            // "For `assert_malformed` it means that either converting this
            // test case to binary should fail, or that parsing the binary
            // should fail. Currently there's no distinction as to which
            // step should fail."
            WastDirective::AssertMalformed { mut module, .. } => {
                let malformed = match module.encode() {
                    // does not encode into binary correctly
                    // malformed = TRUE
                    Err(_) => true,
                    // malformed = whether the binary parses correctly
                    Ok(bytes) => !parses(&bytes),
                };

                if malformed {
                    writeln!(cc, "g_success_count++;")?;
                } else {
                    writeln!(
                        cc,
                        "std::println(stderr, \"error, expected malformed module on {line_no}\");"
                    )?;
                }
            }

            // (yoinked from wasm-tools wast.rs)
            // "For `assert_invalid` tests it should be the case that
            // everything parses.
            WastDirective::AssertInvalid { mut module, .. } => {
                let invalid = match module.encode() {
                    // does not encode to binary correctly
                    // invalid = FALSE (malformed, not invalid)
                    Err(_) => false,

                    // binary does not parse
                    // invalid = FALSE (malformed, not invalid)
                    Ok(bytes) if !parses(&bytes) => false,

                    // invalid = whether validation fails
                    Ok(bytes) => Validator::new_with_features(WasmFeatures::WASM1)
                        .validate_all(&bytes)
                        .is_err(),
                };

                if invalid {
                    writeln!(cc, "g_success_count++;")?;
                } else {
                    writeln!(
                        cc,
                        "std::println(stderr, \"error, expected invalid module on {line_no}\");"
                    )?;
                }
            }
            _ => {}
        }
    }

    // prevent escaping run()
    cc.dedent();
    writedoc!(
        cc,
        "}} catch (const std::exception& e) {{
           std::println(stderr, \"error, unexpected exception: {{}}\", e.what());
         }}
         return g_success_count;\n"
    )?;
    cc.dedent();
    writeln!(cc, "}}")?;

    Ok(num_directives)
}

// whether a binary module parses using WASM 1.0 features
fn parses(bytes: &[u8]) -> bool {
    let mut parser = wasmparser::Parser::new(0);
    parser.set_features(WasmFeatures::WASM1);

    // Re: parse_custom = false
    // the spec grammar gives custom section contents as byte*,
    // which any bytes match, so everything parses. Therefore,
    // we can simply not parse the custom section.
    // see: https://www.w3.org/TR/wasm-core-1/#custom-section
    wasm_tools::parse_binary_wasm(parser, bytes, false).is_ok()
}

#[derive(Default)]
struct ModuleInstances<'a> {
    last_module: Option<usize>,
    names: HashMap<Id<'a>, usize>,
}

impl ModuleInstances<'_> {
    fn call_expr(
        &self,
        module: Option<Id<'_>>,
        name: &str,
        args: &[WastArg<'_>],
    ) -> Result<String> {
        let index = match module {
            Some(id) => *self
                .names
                .get(&id)
                .with_context(|| format!("unknown module ${}", id.name()))?,
            None => self.last_module.context("no previous module")?,
        };
        Ok(format!(
            "instance{index}.{}({})",
            CCName::Export(name),
            args.iter().map(arg_value).format(", ")
        ))
    }

    fn exec_expr(
        &self,
        exec: WastExecute<'_>,
        index: usize,
        output: &mut OutputSpec<impl Write>,
        memory_mode: MemoryMode,
    ) -> Result<String> {
        match exec {
            WastExecute::Invoke(WastInvoke {
                module, name, args, ..
            }) => self.call_expr(module, name, &args),
            WastExecute::Get { module, global, .. } => self.call_expr(module, global, &[]),
            WastExecute::Wat(mut module) => {
                let name = format!("module{index}");
                let class_name = wasm2c(&name, &module.encode()?, output, memory_mode)?;
                Ok(format!("static_cast<void>({class_name}{{}})"))
            }
        }
    }
}

fn arg_value(arg: &WastArg<'_>) -> impl Display {
    core::fmt::from_fn(move |f| match arg {
        WastArg::Core(WastArgCore::I32(v)) => write!(f, "i32{{{}u}}", *v as u32),
        WastArg::Core(WastArgCore::I64(v)) => write!(f, "i64{{{}u}}", *v as u64),
        WastArg::Core(WastArgCore::F32(v)) => {
            write!(f, "std::bit_cast<f32>(i32{{{:#010x}u}})", v.bits)
        }
        WastArg::Core(WastArgCore::F64(v)) => {
            write!(f, "std::bit_cast<f64>(i64{{{:#018x}u}})", v.bits)
        }
        _ => unimplemented!("wast arg"),
    })
}

fn ret_value(ret: &WastRet<'_>) -> impl Display {
    core::fmt::from_fn(move |f| match ret {
        WastRet::Core(WastRetCore::I32(v)) => write!(f, "i32{{{}u}}", *v as u32),
        WastRet::Core(WastRetCore::I64(v)) => write!(f, "i64{{{}u}}", *v as u64),
        WastRet::Core(WastRetCore::F32(NanPattern::Value(v))) => {
            write!(f, "std::bit_cast<f32>(i32{{{:#010x}u}})", v.bits)
        }
        WastRet::Core(WastRetCore::F64(NanPattern::Value(v))) => {
            write!(f, "std::bit_cast<f64>(i64{{{:#018x}u}})", v.bits)
        }
        WastRet::Core(WastRetCore::F32(NanPattern::CanonicalNan)) => {
            write!(f, "canonical_nan<f32>{{}}")
        }
        WastRet::Core(WastRetCore::F32(NanPattern::ArithmeticNan)) => {
            write!(f, "arithmetic_nan<f32>{{}}")
        }
        WastRet::Core(WastRetCore::F64(NanPattern::CanonicalNan)) => {
            write!(f, "canonical_nan<f64>{{}}")
        }
        WastRet::Core(WastRetCore::F64(NanPattern::ArithmeticNan)) => {
            write!(f, "arithmetic_nan<f64>{{}}")
        }
        _ => unimplemented!("wast ret"),
    })
}

// type to string
fn ret_type(ret: &WastRet<'_>) -> &'static str {
    match ret {
        WastRet::Core(WastRetCore::I32(_)) => "i32",
        WastRet::Core(WastRetCore::I64(_)) => "i64",
        WastRet::Core(WastRetCore::F32(_)) => "f32",
        WastRet::Core(WastRetCore::F64(_)) => "f64",
        _ => unimplemented!("wast ret"),
    }
}

pub(crate) fn print_includes(out: &mut impl Write) -> Result<()> {
    let script_includes = ["exception", "print"];
    for inc in script_includes {
        writeln!(out, "#include <{}>", inc)?;
    }
    Ok(())
}
