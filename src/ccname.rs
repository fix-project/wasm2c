use std::fmt::{Display, Formatter, Result, Write};

// name from wasm file (any UTF-8)
pub(crate) type WasmName<'a> = &'a str;

// types of names
pub(crate) enum CCName<'a> {
    Class(WasmName<'a>),
    Export(WasmName<'a>),
    Import(WasmName<'a>),
    Func(u32, Option<WasmName<'a>>),
    Global(u32, Option<WasmName<'a>>),
    Memory(u32, Option<WasmName<'a>>),
    Table(u32, Option<WasmName<'a>>),
    Local(u32, Option<WasmName<'a>>),
    Stack(usize),
    Data(usize),
    Elem(usize),
}

impl Display for CCName<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            CCName::Class(name) => write!(f, "module_{}", mangle(name)),
            CCName::Export(name) => write!(f, "export_{}", mangle(name)),
            CCName::Import(name) => write!(f, "imported_{}", mangle(name)),

            CCName::Func(i, Some(name)) => write!(f, "func{i}_{}", mangle(name)),
            CCName::Func(i, None) => write!(f, "func{i}"),

            CCName::Global(i, Some(name)) => write!(f, "global{i}_{}", mangle(name)),
            CCName::Global(i, None) => write!(f, "global{i}"),

            CCName::Memory(i, Some(name)) => write!(f, "memory{i}_{}", mangle(name)),
            CCName::Memory(i, None) => write!(f, "memory{i}"),

            CCName::Table(i, Some(name)) => write!(f, "table{i}_{}", mangle(name)),
            CCName::Table(i, None) => write!(f, "table{i}"),

            CCName::Local(i, Some(name)) => write!(f, "local{i}_{}", mangle(name)),
            CCName::Local(i, None) => write!(f, "local{i}"),
            CCName::Stack(i) => write!(f, "s{i}"),
            CCName::Data(i) => write!(f, "data{i}"),
            CCName::Elem(i) => write!(f, "elem{i}"),
        }
    }
}

// MANGLE
// mostly follows wabt (desc pasted below)

// Name mangling transforms arbitrary Wasm names into "safe" C++ names
// in a deterministic way. To avoid collisions, distinct Wasm names must be
// transformed into distinct C++ names.
//
// The rules implemented here are:
// 1) any hex digit (0-9, A-F) that follows the sequence "0x"
//    is escaped
// 2) any underscore at the beginning, at the end, or following another
//    underscore, is escaped
// 3) otherwise, any alphanumeric character (or underscore) is kept as-is,
//    and any other character is escaped
//
// "Escaped" means the character is represented with the sequence "0xAB",
// where A B are hex digits (0-9, A-F) representing the character's
// numeric value.
fn mangle(name: WasmName) -> String {
    // tracks the format of a hex digit
    #[derive(PartialEq, Eq)]
    enum HexState {
        None,
        Zero,
        ZeroX,
    }

    let bytes = name.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut state = HexState::None;
    let mut last_was_underscore = false;

    for (i, &ch) in bytes.iter().enumerate() {
        // RULE 1
        // any hex digit (0-9, A-F) that follows the sequence "0x" is escaped
        let is_hex = state == HexState::ZeroX && ch.is_ascii_hexdigit();

        // track hex digit
        state = match (state, ch) {
            (HexState::Zero, b'x') => HexState::ZeroX,
            (_, b'0') => HexState::Zero,
            _ => HexState::None,
        };

        // RULE 2
        // bad_underscore = this is _ AND (this is start / this is end / last was underscore)
        // i.e. underscore at start, underscore at end, or double underscore
        let is_bad_underscore =
            ch == b'_' && (i == 0 || i == bytes.len() - 1 || last_was_underscore);

        // RULE 3
        // characters that are not alphanumeric or a valid underscore is escaped
        let is_valid_ch = ch.is_ascii_alphanumeric() || ch == b'_';

        // ESCAPE
        if is_hex || is_bad_underscore || !is_valid_ch {
            // escaped version of the character
            write!(out, "0x{ch:02X}").unwrap();
            state = HexState::None;
            last_was_underscore = false;
        }
        // VALID
        else {
            out.push(ch as char);
            last_was_underscore = ch == b'_';
        }
    }

    out
}
