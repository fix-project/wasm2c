use std::io::{self, Write};

const INDENT_WIDTH: usize = 2;
// inspired by wasmprinter to reasonably clamp maximum nesting size to save file space
const MAX_INDENT_DEPTH: usize = 50;
// copy prefixes from buffer of spaces since we have maximum cap
const SPACES: &[u8] = &[b' '; MAX_INDENT_DEPTH * INDENT_WIDTH];

pub(crate) struct IndentWriter<W> {
    out: W,
    depth: usize,
    line_start: bool, // track whether writer is at beginning of the line
}

impl<W> IndentWriter<W> {
    pub fn new(out: W) -> Self {
        Self {
            out,
            depth: 0,
            line_start: true,
        }
    }

    pub fn indent(&mut self) {
        self.depth += 1;
    }

    pub fn dedent(&mut self) {
        self.depth -= 1;
    }
}

impl<W: Write> Write for IndentWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // get first line when buffer has multiple lines
        let Some(line) = buf.split_inclusive(|&b| b == b'\n').next() else {
            return Ok(0);
        };

        // write indentation at start of non-empty line according to clamped depth
        if self.line_start && line != b"\n" {
            let width = self.depth.min(MAX_INDENT_DEPTH) * INDENT_WIDTH;
            self.out.write_all(&SPACES[..width])?;
            self.line_start = false;
        }

        let written = self.out.write(line)?;
        if line[..written].ends_with(b"\n") {
            self.line_start = true;
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

#[test]
fn indent_nonempty_lines() -> io::Result<()> {
    let mut bytes = Vec::new();
    let mut out = IndentWriter::new(&mut bytes);
    writeln!(out, "class C {{")?;
    out.indent();
    write!(out, "i32 f(")?;
    writeln!(out, "i32 x);\n\nvoid g();")?;
    out.dedent();
    writeln!(out, "}};")?;

    assert_eq!(bytes, b"class C {\n  i32 f(i32 x);\n\n  void g();\n};\n");
    Ok(())
}
