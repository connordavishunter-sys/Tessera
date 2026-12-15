//! The wasm runtime server: runs WebAssembly modules sent to it at run time.
//!
//! A client sends a module in pieces (BEGIN, CHUNK...) and then RUNs one of
//! its exported functions (`proto::wasm::PROTOCOL`). The server checks the module, sets
//! up its linear memory, globals and data, and interprets the function. What
//! the module prints goes through the handle passed with RUN, so its output
//! can go to the console or into a pipeline.
//!
//! The module is sandboxed twice over. It runs in this server's address
//! space, so the worst it could do is crash this server (which the kernel
//! would restart). And the interpreter itself never lets it: every load and
//! store is checked against linear memory, the value, label and call stacks
//! are bounded, and each RUN has fuel, a budget of instructions, so a module
//! that loops forever just stops. Any of those ends the RUN with a trap
//! (`E_TRAP`), and the server goes on to the next request.
//!
//! What it runs: WebAssembly 1.0 integer code (i32 and i64, all the integer
//! instructions, the sign-extension operators), functions, one memory of up
//! to `MAX_PAGES` 64 KiB pages, globals, data segments, a start function, and
//! two host functions a module may import: `env.print(ptr, len)` and
//! `env.print_i64(v)`. Floating point, tables (`call_indirect`), multiple
//! results and the later proposals are refused when the module is checked.
//! There is no heap in kiln's user space, so everything has a fixed size.
#![no_std]
#![no_main]

use core::fmt::Write;
use ulib::*;

ulib::entry!(main);

const MAX_TYPES: usize = 64;
const MAX_FUNCS: usize = 1024;
const MAX_GLOBALS: usize = 64;
const MAX_BLOCKS: usize = 4096;
const MAX_PAGES: usize = 4;
const PAGE: usize = 65536;
const STACK: usize = 8192;
const LOCALS: usize = 16384;
const LABELS: usize = 2048;
/// Call depth.
const FRAMES: usize = 512;

/// `Fail::Bad` position for an error that isn't at a byte of the module.
const NOWHERE: usize = usize::MAX;

const HOST_PRINT: u8 = 1;
const HOST_PRINT_I64: u8 = 2;

#[derive(Clone, Copy, Default)]
struct FuncType {
    params: u8,
    results: u8,
    /// 0x7F (i32) or 0x7E (i64), if there is a result.
    result_ty: u8,
}

#[derive(Clone, Copy, Default)]
struct Func {
    ty: u16,
    /// 0 for a function defined in the module, else the host function.
    host: u8,
    /// Locals declared in the body (besides the parameters).
    nlocals: u32,
    /// The first instruction, and the end of the body.
    code: u32,
    end: u32,
}

/// Where a block, loop or if starts (at its opcode), its `else` (0: none)
/// and its `end`.
#[derive(Clone, Copy, Default)]
struct Block {
    start: u32,
    else_: u32,
    end: u32,
}

/// What the check of a module found, so it isn't parsed again on each RUN.
struct Module {
    checked: bool,
    types: [FuncType; MAX_TYPES],
    ntypes: usize,
    funcs: [Func; MAX_FUNCS],
    nfuncs: usize,
    nimports: usize,
    global_init: [u64; MAX_GLOBALS],
    nglobals: usize,
    has_memory: bool,
    mem_min: usize,
    mem_max: usize,
    /// Byte ranges of the export and data sections (0..0: none).
    exports: (usize, usize),
    data: (usize, usize),
    start: Option<usize>,
    blocks: [Block; MAX_BLOCKS],
    nblocks: usize,
}

#[derive(Clone, Copy, Default)]
struct Label {
    /// Where a branch to it goes: after the `end` of a block or if, the
    /// start of a loop's body.
    cont: u32,
    /// The value stack height when it was entered.
    height: u32,
    /// How many values a branch to it carries.
    arity: u8,
    is_loop: bool,
}

#[derive(Clone, Copy, Default)]
struct Frame {
    func: u32,
    ret_pc: u32,
    locals: u32,
    labels: u32,
    stack: u32,
}

/// The state of a running module.
struct Machine {
    mem: [u8; MAX_PAGES * PAGE],
    pages: usize,
    globals: [u64; MAX_GLOBALS],
    stack: [u64; STACK],
    sp: usize,
    locals: [u64; LOCALS],
    lp: usize,
    labels: [Label; LABELS],
    nl: usize,
    frames: [Frame; FRAMES],
    nf: usize,
    fuel: u64,
    /// Output waiting to be written, the handle it goes to, and the first
    /// error writing it.
    out: Message,
    out_h: u64,
    out_err: u64,
}

/// Why a module can't run, or stopped.
#[derive(Clone, Copy)]
enum Fail {
    /// The module is malformed or uses something the runtime lacks.
    Bad(&'static str, usize),
    Trap(u64),
}

use self::Fail::{Bad, Trap};

type R<T> = Result<T, Fail>;

// ---------------------------------------------------------------------------
// Reading the binary format
// ---------------------------------------------------------------------------

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
    end: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8], pos: usize, end: usize) -> Self {
        Reader { b, pos, end }
    }
    fn done(&self) -> bool {
        self.pos >= self.end
    }
    fn byte(&mut self) -> R<u8> {
        if self.pos >= self.end {
            return Err(Bad("unexpected end", self.pos));
        }
        self.pos += 1;
        Ok(self.b[self.pos - 1])
    }
    fn uleb(&mut self) -> R<u64> {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let b = self.byte()?;
            if shift >= 64 {
                return Err(Bad("integer too long", self.pos));
            }
            v |= ((b & 0x7F) as u64) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
    }
    fn u32(&mut self) -> R<usize> {
        let v = self.uleb()?;
        if v > u32::MAX as u64 {
            return Err(Bad("integer too large", self.pos));
        }
        Ok(v as usize)
    }
    fn sleb(&mut self) -> R<i64> {
        let (mut v, mut shift) = (0i64, 0);
        loop {
            let b = self.byte()?;
            if shift >= 64 {
                return Err(Bad("integer too long", self.pos));
            }
            v |= ((b & 0x7F) as i64) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                if shift < 64 && b & 0x40 != 0 {
                    v |= -1i64 << shift;
                }
                return Ok(v);
            }
        }
    }
    fn name(&mut self) -> R<&'a [u8]> {
        let n = self.u32()?;
        if self.pos + n > self.end {
            return Err(Bad("name runs past its section", self.pos));
        }
        self.pos += n;
        Ok(&self.b[self.pos - n..self.pos])
    }
    fn valtype(&mut self) -> R<u8> {
        match self.byte()? {
            t @ (0x7F | 0x7E) => Ok(t),
            0x7D | 0x7C => Err(Bad("floating point is not supported", self.pos - 1)),
            _ => Err(Bad("unknown value type", self.pos - 1)),
        }
    }
}

// ---------------------------------------------------------------------------
// Checking a module
// ---------------------------------------------------------------------------

fn check(b: &[u8], m: &mut Module) -> R<()> {
    m.checked = false;
    m.ntypes = 0;
    m.nfuncs = 0;
    m.nimports = 0;
    m.nglobals = 0;
    m.has_memory = false;
    m.mem_min = 0;
    m.mem_max = 0;
    m.exports = (0, 0);
    m.data = (0, 0);
    m.start = None;
    m.nblocks = 0;
    if b.len() < 8 || &b[..4] != b"\0asm" {
        return Err(Bad("not a WebAssembly module (no \\0asm header)", 0));
    }
    if b[4..8] != [1, 0, 0, 0] {
        return Err(Bad("unsupported version", 4));
    }
    let mut r = Reader::new(b, 8, b.len());
    let mut ndefined = None;
    while !r.done() {
        let id = r.byte()?;
        let size = r.u32()?;
        let start = r.pos;
        let end = start + size;
        if end > b.len() {
            return Err(Bad("section runs past the end of the module", start));
        }
        let mut s = Reader::new(b, start, end);
        match id {
            0 | 12 => {} // custom, data count
            1 => {
                let n = s.u32()?;
                if n > MAX_TYPES {
                    return Err(Bad("too many types", start));
                }
                for i in 0..n {
                    if s.byte()? != 0x60 {
                        return Err(Bad("bad function type", s.pos - 1));
                    }
                    let np = s.u32()?;
                    for _ in 0..np {
                        s.valtype()?;
                    }
                    let nr = s.u32()?;
                    if nr > 1 {
                        return Err(Bad("multiple results are not supported", s.pos));
                    }
                    let result_ty = if nr == 1 { s.valtype()? } else { 0 };
                    if np > 255 {
                        return Err(Bad("too many parameters", s.pos));
                    }
                    m.types[i] = FuncType { params: np as u8, results: nr as u8, result_ty };
                }
                m.ntypes = n;
            }
            2 => {
                let n = s.u32()?;
                for _ in 0..n {
                    let module = s.name()?;
                    let field = s.name()?;
                    let at = s.pos;
                    if s.byte()? != 0 {
                        return Err(Bad("only function imports are supported", at));
                    }
                    let ty = s.u32()?;
                    let t = *m.types[..m.ntypes].get(ty).ok_or(Bad("bad type index", at))?;
                    let (host, params) = match (module, field) {
                        (b"env", b"print") => (HOST_PRINT, 2),
                        (b"env", b"print_i64") => (HOST_PRINT_I64, 1),
                        _ => return Err(Bad("unknown import (there are env.print and env.print_i64)", at)),
                    };
                    if t.params != params || t.results != 0 {
                        return Err(Bad("an import has the wrong type", at));
                    }
                    if m.nfuncs == MAX_FUNCS {
                        return Err(Bad("too many functions", at));
                    }
                    m.funcs[m.nfuncs] = Func { ty: ty as u16, host, ..Func::default() };
                    m.nfuncs += 1;
                }
                m.nimports = m.nfuncs;
            }
            3 => {
                let n = s.u32()?;
                if m.nfuncs + n > MAX_FUNCS {
                    return Err(Bad("too many functions", start));
                }
                for _ in 0..n {
                    let ty = s.u32()?;
                    if ty >= m.ntypes {
                        return Err(Bad("bad type index", s.pos));
                    }
                    m.funcs[m.nfuncs] = Func { ty: ty as u16, ..Func::default() };
                    m.nfuncs += 1;
                }
                ndefined = Some(n);
            }
            4 => return Err(Bad("tables are not supported", start)),
            5 => {
                let n = s.u32()?;
                if n > 1 {
                    return Err(Bad("only one memory is supported", start));
                }
                if n == 1 {
                    let flags = s.byte()?;
                    let min = s.u32()?;
                    let max = if flags & 1 != 0 { s.u32()? } else { MAX_PAGES };
                    if min > MAX_PAGES {
                        return Err(Bad("the module needs more memory than the runtime gives (4 pages)", start));
                    }
                    m.has_memory = true;
                    m.mem_min = min;
                    m.mem_max = max.clamp(min, MAX_PAGES);
                }
            }
            6 => {
                let n = s.u32()?;
                if n > MAX_GLOBALS {
                    return Err(Bad("too many globals", start));
                }
                for i in 0..n {
                    let ty = s.valtype()?;
                    s.byte()?; // mutability: the runtime doesn't check it
                    let at = s.pos;
                    let v = match (s.byte()?, ty) {
                        (0x41, 0x7F) => s.sleb()? as u32 as u64,
                        (0x42, 0x7E) => s.sleb()? as u64,
                        _ => return Err(Bad("a global's initializer must be a constant of its type", at)),
                    };
                    if s.byte()? != 0x0B {
                        return Err(Bad("a global's initializer must be a constant", at));
                    }
                    m.global_init[i] = v;
                }
                m.nglobals = n;
            }
            7 => {
                let n = s.u32()?;
                for _ in 0..n {
                    s.name()?;
                    s.byte()?;
                    s.u32()?;
                }
                m.exports = (start, end);
            }
            8 => m.start = Some(s.u32()?),
            9 => return Err(Bad("element segments are not supported", start)),
            10 => {
                let n = s.u32()?;
                if Some(n) != ndefined {
                    return Err(Bad("the code section doesn't match the function section", start));
                }
                for i in 0..n {
                    let size = s.u32()?;
                    let body_end = s.pos + size;
                    if body_end > end {
                        return Err(Bad("function body runs past its section", s.pos));
                    }
                    let mut nlocals = 0usize;
                    let groups = s.u32()?;
                    for _ in 0..groups {
                        nlocals += s.u32()?;
                        s.valtype()?;
                    }
                    if nlocals > LOCALS {
                        return Err(Bad("too many locals", s.pos));
                    }
                    let f = &mut m.funcs[m.nimports + i];
                    f.nlocals = nlocals as u32;
                    f.code = s.pos as u32;
                    f.end = body_end as u32;
                    let (code, nfuncs, nglobals) = (s.pos, m.nfuncs, m.nglobals);
                    scan_body(b, code, body_end, nfuncs, nglobals, &mut m.blocks, &mut m.nblocks)?;
                    s.pos = body_end;
                }
            }
            11 => {
                let n = s.u32()?;
                for _ in 0..n {
                    let at = s.pos;
                    if s.u32()? != 0 || s.byte()? != 0x41 {
                        return Err(Bad("only active data segments with an i32.const offset are supported", at));
                    }
                    let off = s.sleb()? as u32 as usize;
                    if s.byte()? != 0x0B {
                        return Err(Bad("bad data segment offset", at));
                    }
                    let len = s.u32()?;
                    if s.pos + len > end {
                        return Err(Bad("data segment runs past its section", at));
                    }
                    if off + len > m.mem_min * PAGE {
                        return Err(Bad("data segment outside memory", at));
                    }
                    s.pos += len;
                }
                m.data = (start, end);
            }
            _ => return Err(Bad("unknown section", start - 1)),
        }
        r.pos = end;
    }
    if ndefined.is_none() && m.nfuncs > m.nimports {
        return Err(Bad("missing code section", b.len()));
    }
    if m.start.is_some_and(|f| f >= m.nfuncs) {
        return Err(Bad("bad start function", b.len()));
    }
    m.checked = true;
    Ok(())
}

/// Check that a function body decodes, and record where its blocks start,
/// branch (`else`) and end. Branch targets and stack use are checked when it
/// runs.
fn scan_body(
    b: &[u8],
    code: usize,
    end: usize,
    nfuncs: usize,
    nglobals: usize,
    blocks: &mut [Block; MAX_BLOCKS],
    nblocks: &mut usize,
) -> R<()> {
    let mut r = Reader::new(b, code, end);
    let mut open = [0usize; 256];
    let mut depth = 0;
    loop {
        let at = r.pos;
        let op = r.byte()?;
        match op {
            0x00 | 0x01 | 0x0F | 0x1A | 0x1B | 0x45..=0x5A | 0x67..=0x8A | 0xA7 | 0xAC | 0xAD | 0xC0..=0xC4 => {}
            0x02..=0x04 => {
                match r.byte()? {
                    0x40 | 0x7F | 0x7E => {}
                    0x7D | 0x7C => return Err(Bad("floating point is not supported", r.pos - 1)),
                    _ => return Err(Bad("block types with parameters are not supported", r.pos - 1)),
                }
                if *nblocks == MAX_BLOCKS || depth == open.len() {
                    return Err(Bad("too many blocks", at));
                }
                blocks[*nblocks] = Block { start: at as u32, else_: 0, end: 0 };
                open[depth] = *nblocks;
                *nblocks += 1;
                depth += 1;
            }
            0x05 => {
                if depth == 0 || b[blocks[open[depth - 1]].start as usize] != 0x04 {
                    return Err(Bad("else without if", at));
                }
                blocks[open[depth - 1]].else_ = at as u32;
            }
            0x0B => {
                if depth == 0 {
                    if r.pos != end {
                        return Err(Bad("code after the end of a function", r.pos));
                    }
                    return Ok(());
                }
                depth -= 1;
                blocks[open[depth]].end = at as u32;
            }
            0x0C | 0x0D | 0x20..=0x22 => {
                r.u32()?;
            }
            0x0E => {
                let n = r.u32()?;
                for _ in 0..=n {
                    r.u32()?;
                }
            }
            0x10 => {
                if r.u32()? >= nfuncs {
                    return Err(Bad("call to a function that doesn't exist", at));
                }
            }
            0x11 => return Err(Bad("call_indirect is not supported", at)),
            0x23 | 0x24 => {
                if r.u32()? >= nglobals {
                    return Err(Bad("global that doesn't exist", at));
                }
            }
            0x2A | 0x2B | 0x38 | 0x39 => return Err(Bad("floating point is not supported", at)),
            0x28..=0x3E => {
                r.u32()?;
                r.u32()?;
            }
            0x3F | 0x40 => {
                r.byte()?;
            }
            0x41 | 0x42 => {
                r.sleb()?;
            }
            0x43 | 0x44 | 0x5B..=0x66 | 0x8B..=0xBF => return Err(Bad("floating point is not supported", at)),
            0xFC => return Err(Bad("bulk memory and saturating conversions are not supported", at)),
            _ => return Err(Bad("unknown instruction", at)),
        }
    }
}

// ---------------------------------------------------------------------------
// Running
// ---------------------------------------------------------------------------

impl Machine {
    fn push(&mut self, v: u64) -> R<()> {
        if self.sp == STACK {
            return Err(Trap(proto::wasm::TRAP_STACK));
        }
        self.stack[self.sp] = v;
        self.sp += 1;
        Ok(())
    }

    fn pop(&mut self) -> R<u64> {
        if self.sp == 0 {
            return Err(Bad("value stack underflow", NOWHERE));
        }
        self.sp -= 1;
        Ok(self.stack[self.sp])
    }

    fn pop32(&mut self) -> R<u32> {
        Ok(self.pop()? as u32)
    }

    /// The `n` bytes at `base + offset` in linear memory.
    fn addr(&self, base: u32, offset: usize, n: usize) -> R<usize> {
        let a = base as usize + offset;
        if a + n > self.pages * PAGE {
            return Err(Trap(proto::wasm::TRAP_MEMORY));
        }
        Ok(a)
    }

    fn load(&mut self, offset: usize, n: usize) -> R<u64> {
        let base = self.pop32()?;
        let a = self.addr(base, offset, n)?;
        let mut v = [0u8; 8];
        v[..n].copy_from_slice(&self.mem[a..a + n]);
        Ok(u64::from_le_bytes(v))
    }

    fn store(&mut self, offset: usize, n: usize) -> R<()> {
        let v = self.pop()?;
        let base = self.pop32()?;
        let a = self.addr(base, offset, n)?;
        self.mem[a..a + n].copy_from_slice(&v.to_le_bytes()[..n]);
        Ok(())
    }

    fn emit(&mut self, bytes: &[u8]) {
        for &c in bytes {
            if self.out.len as usize == MSG_DATA {
                self.flush();
            }
            self.out.data[self.out.len as usize] = c;
            self.out.len += 1;
        }
    }

    fn flush(&mut self) {
        if self.out.len == 0 || self.out_h == 0 {
            self.out.len = 0;
            return;
        }
        if let Err(e) = proto::console::write(self.out_h, self.out.bytes()) {
            if self.out_err == 0 {
                self.out_err = e.code;
            }
        }
        self.out.len = 0;
    }

    fn host(&mut self, which: u8) -> R<()> {
        match which {
            HOST_PRINT => {
                let len = self.pop32()? as usize;
                let ptr = self.pop32()?;
                let a = self.addr(ptr, 0, len)?;
                let mut chunk = [0u8; 64];
                let mut done = 0;
                while done < len {
                    let n = (len - done).min(chunk.len());
                    chunk[..n].copy_from_slice(&self.mem[a + done..a + done + n]);
                    self.emit(&chunk[..n]);
                    done += n;
                }
            }
            _ => {
                let v = self.pop()? as i64;
                let mut b = Buf::new();
                let _ = write!(b, "{}", v);
                let (bytes, n) = (b.b, b.n);
                self.emit(&bytes[..n]);
            }
        }
        Ok(())
    }

    /// Enter function `f` (its arguments are on the stack), returning to
    /// `ret_pc`. Host functions run at once; returns whether `f` was one.
    fn enter(&mut self, m: &Module, f: usize, ret_pc: usize) -> R<bool> {
        let func = m.funcs[f];
        if func.host != 0 {
            self.host(func.host)?;
            return Ok(true);
        }
        let ty = m.types[func.ty as usize];
        let (np, nl) = (ty.params as usize, func.nlocals as usize);
        if self.nf == FRAMES || self.nl == LABELS || self.lp + np + nl > LOCALS {
            return Err(Trap(proto::wasm::TRAP_STACK));
        }
        if self.sp < np {
            return Err(Bad("value stack underflow", NOWHERE));
        }
        let base = self.lp;
        self.sp -= np;
        self.locals[base..base + np].copy_from_slice(&self.stack[self.sp..self.sp + np]);
        self.locals[base + np..base + np + nl].fill(0);
        self.lp += np + nl;
        self.frames[self.nf] =
            Frame { func: f as u32, ret_pc: ret_pc as u32, locals: base as u32, labels: self.nl as u32, stack: self.sp as u32 };
        self.nf += 1;
        // The function body is a block: branching to it returns.
        self.labels[self.nl] = Label { cont: func.end, height: self.sp as u32, arity: ty.results, is_loop: false };
        self.nl += 1;
        Ok(false)
    }

    /// Return from the current function. Returns where to go on, or None if
    /// that was the outermost call.
    fn leave(&mut self, m: &Module) -> R<Option<usize>> {
        let fr = self.frames[self.nf - 1];
        let n = m.types[m.funcs[fr.func as usize].ty as usize].results as usize;
        if self.sp < fr.stack as usize + n {
            return Err(Bad("value stack underflow", NOWHERE));
        }
        let to = fr.stack as usize;
        self.stack.copy_within(self.sp - n..self.sp, to);
        self.sp = to + n;
        self.nl = fr.labels as usize;
        self.lp = fr.locals as usize;
        self.nf -= 1;
        Ok(if self.nf == 0 { None } else { Some(fr.ret_pc as usize) })
    }

    /// Branch to the label `depth` levels out. Returns where to go on, or
    /// None if that returned from the outermost call.
    fn branch(&mut self, m: &Module, depth: usize) -> R<Option<usize>> {
        let base = self.frames[self.nf - 1].labels as usize;
        if depth >= self.nl - base {
            return Err(Bad("branch to a label that doesn't exist", NOWHERE));
        }
        let t = self.nl - 1 - depth;
        if t == base {
            return self.leave(m);
        }
        let l = self.labels[t];
        let n = if l.is_loop { 0 } else { l.arity as usize };
        if self.sp < l.height as usize + n {
            return Err(Bad("value stack underflow", NOWHERE));
        }
        self.stack.copy_within(self.sp - n..self.sp, l.height as usize);
        self.sp = l.height as usize + n;
        self.nl = if l.is_loop { t + 1 } else { t };
        Ok(Some(l.cont as usize))
    }

    fn block_at(m: &Module, pc: usize) -> R<Block> {
        let blocks = &m.blocks[..m.nblocks];
        match blocks.binary_search_by_key(&(pc as u32), |b| b.start) {
            Ok(i) => Ok(blocks[i]),
            Err(_) => Err(Bad("internal: unknown block", pc)),
        }
    }

    /// Run function `f` with `args` to completion. Returns its result, if
    /// it has one.
    fn run(&mut self, m: &Module, b: &[u8], f: usize, args: &[u64]) -> R<Option<u64>> {
        self.sp = 0;
        self.lp = 0;
        self.nl = 0;
        self.nf = 0;
        for &a in args {
            self.push(a)?;
        }
        if self.enter(m, f, 0)? {
            return Ok(None);
        }
        let mut pc = m.funcs[f].code as usize;
        loop {
            if self.fuel == 0 {
                return Err(Trap(proto::wasm::TRAP_FUEL));
            }
            self.fuel -= 1;
            let end = m.funcs[self.frames[self.nf - 1].func as usize].end as usize;
            let mut r = Reader::new(b, pc, end);
            let at = pc;
            let op = r.byte()?;
            let mut next = None;
            macro_rules! bin32 {
                ($f:expr) => {{
                    let y = self.pop32()?;
                    let x = self.pop32()?;
                    let f: fn(u32, u32) -> u32 = $f;
                    self.push(f(x, y) as u64)?;
                }};
            }
            macro_rules! bin64 {
                ($f:expr) => {{
                    let y = self.pop()?;
                    let x = self.pop()?;
                    let f: fn(u64, u64) -> u64 = $f;
                    self.push(f(x, y))?;
                }};
            }
            macro_rules! cmp32 {
                ($f:expr) => {{
                    let y = self.pop32()?;
                    let x = self.pop32()?;
                    let f: fn(u32, u32) -> bool = $f;
                    self.push(f(x, y) as u64)?;
                }};
            }
            macro_rules! cmp64 {
                ($f:expr) => {{
                    let y = self.pop()?;
                    let x = self.pop()?;
                    let f: fn(u64, u64) -> bool = $f;
                    self.push(f(x, y) as u64)?;
                }};
            }
            match op {
                0x00 => return Err(Trap(proto::wasm::TRAP_UNREACHABLE)),
                0x01 => {}
                0x02 | 0x03 => {
                    let bt = r.byte()?;
                    let blk = Self::block_at(m, at)?;
                    if self.nl == LABELS {
                        return Err(Trap(proto::wasm::TRAP_STACK));
                    }
                    self.labels[self.nl] = if op == 0x02 {
                        Label { cont: blk.end + 1, height: self.sp as u32, arity: (bt != 0x40) as u8, is_loop: false }
                    } else {
                        Label { cont: r.pos as u32, height: self.sp as u32, arity: 0, is_loop: true }
                    };
                    self.nl += 1;
                }
                0x04 => {
                    let bt = r.byte()?;
                    let blk = Self::block_at(m, at)?;
                    let cond = self.pop32()?;
                    if cond != 0 || blk.else_ != 0 {
                        if self.nl == LABELS {
                            return Err(Trap(proto::wasm::TRAP_STACK));
                        }
                        let arity = (bt != 0x40) as u8;
                        self.labels[self.nl] = Label { cont: blk.end + 1, height: self.sp as u32, arity, is_loop: false };
                        self.nl += 1;
                        if cond == 0 {
                            next = Some(blk.else_ as usize + 1);
                        }
                    } else {
                        next = Some(blk.end as usize + 1);
                    }
                }
                0x05 => {
                    // The end of an if's "then": skip the else.
                    self.nl -= 1;
                    next = Some(self.labels[self.nl].cont as usize);
                }
                0x0B => {
                    if self.nl - 1 == self.frames[self.nf - 1].labels as usize {
                        match self.leave(m)? {
                            Some(p) => next = Some(p),
                            None => break,
                        }
                    } else {
                        self.nl -= 1;
                    }
                }
                0x0C => match self.branch(m, r.u32()?)? {
                    Some(p) => next = Some(p),
                    None => break,
                },
                0x0D => {
                    let depth = r.u32()?;
                    if self.pop32()? != 0 {
                        match self.branch(m, depth)? {
                            Some(p) => next = Some(p),
                            None => break,
                        }
                    }
                }
                0x0E => {
                    let n = r.u32()?;
                    let i = (self.pop32()? as usize).min(n);
                    let mut depth = 0;
                    for _ in 0..=i {
                        depth = r.u32()?;
                    }
                    match self.branch(m, depth)? {
                        Some(p) => next = Some(p),
                        None => break,
                    }
                }
                0x0F => match self.leave(m)? {
                    Some(p) => next = Some(p),
                    None => break,
                },
                0x10 => {
                    let f = r.u32()?;
                    if !self.enter(m, f, r.pos)? {
                        next = Some(m.funcs[f].code as usize);
                    }
                }
                0x1A => {
                    self.pop()?;
                }
                0x1B => {
                    let c = self.pop32()?;
                    let y = self.pop()?;
                    let x = self.pop()?;
                    self.push(if c != 0 { x } else { y })?;
                }
                0x20 => {
                    let i = self.frames[self.nf - 1].locals as usize + r.u32()?;
                    if i >= self.lp {
                        return Err(Bad("local that doesn't exist", at));
                    }
                    self.push(self.locals[i])?;
                }
                0x21 | 0x22 => {
                    let i = self.frames[self.nf - 1].locals as usize + r.u32()?;
                    if i >= self.lp {
                        return Err(Bad("local that doesn't exist", at));
                    }
                    let v = self.pop()?;
                    self.locals[i] = v;
                    if op == 0x22 {
                        self.push(v)?;
                    }
                }
                0x23 => {
                    let i = r.u32()?;
                    self.push(self.globals[i])?;
                }
                0x24 => {
                    let i = r.u32()?;
                    self.globals[i] = self.pop()?;
                }
                0x28..=0x3E => {
                    r.u32()?; // alignment: a hint
                    let off = r.u32()?;
                    match op {
                        0x28 => {
                            let v = self.load(off, 4)?;
                            self.push(v)?
                        }
                        0x29 => {
                            let v = self.load(off, 8)?;
                            self.push(v)?
                        }
                        0x2C => {
                            let v = self.load(off, 1)? as u8 as i8 as i32 as u32;
                            self.push(v as u64)?
                        }
                        0x2D => {
                            let v = self.load(off, 1)?;
                            self.push(v)?
                        }
                        0x2E => {
                            let v = self.load(off, 2)? as u16 as i16 as i32 as u32;
                            self.push(v as u64)?
                        }
                        0x2F => {
                            let v = self.load(off, 2)?;
                            self.push(v)?
                        }
                        0x30 => {
                            let v = self.load(off, 1)? as u8 as i8 as i64;
                            self.push(v as u64)?
                        }
                        0x31 => {
                            let v = self.load(off, 1)?;
                            self.push(v)?
                        }
                        0x32 => {
                            let v = self.load(off, 2)? as u16 as i16 as i64;
                            self.push(v as u64)?
                        }
                        0x33 => {
                            let v = self.load(off, 2)?;
                            self.push(v)?
                        }
                        0x34 => {
                            let v = self.load(off, 4)? as u32 as i32 as i64;
                            self.push(v as u64)?
                        }
                        0x35 => {
                            let v = self.load(off, 4)?;
                            self.push(v)?
                        }
                        0x36 | 0x3E => self.store(off, 4)?,
                        0x37 => self.store(off, 8)?,
                        0x3A | 0x3C => self.store(off, 1)?,
                        0x3B | 0x3D => self.store(off, 2)?,
                        _ => return Err(Bad("floating point is not supported", at)),
                    }
                }
                0x3F => {
                    r.byte()?;
                    self.push(self.pages as u64)?;
                }
                0x40 => {
                    r.byte()?;
                    let delta = self.pop32()? as usize;
                    let max = if m.has_memory { m.mem_max } else { 0 };
                    if self.pages + delta <= max {
                        let old = self.pages;
                        self.mem[old * PAGE..(old + delta) * PAGE].fill(0);
                        self.pages += delta;
                        self.push(old as u64)?;
                    } else {
                        self.push(u32::MAX as u64)?;
                    }
                }
                0x41 => {
                    let v = r.sleb()? as u32;
                    self.push(v as u64)?;
                }
                0x42 => {
                    let v = r.sleb()?;
                    self.push(v as u64)?;
                }
                0x45 => {
                    let x = self.pop32()?;
                    self.push((x == 0) as u64)?;
                }
                0x46 => cmp32!(|x, y| x == y),
                0x47 => cmp32!(|x, y| x != y),
                0x48 => cmp32!(|x, y| (x as i32) < (y as i32)),
                0x49 => cmp32!(|x, y| x < y),
                0x4A => cmp32!(|x, y| (x as i32) > (y as i32)),
                0x4B => cmp32!(|x, y| x > y),
                0x4C => cmp32!(|x, y| (x as i32) <= (y as i32)),
                0x4D => cmp32!(|x, y| x <= y),
                0x4E => cmp32!(|x, y| (x as i32) >= (y as i32)),
                0x4F => cmp32!(|x, y| x >= y),
                0x50 => {
                    let x = self.pop()?;
                    self.push((x == 0) as u64)?;
                }
                0x51 => cmp64!(|x, y| x == y),
                0x52 => cmp64!(|x, y| x != y),
                0x53 => cmp64!(|x, y| (x as i64) < (y as i64)),
                0x54 => cmp64!(|x, y| x < y),
                0x55 => cmp64!(|x, y| (x as i64) > (y as i64)),
                0x56 => cmp64!(|x, y| x > y),
                0x57 => cmp64!(|x, y| (x as i64) <= (y as i64)),
                0x58 => cmp64!(|x, y| x <= y),
                0x59 => cmp64!(|x, y| (x as i64) >= (y as i64)),
                0x5A => cmp64!(|x, y| x >= y),
                0x67 => {
                    let x = self.pop32()?;
                    self.push(x.leading_zeros() as u64)?;
                }
                0x68 => {
                    let x = self.pop32()?;
                    self.push(x.trailing_zeros() as u64)?;
                }
                0x69 => {
                    let x = self.pop32()?;
                    self.push(x.count_ones() as u64)?;
                }
                0x6A => bin32!(|x, y| x.wrapping_add(y)),
                0x6B => bin32!(|x, y| x.wrapping_sub(y)),
                0x6C => bin32!(|x, y| x.wrapping_mul(y)),
                0x6D..=0x70 => {
                    let y = self.pop32()?;
                    let x = self.pop32()?;
                    if y == 0 {
                        return Err(Trap(proto::wasm::TRAP_DIV_ZERO));
                    }
                    let v = match op {
                        0x6D => {
                            if x as i32 == i32::MIN && y as i32 == -1 {
                                return Err(Trap(proto::wasm::TRAP_OVERFLOW));
                            }
                            ((x as i32) / (y as i32)) as u32
                        }
                        0x6E => x / y,
                        0x6F => (x as i32).wrapping_rem(y as i32) as u32,
                        _ => x % y,
                    };
                    self.push(v as u64)?;
                }
                0x71 => bin32!(|x, y| x & y),
                0x72 => bin32!(|x, y| x | y),
                0x73 => bin32!(|x, y| x ^ y),
                0x74 => bin32!(|x, y| x.wrapping_shl(y)),
                0x75 => bin32!(|x, y| (x as i32).wrapping_shr(y) as u32),
                0x76 => bin32!(|x, y| x.wrapping_shr(y)),
                0x77 => bin32!(|x, y| x.rotate_left(y % 32)),
                0x78 => bin32!(|x, y| x.rotate_right(y % 32)),
                0x79 => {
                    let x = self.pop()?;
                    self.push(x.leading_zeros() as u64)?;
                }
                0x7A => {
                    let x = self.pop()?;
                    self.push(x.trailing_zeros() as u64)?;
                }
                0x7B => {
                    let x = self.pop()?;
                    self.push(x.count_ones() as u64)?;
                }
                0x7C => bin64!(|x, y| x.wrapping_add(y)),
                0x7D => bin64!(|x, y| x.wrapping_sub(y)),
                0x7E => bin64!(|x, y| x.wrapping_mul(y)),
                0x7F..=0x82 => {
                    let y = self.pop()?;
                    let x = self.pop()?;
                    if y == 0 {
                        return Err(Trap(proto::wasm::TRAP_DIV_ZERO));
                    }
                    let v = match op {
                        0x7F => {
                            if x as i64 == i64::MIN && y as i64 == -1 {
                                return Err(Trap(proto::wasm::TRAP_OVERFLOW));
                            }
                            ((x as i64) / (y as i64)) as u64
                        }
                        0x80 => x / y,
                        0x81 => (x as i64).wrapping_rem(y as i64) as u64,
                        _ => x % y,
                    };
                    self.push(v)?;
                }
                0x83 => bin64!(|x, y| x & y),
                0x84 => bin64!(|x, y| x | y),
                0x85 => bin64!(|x, y| x ^ y),
                0x86 => bin64!(|x, y| x.wrapping_shl(y as u32)),
                0x87 => bin64!(|x, y| (x as i64).wrapping_shr(y as u32) as u64),
                0x88 => bin64!(|x, y| x.wrapping_shr(y as u32)),
                0x89 => bin64!(|x, y| x.rotate_left((y % 64) as u32)),
                0x8A => bin64!(|x, y| x.rotate_right((y % 64) as u32)),
                0xA7 => {
                    let x = self.pop32()?;
                    self.push(x as u64)?;
                }
                0xAC => {
                    let x = self.pop32()?;
                    self.push(x as i32 as i64 as u64)?;
                }
                0xAD => {
                    let x = self.pop32()?;
                    self.push(x as u64)?;
                }
                0xC0 => {
                    let x = self.pop32()?;
                    self.push(x as u8 as i8 as i32 as u32 as u64)?;
                }
                0xC1 => {
                    let x = self.pop32()?;
                    self.push(x as u16 as i16 as i32 as u32 as u64)?;
                }
                0xC2 => {
                    let x = self.pop()?;
                    self.push(x as u8 as i8 as i64 as u64)?;
                }
                0xC3 => {
                    let x = self.pop()?;
                    self.push(x as u16 as i16 as i64 as u64)?;
                }
                0xC4 => {
                    let x = self.pop()?;
                    self.push(x as u32 as i32 as i64 as u64)?;
                }
                _ => return Err(Bad("unknown instruction", at)),
            }
            pc = next.unwrap_or(r.pos);
        }
        let ty = m.types[m.funcs[f].ty as usize];
        Ok(if ty.results == 1 { Some(self.stack[0]) } else { None })
    }

    /// Fresh memory, globals and data for a RUN.
    fn instantiate(&mut self, m: &Module, b: &[u8]) -> R<()> {
        self.pages = if m.has_memory { m.mem_min } else { 0 };
        self.mem[..self.pages * PAGE].fill(0);
        self.globals[..m.nglobals].copy_from_slice(&m.global_init[..m.nglobals]);
        let (start, end) = m.data;
        if start < end {
            let mut s = Reader::new(b, start, end);
            for _ in 0..s.u32()? {
                s.u32()?;
                s.byte()?;
                let off = s.sleb()? as u32 as usize;
                s.byte()?;
                let len = s.u32()?;
                self.mem[off..off + len].copy_from_slice(&b[s.pos..s.pos + len]);
                s.pos += len;
            }
        }
        Ok(())
    }
}

/// The exported function called `name`.
fn export(m: &Module, b: &[u8], name: &[u8]) -> Option<usize> {
    let (start, end) = m.exports;
    if start >= end {
        return None;
    }
    let mut s = Reader::new(b, start, end);
    for _ in 0..s.u32().ok()? {
        let n = s.name().ok()?;
        let kind = s.byte().ok()?;
        let idx = s.u32().ok()?;
        if kind == 0 && n == name && idx < m.nfuncs {
            return Some(idx);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// The server
// ---------------------------------------------------------------------------

struct Buf {
    b: [u8; MSG_DATA],
    n: usize,
}

impl Buf {
    fn new() -> Self {
        Buf { b: [0; MSG_DATA], n: 0 }
    }
}

impl Write for Buf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &c in s.as_bytes() {
            if self.n < self.b.len() {
                self.b[self.n] = c;
                self.n += 1;
            }
        }
        Ok(())
    }
}

fn trap_name(t: u64) -> &'static str {
    match t {
        proto::wasm::TRAP_UNREACHABLE => "unreachable executed",
        proto::wasm::TRAP_MEMORY => "out-of-bounds memory access",
        proto::wasm::TRAP_DIV_ZERO => "integer divide by zero",
        proto::wasm::TRAP_OVERFLOW => "integer overflow",
        proto::wasm::TRAP_FUEL => "out of fuel (it ran too long)",
        proto::wasm::TRAP_STACK => "call stack exhausted",
        _ => "trap",
    }
}

static mut BYTES: [u8; proto::wasm::MAX_MODULE] = [0; proto::wasm::MAX_MODULE];
static mut MODULE: Module = Module {
    checked: false,
    types: [FuncType { params: 0, results: 0, result_ty: 0 }; MAX_TYPES],
    ntypes: 0,
    funcs: [Func { ty: 0, host: 0, nlocals: 0, code: 0, end: 0 }; MAX_FUNCS],
    nfuncs: 0,
    nimports: 0,
    global_init: [0; MAX_GLOBALS],
    nglobals: 0,
    has_memory: false,
    mem_min: 0,
    mem_max: 0,
    exports: (0, 0),
    data: (0, 0),
    start: None,
    blocks: [Block { start: 0, else_: 0, end: 0 }; MAX_BLOCKS],
    nblocks: 0,
};
static mut MACHINE: Machine = Machine {
    mem: [0; MAX_PAGES * PAGE],
    pages: 0,
    globals: [0; MAX_GLOBALS],
    stack: [0; STACK],
    sp: 0,
    locals: [0; LOCALS],
    lp: 0,
    labels: [Label { cont: 0, height: 0, arity: 0, is_loop: false }; LABELS],
    nl: 0,
    frames: [Frame { func: 0, ret_pc: 0, locals: 0, labels: 0, stack: 0 }; FRAMES],
    nf: 0,
    fuel: 0,
    out: Message::new(0), // all zero, so the machine is in .bss (`run` sets it)
    out_h: 0,
    out_err: 0,
};

fn main() {
    // This task is the only user of these, and it is single-threaded.
    let (bytes, module, mach) = unsafe { (&mut *(&raw mut BYTES), &mut *(&raw mut MODULE), &mut *(&raw mut MACHINE)) };
    let mut len = 0usize;
    let mut m = Message::new(0);
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) || r == 0 {
            continue; // only calls come here
        }
        let out = m.handles[0] as u64;
        let mut reply_msg = Message::new(0);
        match m.label {
            proto::wasm::BEGIN => {
                len = 0;
                module.checked = false;
            }
            proto::wasm::CHUNK => {
                let data = m.bytes();
                if len + data.len() > proto::wasm::MAX_MODULE {
                    reply_msg.label = E_NOSPACE;
                    let mut b = Buf::new();
                    let _ = write!(b, "a module can be at most {} bytes", proto::wasm::MAX_MODULE);
                    reply_msg.set_bytes(&b.b[..b.n]);
                } else {
                    bytes[len..len + data.len()].copy_from_slice(data);
                    len += data.len();
                    module.checked = false;
                }
            }
            proto::wasm::RUN => {
                let name = if m.bytes().is_empty() { b"main".as_slice() } else { m.bytes() };
                let mut nm = [0u8; MSG_DATA];
                let nlen = name.len();
                nm[..nlen].copy_from_slice(name);
                let result = run(bytes, len, module, mach, &nm[..nlen], &m, out);
                let mut b = Buf::new();
                match result {
                    Ok((v, ty)) => {
                        let fuel = if m.args[0] == 0 { proto::wasm::FUEL } else { m.args[0] };
                        let result = v.map(|v| (v, ty as u8));
                        proto::wasm::Ran { result, fuel: fuel - mach.fuel }.put(&mut reply_msg);
                        if mach.out_err != 0 {
                            reply_msg.label = mach.out_err;
                            let _ = write!(b, "writing its output failed: {}", err_name(mach.out_err));
                        }
                    }
                    Err(Bad(why, at)) => {
                        reply_msg.label = E_INVAL;
                        let _ = write!(b, "bad module: {}", why);
                        if at != NOWHERE {
                            let _ = write!(b, " (at byte {})", at);
                        }
                    }
                    Err(Trap(t)) => {
                        reply_msg.label = E_TRAP;
                        reply_msg.args[0] = t;
                        let _ = write!(b, "trap: {}", trap_name(t));
                    }
                }
                reply_msg.set_bytes(&b.b[..b.n]);
            }
            _ => reply_msg.label = E_INVAL,
        }
        // The output handle was for this request only.
        for &h in m.handles.iter().filter(|&&h| h != 0) {
            handle_close(h as u64);
        }
        reply(r, &reply_msg);
    }
}

/// Check the module if it hasn't been, then run export `name` with the
/// arguments and fuel in `req`, printing through `out`.
fn run(bytes: &[u8], len: usize, module: &mut Module, mach: &mut Machine, name: &[u8], req: &Message, out: u64) -> R<(Option<u64>, u8)> {
    let b = &bytes[..len];
    if !module.checked {
        check(b, module)?;
    }
    let Some(f) = export(module, b, name) else {
        return Err(Bad("no exported function by that name", NOWHERE));
    };
    mach.out.len = 0;
    mach.out_h = out;
    mach.out_err = 0;
    // A pipe takes text only in a session of our own: open it (which joins
    // the stream the client opened).
    let mut hi = HandleInfo::default();
    if out != 0 && handle_info(out, &mut hi) == 0 && hi.protocol.starts_with(b"pipe\0") {
        if let Err(e) = proto::pipe::open(out) {
            mach.out_err = e.code;
            mach.out_h = 0;
        }
    }
    mach.fuel = if req.args[0] == 0 { proto::wasm::FUEL } else { req.args[0] };
    mach.instantiate(module, b)?;
    let result = (|| {
        if let Some(s) = module.start {
            mach.run(module, b, s, &[])?;
        }
        // Up to three arguments; any other parameters are 0.
        let ty = module.types[module.funcs[f].ty as usize];
        let mut args = [0u64; 256];
        args[..3].copy_from_slice(&req.args[1..4]);
        let v = mach.run(module, b, f, &args[..ty.params as usize])?;
        Ok((v, ty.result_ty))
    })();
    mach.flush();
    mach.out_h = 0;
    result
}
