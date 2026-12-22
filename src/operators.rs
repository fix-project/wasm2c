use crate::ccname::CCName;
use crate::indent::IndentWriter;
use crate::module::{Module, RUNTIME_NAMESPACE};
use anyhow::{Result, bail};
use itertools::Itertools;
use smallvec::SmallVec;
use std::{
    fmt::{Display, Formatter},
    io::Write,
};
use wasmparser::{
    BlockType, BrTable, Frame, FrameKind, FuncValidator, MemArg, Operator, ValType,
    WasmModuleResources,
};

#[derive(Copy, Clone)]
struct Operand(usize);

impl Display for Operand {
    fn fmt(&self, out: &mut Formatter<'_>) -> Result<(), std::fmt::Error> {
        write!(out, "{}", CCName::Stack(self.0))
    }
}

struct BlockFrame {
    // 0 is reserved for the function frame.
    idx: usize,
    kind: FrameKind,
    result: Option<Operand>,
    branched: bool,      // whether a branch targets end of this block
    falls_through: bool, // whether the then-arm reaches its end normally
}

impl BlockFrame {
    fn print_result(&self, out: &mut impl Write, params: &[Operand]) -> Result<()> {
        if let Some(slot) = self.result {
            writeln!(out, "{slot} = {};", params[0])?;
        }
        Ok(())
    }
}

pub(crate) struct ExpressionPrinter<'w, W> {
    module: &'w Module<'w>,
    func_index: u32,
    stack: Vec<Operand>,
    pending: Vec<ValType>,
    frames: Vec<BlockFrame>,
    push_counter: usize,
    label_counter: usize,
    reachable: bool,
    out: &'w mut IndentWriter<W>,
}

// Implementations of a few operators.
// TODO: use a better writer abstraction so we are not interpolating strings so closely
type Params = SmallVec<[Operand; 2]>;
impl<'w, W: Write> ExpressionPrinter<'w, W> {
    fn do_operator(&mut self, op: &Operator, params: Params, frame: Frame) -> Result<()> {
        use Operator::*;
        match op {
            LocalGet { local_index } => self.push(CCName::Local(
                *local_index,
                self.module.local_names.get(self.func_index, *local_index),
            )),
            LocalSet { local_index } | LocalTee { local_index } => {
                let name = CCName::Local(
                    *local_index,
                    self.module.local_names.get(self.func_index, *local_index),
                );
                writeln!(self.out, "{name} = {};", params[0])?;
                if matches!(op, LocalTee { .. }) {
                    self.restore_params(&params);
                }
                Ok(())
            }

            I32Const { .. } | I64Const { .. } | F32Const { .. } | F64Const { .. } => {
                self.push(const_literal(op)?)
            }
            I32Add | I64Add | F32Add | F64Add => {
                self.push(format!("{} + {}", params[0], params[1]))
            }
            I32Sub | I64Sub | F32Sub | F64Sub => {
                self.push(format!("{} - {}", params[0], params[1]))
            }
            I32Mul | I64Mul | F32Mul | F64Mul => {
                self.push(format!("{} * {}", params[0], params[1]))
            }
            I32DivS | I64DivS => self.push(format_args!(
                "{RUNTIME_NAMESPACE}::div_s({}, {})",
                params[0], params[1]
            )),
            I32DivU | I64DivU => self.push(format_args!(
                "{RUNTIME_NAMESPACE}::div_u({}, {})",
                params[0], params[1]
            )),
            I32RemS | I64RemS => self.push(format_args!(
                "{RUNTIME_NAMESPACE}::rem_s({}, {})",
                params[0], params[1]
            )),
            I32RemU | I64RemU => self.push(format_args!(
                "{RUNTIME_NAMESPACE}::rem_u({}, {})",
                params[0], params[1]
            )),
            I32And | I64And => self.push(format_args!("{} & {}", params[0], params[1])),
            I32Or | I64Or => self.push(format_args!("{} | {}", params[0], params[1])),
            I32Xor | I64Xor => self.push(format_args!("{} ^ {}", params[0], params[1])),
            I32Shl => self.push(format_args!("{} << ({} & 31)", params[0], params[1])),
            I64Shl => self.push(format_args!("{} << ({} & 63)", params[0], params[1])),
            I32ShrU => self.push(format_args!("{} >> ({} & 31)", params[0], params[1])),
            I64ShrU => self.push(format_args!("{} >> ({} & 63)", params[0], params[1])),
            I32ShrS => self.push(format_args!(
                "std::bit_cast<i32>(std::bit_cast<int32_t>({}) >> ({} & 31))",
                params[0], params[1]
            )),
            I64ShrS => self.push(format_args!(
                "std::bit_cast<i64>(std::bit_cast<int64_t>({}) >> ({} & 63))",
                params[0], params[1]
            )),
            I32Rotl | I64Rotl => self.push(format_args!(
                "std::rotl({}, static_cast<int>({}))",
                params[0], params[1]
            )),
            I32Rotr | I64Rotr => self.push(format_args!(
                "std::rotr({}, static_cast<int>({}))",
                params[0], params[1]
            )),
            I32Clz | I64Clz => self.visit_count("countl_zero", params[0]),
            I32Ctz | I64Ctz => self.visit_count("countr_zero", params[0]),
            I32Popcnt | I64Popcnt => self.visit_count("popcount", params[0]),
            I32WrapI64 => self.push(format_args!("static_cast<i32>({})", params[0])),
            I64ExtendI32U => self.push(format_args!("static_cast<i64>({})", params[0])),
            I64ExtendI32S => self.push(format_args!(
                "static_cast<i64>(std::bit_cast<int32_t>({}))",
                params[0]
            )),
            I32Eqz | I64Eqz => self.push(format_args!("static_cast<i32>({} == 0)", params[0])),
            I32LtS => self.visit_signed_compare("int32_t", "<", params),
            I64LtS => self.visit_signed_compare("int64_t", "<", params),
            I32GtS => self.visit_signed_compare("int32_t", ">", params),
            I64GtS => self.visit_signed_compare("int64_t", ">", params),
            I32LeS => self.visit_signed_compare("int32_t", "<=", params),
            I64LeS => self.visit_signed_compare("int64_t", "<=", params),
            I32GeS => self.visit_signed_compare("int32_t", ">=", params),
            I64GeS => self.visit_signed_compare("int64_t", ">=", params),
            I32Eq | I64Eq | F32Eq | F64Eq => self.visit_compare("==", params),
            I32Ne | I64Ne | F32Ne | F64Ne => self.visit_compare("!=", params),
            I32LtU | I64LtU | F32Lt | F64Lt => self.visit_compare("<", params),
            I32GtU | I64GtU | F32Gt | F64Gt => self.visit_compare(">", params),
            I32LeU | I64LeU | F32Le | F64Le => self.visit_compare("<=", params),
            I32GeU | I64GeU | F32Ge | F64Ge => self.visit_compare(">=", params),
            F32Div | F64Div => self.push(format!("{} / {}", params[0], params[1])),
            F32Neg | F64Neg => self.push(format!("-{}", params[0])),
            F32Abs | F64Abs => self.push(format!("std::abs({})", params[0])),
            F32Ceil | F64Ceil => self.push(format!("{RUNTIME_NAMESPACE}::ceil({})", params[0])),
            F32Copysign | F64Copysign => {
                self.push(format!("std::copysign({}, {})", params[0], params[1]))
            }
            F32Floor | F64Floor => self.push(format!("{RUNTIME_NAMESPACE}::floor({})", params[0])),
            F32Min | F64Min => self.push(format!(
                "{RUNTIME_NAMESPACE}::min({}, {})",
                params[0], params[1]
            )),
            F32Max | F64Max => self.push(format!(
                "{RUNTIME_NAMESPACE}::max({}, {})",
                params[0], params[1]
            )),
            F32Nearest | F64Nearest => self.push(format!("std::nearbyint({})", params[0])),
            F32Sqrt | F64Sqrt => self.push(format!("std::sqrt({})", params[0])),
            F32Trunc | F64Trunc => self.push(format!("{RUNTIME_NAMESPACE}::trunc({})", params[0])),
            I32ReinterpretF32 => self.push(format!("std::bit_cast<i32>({})", params[0])),
            I64ReinterpretF64 => self.push(format!("std::bit_cast<i64>({})", params[0])),
            F32ReinterpretI32 => self.push(format!("std::bit_cast<f32>({})", params[0])),
            F64ReinterpretI64 => self.push(format!("std::bit_cast<f64>({})", params[0])),
            F32ConvertI32S => self.push(format!(
                "static_cast<f32>(std::bit_cast<int32_t>({}))",
                params[0]
            )),
            F32ConvertI64S => self.push(format!(
                "static_cast<f32>(std::bit_cast<int64_t>({}))",
                params[0]
            )),
            F64ConvertI32S => self.push(format!(
                "static_cast<f64>(std::bit_cast<int32_t>({}))",
                params[0]
            )),
            F64ConvertI64S => self.push(format!(
                "static_cast<f64>(std::bit_cast<int64_t>({}))",
                params[0]
            )),
            F32ConvertI32U | F32ConvertI64U => {
                self.push(format!("static_cast<f32>({})", params[0]))
            }
            F64ConvertI32U | F64ConvertI64U => {
                self.push(format!("static_cast<f64>({})", params[0]))
            }
            F32DemoteF64 => self.push(format!("static_cast<f32>({})", params[0])),
            F64PromoteF32 => self.push(format!("static_cast<f64>({})", params[0])),
            I32TruncF32S | I32TruncF64S => self.push(format!(
                "std::bit_cast<i32>({RUNTIME_NAMESPACE}::trunc<int32_t>({}))",
                params[0]
            )),
            I64TruncF32S | I64TruncF64S => self.push(format!(
                "std::bit_cast<i64>({RUNTIME_NAMESPACE}::trunc<int64_t>({}))",
                params[0]
            )),
            I32TruncF32U | I32TruncF64U => {
                self.push(format!("{RUNTIME_NAMESPACE}::trunc<i32>({})", params[0]))
            }
            I64TruncF32U | I64TruncF64U => {
                self.push(format!("{RUNTIME_NAMESPACE}::trunc<i64>({})", params[0]))
            }
            I32TruncSatF32S | I32TruncSatF64S => self.push(format!(
                "std::bit_cast<i32>({RUNTIME_NAMESPACE}::trunc_sat<int32_t>({}))",
                params[0]
            )),
            I64TruncSatF32S | I64TruncSatF64S => self.push(format!(
                "std::bit_cast<i64>({RUNTIME_NAMESPACE}::trunc_sat<int64_t>({}))",
                params[0]
            )),
            I32TruncSatF32U | I32TruncSatF64U => self.push(format!(
                "{RUNTIME_NAMESPACE}::trunc_sat<i32>({})",
                params[0]
            )),
            I64TruncSatF32U | I64TruncSatF64U => self.push(format!(
                "{RUNTIME_NAMESPACE}::trunc_sat<i64>({})",
                params[0]
            )),
            Nop | Drop => Ok(()),
            Select => self.push(format_args!(
                "{} ? {} : {}",
                params[2], params[0], params[1]
            )),
            Unreachable => {
                writeln!(self.out, "{RUNTIME_NAMESPACE}::trap(\"unreachable\");")?;
                self.reachable = false;
                Ok(())
            }
            Return => self.visit_return(&params),
            Call { function_index } => self.visit_call(*function_index, params),
            CallIndirect { table_index, .. } => self.visit_call_indirect(*table_index, params),
            Block { blockty } => self.visit_block(FrameKind::Block, *blockty, params),
            Loop { blockty } => self.visit_block(FrameKind::Loop, *blockty, params),
            If { blockty } => self.visit_block(FrameKind::If, *blockty, params),
            Else => self.visit_else(params, frame),
            Br { relative_depth } => {
                self.print_branch(*relative_depth, &params)?;
                self.reachable = false;
                Ok(())
            }
            BrIf { relative_depth } => self.visit_br_if(*relative_depth, params),
            BrTable { targets } => self.visit_br_table(targets, params),
            End => self.visit_end(params, frame),
            GlobalGet { global_index } => self.push(CCName::Global(
                *global_index,
                self.module.global_names.get(*global_index),
            )),
            GlobalSet { global_index } => self.visit_global_set(*global_index, params),

            I32Load { memarg } => self.visit_load("i32", memarg, params),
            I64Load { memarg } => self.visit_load("i64", memarg, params),
            F32Load { memarg } => self.visit_load("f32", memarg, params),
            F64Load { memarg } => self.visit_load("f64", memarg, params),
            I32Load8S { memarg } | I64Load8S { memarg } => {
                self.visit_load("int8_t", memarg, params)
            }
            I32Load8U { memarg } | I64Load8U { memarg } => {
                self.visit_load("uint8_t", memarg, params)
            }
            I32Load16S { memarg } | I64Load16S { memarg } => {
                self.visit_load("int16_t", memarg, params)
            }
            I32Load16U { memarg } | I64Load16U { memarg } => {
                self.visit_load("uint16_t", memarg, params)
            }
            I64Load32S { memarg } => self.visit_load("int32_t", memarg, params),
            I64Load32U { memarg } => self.visit_load("uint32_t", memarg, params),
            I32Store { memarg } => self.visit_store("i32", memarg, params),
            I64Store { memarg } => self.visit_store("i64", memarg, params),
            F32Store { memarg } => self.visit_store("f32", memarg, params),
            F64Store { memarg } => self.visit_store("f64", memarg, params),
            I32Store8 { memarg } | I64Store8 { memarg } => {
                self.visit_store("uint8_t", memarg, params)
            }
            I32Store16 { memarg } | I64Store16 { memarg } => {
                self.visit_store("uint16_t", memarg, params)
            }
            I64Store32 { memarg } => self.visit_store("uint32_t", memarg, params),
            MemorySize { mem } => {
                let memory = CCName::Memory(*mem, self.module.memory_names.get(*mem));
                self.push(format!("{memory}.pages()"))
            }
            MemoryGrow { mem } => {
                let memory = CCName::Memory(*mem, self.module.memory_names.get(*mem));
                self.push(format!("{memory}.grow({})", params[0]))
            }

            op => bail!("operator {} unimplemented", op_name(op)),
        }
    }

    fn visit_count(&mut self, op: &str, value: Operand) -> Result<()> {
        let result = *self.pending.last().expect("count result type");
        self.push(format_args!("static_cast<{result}>(std::{op}({value}))"))
    }

    fn visit_compare(&mut self, op: &str, params: Params) -> Result<()> {
        self.push(format_args!(
            "static_cast<i32>({} {op} {})",
            params[0], params[1]
        ))
    }

    fn visit_signed_compare(&mut self, ty: &str, op: &str, params: Params) -> Result<()> {
        self.push(format_args!(
            "static_cast<i32>(std::bit_cast<{ty}>({}) {op} std::bit_cast<{ty}>({}))",
            params[0], params[1]
        ))
    }

    fn visit_call(&mut self, function_index: u32, params: Params) -> Result<()> {
        // TODO: support calls to imported functions
        if function_index < self.module.num_func_imports {
            bail!("unimplemented call to imported function");
        }
        let name = CCName::Func(function_index, self.module.func_names.get(function_index));
        let args = params.iter().format(", ");
        match self.pending.as_slice() {
            [] => {
                writeln!(self.out, "this->{name}({args});")?;
                Ok(())
            }
            [_] => self.push(format_args!("this->{name}({args})")),
            _ => bail!("unimplemented multi-value"),
        }
    }

    fn visit_call_indirect(&mut self, table_index: u32, mut params: Params) -> Result<()> {
        let table = CCName::Table(table_index, self.module.table_names.get(table_index));
        // move the table slot index from last argument to first
        params.rotate_right(1);
        let args = params.iter().format(", ");
        match self.pending.as_slice() {
            [] => {
                writeln!(self.out, "{table}.call_indirect<void>({args});")?;
                Ok(())
            }
            &[result] => self.push(format_args!("{table}.call_indirect<{result}>({args})")),
            _ => bail!("unimplemented multi-value"),
        }
    }

    fn visit_load(&mut self, ty: &str, memarg: &MemArg, params: Params) -> Result<()> {
        let memory = CCName::Memory(memarg.memory, self.module.memory_names.get(memarg.memory));
        let result = *self.pending.last().expect("load result type");
        let load = format!("{memory}.load<{ty}>({}, {})", params[0], memarg.offset);
        self.push(format!("static_cast<{result}>({load})"))
    }

    fn visit_store(&mut self, ty: &str, memarg: &MemArg, params: Params) -> Result<()> {
        let memory = CCName::Memory(memarg.memory, self.module.memory_names.get(memarg.memory));
        let (address, value) = (params[0], params[1]);
        let offset = memarg.offset;
        writeln!(
            self.out,
            "{memory}.store({address}, {offset}, static_cast<{ty}>({value}));"
        )?;
        Ok(())
    }

    fn visit_block(
        &mut self,
        kind: FrameKind,
        blockty: BlockType,
        mut params: Params,
    ) -> Result<()> {
        // Declare result before entering the block
        let result = match blockty {
            BlockType::Empty => None,
            BlockType::Type(ty) => Some(self.push_default(ty)?),
            BlockType::FuncType(_) => bail!("unimplemented multi-value"),
        };

        let idx = self.label_counter;
        self.label_counter += 1;
        match kind {
            FrameKind::Block => writeln!(self.out, "{{")?,
            FrameKind::Loop => {
                self.out.dedent();
                writeln!(self.out, "loop{idx}: {{")?;
            }
            FrameKind::If => {
                let condition = params.pop().expect("if condition");
                writeln!(self.out, "if ({condition}) {{")?;
            }
            _ => unreachable!(),
        }
        self.out.indent();
        self.restore_params(&params);
        self.frames.push(BlockFrame {
            idx,
            kind,
            result,
            branched: false,
            falls_through: false,
        });
        Ok(())
    }

    fn visit_else(&mut self, params: Params, frame: Frame) -> Result<()> {
        let block = self.frames.last_mut().expect("if frame");
        if self.reachable {
            block.print_result(self.out, &params)?;
        }
        // save whether the then-arm reaches its end before resetting for else
        block.falls_through = self.reachable;
        self.stack.truncate(frame.height);
        self.out.dedent();
        writeln!(self.out, "}} else {{")?;
        self.out.indent();
        self.reachable = true;
        Ok(())
    }

    // only print and leave reachability tracking to caller
    fn print_branch(&mut self, relative_depth: u32, params: &[Operand]) -> Result<()> {
        let target_index = self
            .frames
            .len()
            .checked_sub(1 + relative_depth as usize)
            .expect("valid branch depth");

        // Frame 0 is the implicit function frame, so branching to it is
        // equivalent to an early return.
        if target_index == 0 {
            return Self::print_return(self.out, params);
        }

        let target = &mut self.frames[target_index];
        if target.kind == FrameKind::Loop {
            writeln!(self.out, "goto loop{};", target.idx)?;
        } else {
            target.print_result(self.out, params)?;
            writeln!(self.out, "goto block{};", target.idx)?;
            target.branched = true;
        }
        Ok(())
    }

    fn visit_br_if(&mut self, relative_depth: u32, mut params: Params) -> Result<()> {
        let condition = params.pop().expect("br_if condition");
        writeln!(self.out, "if ({condition}) {{")?;
        self.out.indent();
        self.print_branch(relative_depth, &params)?;
        self.out.dedent();
        writeln!(self.out, "}}")?;
        // arguments remain on stack if branch isn't taken
        self.restore_params(&params);
        Ok(())
    }

    fn visit_br_table(&mut self, targets: &BrTable<'_>, mut params: Params) -> Result<()> {
        let index = params.pop().expect("br_table index");
        let default = targets.default();
        writeln!(self.out, "switch ({index}) {{")?;
        self.out.indent();
        for (i, depth) in targets.targets().enumerate() {
            let depth = depth?;
            // deduplicate targets that match default
            if depth == default {
                continue;
            }

            writeln!(self.out, "case {i}:")?;
            self.out.indent();
            self.print_branch(depth, &params)?;
            self.out.dedent();
        }

        writeln!(self.out, "default:")?;
        self.out.indent();
        self.print_branch(default, &params)?;
        self.out.dedent();
        self.out.dedent();
        writeln!(self.out, "}}")?;
        self.reachable = false;
        Ok(())
    }

    fn visit_end(&mut self, params: Params, frame: Frame) -> Result<()> {
        let block = self.frames.pop().expect("block frame");
        self.stack.truncate(frame.height);
        if self.frames.is_empty() {
            self.restore_params(&params);
            return Ok(());
        }

        if self.reachable {
            block.print_result(self.out, &params)?;
        }
        self.out.dedent();
        writeln!(self.out, "}}")?;
        if block.kind == FrameKind::Loop {
            self.out.indent();
        } else if block.branched {
            self.out.dedent();
            writeln!(self.out, "block{}: ;", block.idx)?;
            self.out.indent();
        }

        let falls_through = match frame.kind {
            FrameKind::If => true, // no else so false path always possible
            FrameKind::Else => block.falls_through || self.reachable,
            _ => self.reachable,
        };
        self.reachable = falls_through || block.branched;
        if self.reachable {
            self.stack.extend(block.result);
        }
        self.pending.clear();
        Ok(())
    }

    fn visit_global_set(&mut self, global_index: u32, params: Params) -> Result<()> {
        let name = CCName::Global(global_index, self.module.global_names.get(global_index));
        writeln!(self.out, "{name} = {};", params[0])?;
        Ok(())
    }

    pub fn new(module: &'w Module<'w>, func_index: u32, out: &'w mut IndentWriter<W>) -> Self {
        Self {
            module,
            func_index,
            stack: vec![],
            pending: vec![],
            frames: vec![BlockFrame {
                idx: 0,
                // wasmparser represents the implicit function frame as a block
                kind: FrameKind::Block,
                result: None,
                branched: false,
                falls_through: false,
            }],
            push_counter: 0,
            label_counter: 1,
            reachable: true,
            out,
        }
    }

    fn push_default(&mut self, ty: ValType) -> Result<Operand> {
        let operand = Operand(self.push_counter);
        self.push_counter += 1;
        writeln!(self.out, "{ty} {operand}{{}};")?;
        Ok(operand)
    }

    fn push(&mut self, expr: impl Display) -> Result<()> {
        let ty = self.pending.pop().unwrap();
        let operand = Operand(self.push_counter);
        self.stack.push(operand);
        writeln!(self.out, "{ty} {operand} = {expr};")?;
        self.push_counter += 1;

        Ok(())
    }

    fn restore_params(&mut self, params: &[Operand]) {
        assert_eq!(params.len(), self.pending.len());

        // Restore params that were automatically popped
        self.stack.extend_from_slice(params);
        self.pending.clear();
    }

    // public entry point -- called on each operator
    pub fn op<T: WasmModuleResources>(
        &mut self,
        validator: &mut FuncValidator<T>,
        op: &Operator,
        offset: u64,
    ) -> Result<()> {
        // Skip unreachable code (like wasm2c)
        if !self.reachable {
            // Once we reach unreachable code, we stop pushing blocks, but
            // the validator doesn't, so we just wait until our frames and the
            // validators frames line up again to indicate we've ended the
            // unreachable
            if matches!(op, Operator::Else | Operator::End)
                && validator.control_stack_height() as usize == self.frames.len()
            {
                let frame = validator.get_control_frame(0).copied().expect("frame");
                validator.op(offset, op)?;
                self.do_operator(op, Params::new(), frame)?;
            } else {
                validator.op(offset, op)?;
            }

            return Ok(());
        }

        // Collect arity and top control frame before validation changes the validator's state.
        let Some((num_params, num_results)) = op.operator_arity(validator) else {
            validator.op(offset, op)?; // report validation error
            panic!("operator valid but missing arity");
        };
        let num_params: usize = num_params.try_into().unwrap();
        let num_results: usize = num_results.try_into().unwrap();
        let frame = validator.get_control_frame(0).copied().expect("frame");

        // validate first to avoid popping from underflowing stack
        validator.op(offset, op)?;
        let split = self.stack.len() - num_params;
        let params: Params = self.stack.drain(split..).collect();

        // collect results
        for i in 0..num_results {
            self.pending
                .push(validator.get_operand_type(i).unwrap().unwrap());
        }

        self.do_operator(op, params, frame)?;

        debug_assert!(
            self.pending.is_empty(),
            "operator {} did not push enough operands",
            op_name(op),
        );

        Ok(())
    }

    fn visit_return(&mut self, params: &[Operand]) -> Result<()> {
        self.reachable = false;
        Self::print_return(self.out, params)
    }

    fn print_return(out: &mut impl Write, params: &[Operand]) -> Result<()> {
        match params {
            [] => writeln!(out, "return;")?,
            [param] => writeln!(out, "return {param};")?,
            params => writeln!(out, "return {{{}}};", params.iter().format(", "))?,
        }
        Ok(())
    }

    // public method to be called when function is over
    pub(crate) fn finish(&mut self) -> Result<()> {
        debug_assert!(self.pending.is_empty());
        if !self.stack.is_empty() {
            Self::print_return(self.out, &self.stack)?;
        }
        Ok(())
    }
}

fn op_name(op: &Operator) -> String {
    let s = format!("{op:?}");
    let end = s.find(|c: char| !c.is_alphanumeric()).unwrap_or(s.len());
    s[..end].to_owned()
}

pub(crate) fn const_literal(op: &Operator<'_>) -> Result<String> {
    use Operator::*;
    Ok(match op {
        I32Const { value } => format!("i32{{{}u}}", *value as u32),
        I64Const { value } => format!("i64{{{}u}}", *value as u64),
        F32Const { value } => format!("std::bit_cast<f32>(i32{{{:#010x}u}})", value.bits()),
        F64Const { value } => format!("std::bit_cast<f64>(i64{{{:#018x}u}})", value.bits()),
        _ => panic!("const_literal called on non-numeric Wasm operator"),
    })
}
