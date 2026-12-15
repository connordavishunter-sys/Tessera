//! Output elsewhere than the console: `a | b | c` through the filter
//! servers, `cmd > file` and `cmd >> file`, and `cat` of typed lines.

use crate::*;

/// `cat`: copy typed lines to my output until ^C.
pub(crate) fn cat() {
    console::write(b"(type lines, ^C to end)\n");
    let mut line = [0u8; 128];
    while let Some(n) = read_line(&mut line) {
        let Ok(text) = core::str::from_utf8(&line[..n]) else { continue };
        println!("{}", text);
    }
}

/// `<command> | <filter> [args] | ...`: run a glaze command with its
/// output going through a chain of filter servers, the last of which writes
/// to the console.
///
/// glaze wires the chain from the end: it CONNECTs the last filter to a copy
/// of its console handle without POWER, each earlier filter to a copy of the
/// next filter's handle without WIRE (so no filter can rewire another), and
/// passes each stage its arguments. Then it OPENs the first stage, which
/// opens the rest, points its own output at the first stage, runs the
/// command, and ENDs the stream, which flushes every stage in turn.
pub(crate) fn pipeline(line: &str) {
    let mut segs = line.split('|').map(str::trim);
    let source = segs.next().unwrap_or("");
    let mut stages: [(u64, &str, &str); MAX_STAGES] = [(0, "", ""); MAX_STAGES];
    let mut n = 0;
    // Handles to services the name server gave me, closed at the end.
    let mut looked_up = Looked { h: [0; MAX_STAGES], n: 0 };
    let mut segs = segs.peekable();
    while let Some(seg) = segs.next() {
        let (name, args) = seg.split_once(' ').map_or((seg, ""), |(a, b)| (a, b.trim()));
        if name == "console" && segs.peek().is_none() {
            break; // the console is where a pipeline ends anyway
        }
        if n == MAX_STAGES {
            println!("pipeline: at most {} stages", MAX_STAGES);
            return;
        }
        if stages[..n].iter().any(|s| s.1 == name) {
            println!("pipeline: each filter can appear once (there is one '{}' server)", name);
            return;
        }
        let h = match FILTERS.iter().find(|&&f| f == name) {
            Some(&f) => handle(f),
            // Not one of mine: a pipe service someone registered.
            None => match lookup(name) {
                Ok((h, p)) if PROTOCOLS[p as usize].name == "pipe" => {
                    looked_up.h[looked_up.n] = h;
                    looked_up.n += 1;
                    h
                }
                Ok((h, _)) => {
                    handle_close(h);
                    println!("pipeline: '{}' is not a filter", name);
                    return;
                }
                Err(_) => {
                    println!("pipeline: '{}' is not a filter (there are upper, rev, grep, wc, and pipe services in 'names')", name);
                    return;
                }
            },
        };
        stages[n] = (h, name, args);
        n += 1;
    }
    if source.is_empty() || n == 0 {
        println!("usage: <command> | <filter> [args] [| <filter> ...]");
        return;
    }

    // Wire from the last stage back to the first. The last one writes to my
    // output: the console (without POWER), or a file I redirected to.
    let mut down = output_copy();
    for i in (0..n).rev() {
        let (h, name, args) = stages[i];
        let r = proto::pipe::connect(h, down, args.as_bytes());
        handle_close(down); // the filter has its own copy now
        if let Err(e) = r {
            println!("pipeline: connecting {}: {}", name, e.name());
            return;
        }
        down = if i > 0 { handle_dup(h, R_CALL | R_GRANT) } else { 0 };
        if is_err(down) {
            println!("pipeline: {}", err_name(down));
            return;
        }
    }

    let first = stages[0];
    if let Err(e) = proto::pipe::open(first.0) {
        println!("pipeline: opening {}: {}", first.1, e.name());
        end_stream(first.0);
        return;
    }
    let prev = console::set_output(first.0);
    run(source);
    let err = console::output_error();
    console::set_output(prev);
    let end = end_stream(first.0);
    let err = if err != 0 { err } else { end };
    if err != 0 {
        println!("pipeline: {} (state of my {} handle now {})", err_name(err), first.1, handle_state(first.0));
    }
}

pub(crate) const MAX_STAGES: usize = 8;

/// Handles closed when a pipeline is done with them.
pub(crate) struct Looked {
    h: [u64; MAX_STAGES],
    n: usize,
}

impl Drop for Looked {
    fn drop(&mut self) {
        for &h in &self.h[..self.n] {
            handle_close(h);
        }
    }
}

/// A copy of my output handle to give another task, able to take WRITE
/// and nothing more: the console without POWER, a pipe without WIRE (no
/// rewiring my pipeline), or a file with the fs WRITE right (APPEND needs
/// it). Those are all bit 8, so it goes by the handle's protocol.
pub(crate) fn output_copy() -> u64 {
    let out = console::output();
    let mut hi = HandleInfo::default();
    handle_info(out, &mut hi);
    let file = hi.protocol.starts_with(b"fs\0");
    handle_dup(out, R_CALL | R_GRANT | if file { proto::fs::R_WRITE } else { 0 })
}

/// END the stream through `h`; returns the first error.
pub(crate) fn end_stream(h: u64) -> u64 {
    match proto::pipe::end(h) {
        Ok(()) => 0,
        Err(e) => e.code,
    }
}

/// `cmd > file`, `cmd >> file`: the command's output goes to the file.
pub(crate) fn redirect(line: &str) {
    let at = line.rfind('>').unwrap();
    let append = line[..at].ends_with('>');
    let cmd = line[..if append { at - 1 } else { at }].trim();
    let path = line[at + 1..].trim();
    if cmd.is_empty() || path.is_empty() || path.contains(' ') {
        println!("usage: <command> > <file>  or  <command> >> <file>");
        return;
    }
    let flags = proto::fs::CREATE | if append { 0 } else { proto::fs::TRUNC };
    let (h, _) = match open(path, true, flags) {
        Ok(x) => x,
        Err(e) => return fs_err(">", path, e),
    };
    let prev = console::set_output(h);
    run(cmd);
    let err = console::output_error();
    console::set_output(prev);
    handle_close(h);
    if err != 0 {
        fs_err(">", path, proto::Error::new(err));
    }
}
