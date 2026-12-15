#!/usr/bin/env python3
"""Assemble WebAssembly text (a subset of WAT) into a binary module.

Usage:
  wat2wasm.py prog.wat -o prog.wasm   write the module
  wat2wasm.py prog.wat --base64       print it as base64, to paste into
                                      glaze's `wasm load`
  wat2wasm.py --samples               rebuild user/apps/wasm/samples/*.wasm from the .wat
  wat2wasm.py --check                 exit 1 if any user/apps/wasm/samples/*.wasm is stale

Python 3, stdlib only. It covers what kiln's wasm runtime runs: integer
code (i32, i64), functions, imports, one memory, globals, data segments
and exports. Instructions may be flat (`local.get $n`) or folded
(`(i32.add (local.get 0) (i32.const 1))`), including folded `block`,
`loop` and `if` with `(then ...)` and `(else ...)`. Names (`$x`) work for
functions, locals, globals, types and labels.
"""

import base64
import pathlib
import re
import sys

I32, I64 = 0x7F, 0x7E
VALTYPES = {"i32": I32, "i64": I64}

# Instructions without immediates.
SIMPLE = {
    "unreachable": 0x00, "nop": 0x01, "return": 0x0F, "drop": 0x1A, "select": 0x1B,
    "i32.eqz": 0x45, "i32.eq": 0x46, "i32.ne": 0x47, "i32.lt_s": 0x48, "i32.lt_u": 0x49,
    "i32.gt_s": 0x4A, "i32.gt_u": 0x4B, "i32.le_s": 0x4C, "i32.le_u": 0x4D, "i32.ge_s": 0x4E,
    "i32.ge_u": 0x4F,
    "i64.eqz": 0x50, "i64.eq": 0x51, "i64.ne": 0x52, "i64.lt_s": 0x53, "i64.lt_u": 0x54,
    "i64.gt_s": 0x55, "i64.gt_u": 0x56, "i64.le_s": 0x57, "i64.le_u": 0x58, "i64.ge_s": 0x59,
    "i64.ge_u": 0x5A,
    "i32.clz": 0x67, "i32.ctz": 0x68, "i32.popcnt": 0x69, "i32.add": 0x6A, "i32.sub": 0x6B,
    "i32.mul": 0x6C, "i32.div_s": 0x6D, "i32.div_u": 0x6E, "i32.rem_s": 0x6F, "i32.rem_u": 0x70,
    "i32.and": 0x71, "i32.or": 0x72, "i32.xor": 0x73, "i32.shl": 0x74, "i32.shr_s": 0x75,
    "i32.shr_u": 0x76, "i32.rotl": 0x77, "i32.rotr": 0x78,
    "i64.clz": 0x79, "i64.ctz": 0x7A, "i64.popcnt": 0x7B, "i64.add": 0x7C, "i64.sub": 0x7D,
    "i64.mul": 0x7E, "i64.div_s": 0x7F, "i64.div_u": 0x80, "i64.rem_s": 0x81, "i64.rem_u": 0x82,
    "i64.and": 0x83, "i64.or": 0x84, "i64.xor": 0x85, "i64.shl": 0x86, "i64.shr_s": 0x87,
    "i64.shr_u": 0x88, "i64.rotl": 0x89, "i64.rotr": 0x8A,
    "i32.wrap_i64": 0xA7, "i64.extend_i32_s": 0xAC, "i64.extend_i32_u": 0xAD,
    "i32.extend8_s": 0xC0, "i32.extend16_s": 0xC1, "i64.extend8_s": 0xC2,
    "i64.extend16_s": 0xC3, "i64.extend32_s": 0xC4,
}
# Loads and stores: opcode and natural alignment (log2).
MEMORY = {
    "i32.load": (0x28, 2), "i64.load": (0x29, 3), "i32.load8_s": (0x2C, 0), "i32.load8_u": (0x2D, 0),
    "i32.load16_s": (0x2E, 1), "i32.load16_u": (0x2F, 1), "i64.load8_s": (0x30, 0),
    "i64.load8_u": (0x31, 0), "i64.load16_s": (0x32, 1), "i64.load16_u": (0x33, 1),
    "i64.load32_s": (0x34, 2), "i64.load32_u": (0x35, 2), "i32.store": (0x36, 2),
    "i64.store": (0x37, 3), "i32.store8": (0x3A, 0), "i32.store16": (0x3B, 1),
    "i64.store8": (0x3C, 0), "i64.store16": (0x3D, 1), "i64.store32": (0x3E, 2),
}
BLOCKS = {"block": 0x02, "loop": 0x03, "if": 0x04}


class WatError(Exception):
    pass


# --- s-expressions ---------------------------------------------------------

TOKEN = re.compile(r'\s+|;;[^\n]*|\(;.*?;\)|(\()|(\))|("(?:[^"\\]|\\.)*")|([^\s()";]+)', re.S)


def parse(text):
    stack, cur, pos = [], [], 0
    while pos < len(text):
        m = TOKEN.match(text, pos)
        if not m:
            raise WatError(f"bad character at offset {pos}: {text[pos:pos + 10]!r}")
        pos = m.end()
        if m[1]:
            stack.append(cur)
            cur = []
        elif m[2]:
            if not stack:
                raise WatError("unbalanced ')'")
            done, cur = cur, stack.pop()
            cur.append(done)
        elif m[3]:
            cur.append(Str(unescape(m[3][1:-1])))
        elif m[4]:
            cur.append(m[4])
    if stack:
        raise WatError("unbalanced '('")
    return cur


class Str(bytes):
    pass


def unescape(s):
    out, i = bytearray(), 0
    while i < len(s):
        c = s[i]
        if c != "\\":
            out += c.encode()
            i += 1
            continue
        n = s[i + 1]
        simple = {"n": 10, "t": 9, "r": 13, '"': 34, "'": 39, "\\": 92}
        if n in simple:
            out.append(simple[n])
            i += 2
        else:
            out.append(int(s[i + 1 : i + 3], 16))
            i += 3
    return bytes(out)


# --- encoding --------------------------------------------------------------


def uleb(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        out.append(b | (0x80 if n else 0))
        if not n:
            return bytes(out)


def sleb(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        done = (n == 0 and not b & 0x40) or (n == -1 and b & 0x40)
        out.append(b | (0 if done else 0x80))
        if done:
            return bytes(out)


def vec(items):
    return uleb(len(items)) + b"".join(items)


def name(s):
    return uleb(len(s)) + s


def integer(tok, bits):
    v = int(tok.replace("_", ""), 0)
    if not -(1 << (bits - 1)) <= v < (1 << bits):
        raise WatError(f"{tok} doesn't fit in i{bits}")
    if v >= 1 << (bits - 1):
        v -= 1 << bits
    return v


def is_list(x, head=None):
    return isinstance(x, list) and x and (head is None or x[0] == head)


# --- module ----------------------------------------------------------------


class Module:
    def __init__(self, fields):
        self.types = []  # (params, results)
        self.type_names = {}
        self.imports = []  # (module, name, type index)
        self.funcs = []  # dicts for defined functions
        self.func_names = {}
        self.globals = []  # (type, mutable, init bytes)
        self.global_names = {}
        self.memory = None
        self.exports = []  # (name, kind, index)
        self.data = []
        self.start = None
        # Two passes: names first (functions may call ones defined later).
        for f in fields:
            if is_list(f, "type"):
                self.add_type(f)
        for f in fields:
            if is_list(f, "import"):
                self.add_import(f)
        for f in fields:
            if is_list(f, "func"):
                self.declare_func(f)
            elif is_list(f, "global"):
                self.add_global(f)
            elif is_list(f, "memory"):
                self.add_memory(f)
        for f in fields:
            head = f[0] if is_list(f) else None
            if head == "export":
                kind, ref = f[2][0], f[2][1]
                if kind != "func":
                    raise WatError(f"can only export functions, not {kind}")
                self.exports.append((f[1], 0, self.func_index(ref)))
            elif head == "data":
                self.add_data(f)
            elif head == "start":
                self.start = self.func_index(f[1])
            elif head not in ("type", "import", "func", "global", "memory"):
                raise WatError(f"unsupported module field {head!r}")
        for fn in self.funcs:
            self.compile_func(fn)

    def type_index(self, params, results):
        sig = (tuple(params), tuple(results))
        if sig not in self.types:
            self.types.append(sig)
        return self.types.index(sig)

    def add_type(self, f):
        rest = f[1:]
        tname = rest.pop(0) if rest and isinstance(rest[0], str) and rest[0].startswith("$") else None
        params, results, _ = self.signature(rest[0][1:])
        idx = len(self.types)
        self.types.append((tuple(params), tuple(results)))
        if tname:
            self.type_names[tname] = idx

    def signature(self, items):
        """Parse (param ...) (result ...) [(local ...)]; returns params,
        results, param names, and the remaining items."""
        params, results, names = [], [], []
        i = 0
        while i < len(items) and is_list(items[i]) and items[i][0] in ("param", "result", "type"):
            it = items[i]
            if it[0] == "type":
                p, r = self.types[self.type_names.get(it[1], None) if it[1].startswith("$") else int(it[1])]
                params += p
                results += r
                names += [None] * len(p)
            elif it[0] == "param":
                if len(it) == 3 and it[1].startswith("$"):
                    names.append(it[1])
                    params.append(VALTYPES[it[2]])
                else:
                    for t in it[1:]:
                        names.append(None)
                        params.append(VALTYPES[t])
            else:
                results += [VALTYPES[t] for t in it[1:]]
            i += 1
        self._rest = items[i:]
        return params, results, names

    def add_import(self, f):
        mod, nm, desc = f[1], f[2], f[3]
        if desc[0] != "func":
            raise WatError("only function imports are supported")
        rest = desc[1:]
        fname = rest.pop(0) if rest and isinstance(rest[0], str) and rest[0].startswith("$") else None
        params, results, _ = self.signature(rest)
        if fname:
            self.func_names[fname] = len(self.imports)
        self.imports.append((mod, nm, self.type_index(params, results)))

    def declare_func(self, f):
        rest = f[1:]
        fname = rest.pop(0) if rest and isinstance(rest[0], str) and rest[0].startswith("$") else None
        idx = len(self.imports) + len(self.funcs)
        while rest and is_list(rest[0], "export"):
            self.exports.append((rest.pop(0)[1], 0, idx))
        params, results, pnames = self.signature(rest)
        rest = self._rest
        locals_, lnames = [], list(pnames)
        while rest and is_list(rest[0], "local"):
            it = rest.pop(0)
            if len(it) == 3 and it[1].startswith("$"):
                lnames.append(it[1])
                locals_.append(VALTYPES[it[2]])
            else:
                for t in it[1:]:
                    lnames.append(None)
                    locals_.append(VALTYPES[t])
        if fname:
            self.func_names[fname] = idx
        self.funcs.append({"name": fname or f"#{idx}", "type": self.type_index(params, results),
                           "results": results, "locals": locals_, "local_names": lnames, "body": rest})

    def add_global(self, f):
        rest = f[1:]
        gname = rest.pop(0) if isinstance(rest[0], str) and rest[0].startswith("$") else None
        t = rest[0]
        mut = is_list(t, "mut")
        vt = VALTYPES[t[1] if mut else t]
        init = rest[1]
        if not is_list(init) or init[0] not in ("i32.const", "i64.const"):
            raise WatError("a global's initializer must be a constant")
        code = bytes([0x41 if init[0] == "i32.const" else 0x42]) + sleb(integer(init[1], 32 if vt == I32 else 64))
        if gname:
            self.global_names[gname] = len(self.globals)
        self.globals.append((vt, mut, code + b"\x0B"))

    def add_memory(self, f):
        rest = f[1:]
        if rest and isinstance(rest[0], str) and rest[0].startswith("$"):
            rest = rest[1:]
        while rest and is_list(rest[0], "export"):
            raise WatError("can only export functions")
        nums = [int(x) for x in rest]
        self.memory = nums

    def add_data(self, f):
        offset = f[1]
        if not is_list(offset, "i32.const"):
            raise WatError("a data segment's offset must be (i32.const n)")
        body = b"".join(bytes(s) for s in f[2:])
        self.data.append((integer(offset[1], 32), body))

    def func_index(self, ref):
        if ref.startswith("$"):
            if ref not in self.func_names:
                raise WatError(f"unknown function {ref}")
            return self.func_names[ref]
        return int(ref)

    # --- function bodies ---

    def compile_func(self, fn):
        self.fn = fn
        self.labels = []
        code = bytearray()
        self.emit_seq(fn["body"], code)
        code.append(0x0B)
        groups = []
        for t in fn["locals"]:
            if groups and groups[-1][1] == t:
                groups[-1][0] += 1
            else:
                groups.append([1, t])
        fn["code"] = vec([uleb(n) + bytes([t]) for n, t in groups]) + bytes(code)

    def emit_seq(self, items, out):
        """Emit a sequence of instructions, flat tokens or folded lists."""
        i = 0
        while i < len(items):
            it = items[i]
            if isinstance(it, list):
                self.emit_folded(it, out)
                i += 1
                continue
            op = it
            i += 1
            if op in BLOCKS:
                label = None
                if i < len(items) and isinstance(items[i], str) and items[i].startswith("$"):
                    label = items[i]
                    i += 1
                bt = 0x40
                if i < len(items) and is_list(items[i], "result"):
                    bt = VALTYPES[items[i][1]]
                    i += 1
                out += bytes([BLOCKS[op], bt])
                self.labels.append(label)
            elif op == "else":
                out.append(0x05)
            elif op == "end":
                out.append(0x0B)
                self.labels.pop()
            elif op in MEMORY:
                imm = []
                while i < len(items) and isinstance(items[i], str) and "=" in items[i]:
                    imm.append(items[i])
                    i += 1
                self.emit_memory(op, imm, out)
            elif op == "br_table":
                refs = []
                while i < len(items) and isinstance(items[i], str) and (items[i].startswith("$") or items[i].isdigit()):
                    refs.append(items[i])
                    i += 1
                self.emit_br_table(refs, out)
            else:
                n = self.immediates(op)
                self.emit_op(op, items[i : i + n], out)
                i += n

    def immediates(self, op):
        if op in ("br", "br_if", "call", "local.get", "local.set", "local.tee", "global.get",
                  "global.set", "i32.const", "i64.const"):
            return 1
        if op in ("memory.size", "memory.grow") or op in SIMPLE:
            return 0
        raise WatError(f"unknown or unsupported instruction {op!r} in {self.fn['name']}")

    def emit_op(self, op, args, out):
        if op in SIMPLE:
            out.append(SIMPLE[op])
        elif op in ("br", "br_if"):
            out.append(0x0C if op == "br" else 0x0D)
            out += uleb(self.label_depth(args[0]))
        elif op == "call":
            out.append(0x10)
            out += uleb(self.func_index(args[0]))
        elif op.startswith("local."):
            out.append({"local.get": 0x20, "local.set": 0x21, "local.tee": 0x22}[op])
            out += uleb(self.local_index(args[0]))
        elif op.startswith("global."):
            out.append(0x23 if op == "global.get" else 0x24)
            ref = args[0]
            out += uleb(self.global_names[ref] if ref.startswith("$") else int(ref))
        elif op in ("i32.const", "i64.const"):
            out.append(0x41 if op == "i32.const" else 0x42)
            out += sleb(integer(args[0], 32 if op == "i32.const" else 64))
        elif op in ("memory.size", "memory.grow"):
            out += bytes([0x3F if op == "memory.size" else 0x40, 0])
        else:
            raise WatError(f"internal: {op}")

    def label_depth(self, ref):
        if ref.startswith("$"):
            for depth, l in enumerate(reversed(self.labels)):
                if l == ref:
                    return depth
            raise WatError(f"unknown label {ref} in {self.fn['name']}")
        return int(ref)

    def local_index(self, ref):
        if ref.startswith("$"):
            if ref not in self.fn["local_names"]:
                raise WatError(f"unknown local {ref} in {self.fn['name']}")
            return self.fn["local_names"].index(ref)
        return int(ref)

    def emit_folded(self, it, out):
        op, args = it[0], it[1:]
        if op in BLOCKS:
            label = None
            if args and isinstance(args[0], str) and args[0].startswith("$"):
                label, args = args[0], args[1:]
            bt = 0x40
            if args and is_list(args[0], "result"):
                bt, args = VALTYPES[args[0][1]], args[1:]
            if op == "if":
                # Condition first, then (then ...) and maybe (else ...).
                conds = [a for a in args if not (is_list(a, "then") or is_list(a, "else"))]
                self.emit_seq(conds, out)
                out += bytes([0x04, bt])
                self.labels.append(label)
                for a in args:
                    if is_list(a, "then"):
                        self.emit_seq(a[1:], out)
                    elif is_list(a, "else"):
                        out.append(0x05)
                        self.emit_seq(a[1:], out)
            else:
                out += bytes([BLOCKS[op], bt])
                self.labels.append(label)
                self.emit_seq(args, out)
            out.append(0x0B)
            self.labels.pop()
            return
        if op in MEMORY:
            imm = [a for a in args if isinstance(a, str)]
            self.emit_seq([a for a in args if isinstance(a, list)], out)
            self.emit_memory(op, imm, out)
            return
        if op == "br_table":
            refs = [a for a in args if isinstance(a, str)]
            self.emit_seq([a for a in args if isinstance(a, list)], out)
            self.emit_br_table(refs, out)
            return
        n = self.immediates(op)
        self.emit_seq(args[n:], out)
        self.emit_op(op, args[:n], out)

    def emit_memory(self, op, imm, out):
        code, align = MEMORY[op]
        offset = 0
        for a in imm:
            if a.startswith("offset="):
                offset = int(a[7:], 0)
            elif a.startswith("align="):
                align = int(a[6:], 0).bit_length() - 1
            else:
                raise WatError(f"bad memory immediate {a!r}")
        out.append(code)
        out += uleb(align) + uleb(offset)

    def emit_br_table(self, refs, out):
        out.append(0x0E)
        depths = [self.label_depth(r) for r in refs]
        out += uleb(len(depths) - 1) + b"".join(uleb(d) for d in depths)

    # --- output ---

    def encode(self):
        def section(sid, body):
            return bytes([sid]) + uleb(len(body)) + body

        out = b"\0asm\x01\0\0\0"
        out += section(1, vec([b"\x60" + vec([bytes([t]) for t in p]) + vec([bytes([t]) for t in r])
                              for p, r in self.types]))
        if self.imports:
            out += section(2, vec([name(m) + name(n) + b"\x00" + uleb(t) for m, n, t in self.imports]))
        out += section(3, vec([uleb(f["type"]) for f in self.funcs]))
        if self.memory is not None:
            lim = self.memory
            out += section(5, vec([(b"\x01" + uleb(lim[0]) + uleb(lim[1])) if len(lim) > 1 else (b"\x00" + uleb(lim[0]))]))
        if self.globals:
            out += section(6, vec([bytes([t, int(m)]) + init for t, m, init in self.globals]))
        if self.exports:
            out += section(7, vec([name(n) + bytes([k]) + uleb(i) for n, k, i in self.exports]))
        if self.start is not None:
            out += section(8, uleb(self.start))
        out += section(10, vec([vec_bytes(f["code"]) for f in self.funcs]))
        if self.data:
            out += section(11, vec([b"\x00\x41" + sleb(o) + b"\x0B" + vec_bytes(d) for o, d in self.data]))
        return out


def vec_bytes(b):
    return uleb(len(b)) + b


def assemble(text):
    top = parse(text)
    if len(top) != 1 or not is_list(top[0], "module"):
        raise WatError("expected one (module ...)")
    return Module(top[0][1:]).encode()


SAMPLES = pathlib.Path(__file__).resolve().parent.parent / "user" / "apps" / "wasm" / "samples"


def main():
    args = sys.argv[1:]
    if args in (["--samples"], ["--check"]):
        stale = []
        wats = sorted(SAMPLES.glob("*.wat"))
        if not wats:
            sys.exit(f"no samples in {SAMPLES}")
        for wat in wats:
            wasm = wat.with_suffix(".wasm")
            data = assemble(wat.read_text())
            if args == ["--check"]:
                if not wasm.exists() or wasm.read_bytes() != data:
                    stale.append(wasm.name)
            else:
                wasm.write_bytes(data)
                print(f"{wasm.relative_to(SAMPLES.parent.parent)}: {len(data)} bytes")
        if stale:
            sys.exit(f"stale (run tools/wat2wasm.py --samples): {', '.join(stale)}")
        return
    if not args or args[0].startswith("-"):
        sys.exit(__doc__)
    try:
        data = assemble(pathlib.Path(args[0]).read_text())
    except WatError as e:
        sys.exit(f"{args[0]}: {e}")
    if "--base64" in args:
        print(base64.b64encode(data).decode())
    elif "-o" in args:
        pathlib.Path(args[args.index("-o") + 1]).write_bytes(data)
    else:
        sys.exit("give -o file or --base64")


if __name__ == "__main__":
    main()
