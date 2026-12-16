//! trace: show the IPC the kernel records on the endpoints glaze may trace.

use crate::*;

/// The handles glaze traces through, and each one's read cursor.
pub(crate) const NT: usize = 15;
/// Each one's handle name, and the name it is shown and picked by.
pub(crate) const TRACED: [(&str, &str); NT] = [
    ("console", "console"),
    ("ping", "ping"),
    ("upper", "upper"),
    ("rev", "rev"),
    ("grep", "grep"),
    ("wc", "wc"),
    ("wasm", "wasm"),
    ("fs", "fs"),
    ("block", "ramdisk"),
    ("disk", "nvme"),
    ("diskfs", "diskfs"),
    ("rng", "rng"),
    ("time", "time"),
    ("vblk", "vblk"),
    ("net", "net"),
];

/// `TRACED` with my handle to each.
pub(crate) fn traced() -> [(u64, &'static str); NT] {
    TRACED.map(|(h, name)| (handle(h), name))
}
pub(crate) static CURSORS: [core::sync::atomic::AtomicU64; NT] = [const { core::sync::atomic::AtomicU64::new(0) }; NT];

pub(crate) fn cursor(i: usize) -> &'static core::sync::atomic::AtomicU64 {
    &CURSORS[i]
}

/// Turn tracing on or off for the endpoints picked by `which` (all of them
/// for ""). Returns which ones were on before.
pub(crate) fn set_tracing(which: &str, on: bool) -> [bool; NT] {
    let mut was = [false; NT];
    for (i, &(h, name)) in traced().iter().enumerate() {
        if which.is_empty() || which == name {
            let r = trace(h, on);
            if is_err(r) {
                println!("trace {}: {}", name, err_name(r));
            }
            was[i] = r == 1;
        }
    }
    was
}

pub(crate) fn trace_cmd(rest: &str) {
    let (word, arg) = rest.split_once(' ').map_or((rest, ""), |(w, a)| (w, a.trim()));
    match word {
        "" => println!("usage: trace <command> | trace on|off [<server>|<slot>] | trace show"),
        "on" | "off" => {
            if let Ok(slot) = arg.parse::<u64>() {
                // Any handle of mine: the kernel decides (R_TRACE).
                let r = trace(slot, word == "on");
                println!("trace {} {}: {}", word, slot, if is_err(r) { err_name(r) } else { "ok" });
                return;
            }
            if !arg.is_empty() && !TRACED.iter().any(|&(_, n)| n == arg) {
                println!("trace: I can trace console, ping, upper, rev, grep, wc and wasm (or give a handle slot)");
                return;
            }
            if word == "on" {
                // Show only what happens from now on.
                for (i, &(h, name)) in traced().iter().enumerate() {
                    if arg.is_empty() || arg == name {
                        let mut tr = TraceRead::new();
                        trace_read(h, u64::MAX, &mut tr);
                        cursor(i).store(tr.next, core::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
            set_tracing(arg, word == "on");
        }
        "show" => show_trace(),
        _ => {
            for (i, &(h, _)) in traced().iter().enumerate() {
                let mut tr = TraceRead::new();
                trace_read(h, u64::MAX, &mut tr);
                cursor(i).store(tr.next, core::sync::atomic::Ordering::Relaxed);
            }
            let was = set_tracing("", true);
            run(rest);
            for (i, &(h, _)) in traced().iter().enumerate() {
                trace(h, was[i]);
            }
            show_trace();
        }
    }
}

/// Events read from one endpoint, a batch at a time.
pub(crate) struct Source {
    h: u64,
    i: usize,
    proto: Option<&'static Protocol>,
    batch: TraceRead,
    pos: usize,
    lost: u64,
}

impl Source {
    fn peek(&mut self) -> Option<TraceEvent> {
        if self.pos == self.batch.count as usize {
            let c = cursor(self.i);
            let at = c.load(core::sync::atomic::Ordering::Relaxed);
            if is_err(trace_read(self.h, at, &mut self.batch)) {
                self.batch.count = 0;
                return None;
            }
            self.lost += self.batch.lost;
            c.store(self.batch.next, core::sync::atomic::Ordering::Relaxed);
            self.pos = 0;
            if self.batch.count == 0 {
                return None;
            }
        }
        Some(self.batch.events[self.pos])
    }
}

/// Print the trace events that came in since the last time, from all the
/// endpoints glaze traces, in order. Tracing is paused meanwhile, so the
/// printing doesn't trace itself.
pub(crate) fn show_trace() {
    let was = set_tracing("", false);
    let mut src: [Source; NT] = core::array::from_fn(|i| {
        let mut hi = HandleInfo::default();
        let h = handle(TRACED[i].0);
        handle_info(h, &mut hi);
        Source { h, i, proto: handle_protocol(&hi), batch: TraceRead::new(), pos: 0, lost: 0 }
    });
    // Calls in flight, to show what a reply answers and how long it took:
    // (client, call number, label, time).
    let mut calls = [(0u8, 0u64, 0u64, 0u64); 16];
    let mut ncalls = 0;
    let mut t0 = None;
    let mut n = 0;
    loop {
        // The source whose next event is the oldest.
        let mut next: Option<(usize, u64)> = None;
        for (i, s) in src.iter_mut().enumerate() {
            if let Some(ev) = s.peek()
                && next.is_none_or(|(_, seq)| ev.seq < seq)
            {
                next = Some((i, ev.seq));
            }
        }
        let Some((i, _)) = next else { break };
        let ev = src[i].batch.events[src[i].pos];
        src[i].pos += 1;
        let start = *t0.get_or_insert(ev.time_ns);
        if ev.kind == TR_CALL {
            calls[ncalls % calls.len()] = (ev.client, ev.call, ev.label, ev.time_ns);
            ncalls += 1;
        }
        let call = calls.iter().find(|c| c.0 == ev.client && c.1 == ev.call && ev.call != 0).copied();
        print_event(&ev, src[i].proto, TRACED[i].1, ev.time_ns - start, call.map(|c| (c.2, c.3)));
        n += 1;
    }
    // Each source counts the same overwritten events; report them once.
    let lost = src.iter().map(|s| s.lost).max().unwrap_or(0);
    if n == 0 {
        println!("(no IPC traced)");
    }
    if lost > 0 {
        println!("({} events were overwritten before they were shown: the kernel keeps the last {})", lost, TRACE_RING);
    }
    for (i, &(h, _)) in traced().iter().enumerate() {
        if was[i] {
            trace(h, true);
        }
    }
}

pub(crate) fn print_event(ev: &TraceEvent, proto: Option<&'static Protocol>, ep: &str, dt: u64, call: Option<(u64, u64)>) {
    let label = |l: u64| proto.and_then(|p| p.label_name(l)).unwrap_or("?");
    let state = |s: u8| proto.map_or("?", |p| p.state_name(s as u64));
    let multi = proto.is_some_and(|p| p.states.len() > 1);
    let (client, server) = (task_name(ev.client), task_name(ev.server));
    let (client, server) = (name_str(&client), name_str(&server));
    print!("{:>4}.{:03} ms  ", dt / 1_000_000, dt / 1000 % 1000);
    match ev.kind {
        TR_CALL | TR_SEND => {
            print!("{:<8} {:<7} {} {}", client, trace_kind_name(ev.kind), ep, label(ev.label));
            if ev.arg0 != 0 {
                print!(" ={}", ev.arg0);
            }
            if multi && ev.before != ev.after {
                print!("  [{} -> {}]", state(ev.before), state(ev.after));
            } else if multi {
                print!("  [{}]", state(ev.before));
            }
        }
        TR_REJECT => {
            print!("{:<8} REJECT  {} {}: {}", client, ep, label(ev.label), err_name(ev.result));
            if multi {
                print!(" in state {}", state(ev.before));
            }
        }
        TR_DELIVER => {
            print!("{:<8} took    {} from {}", server, label(ev.label), client);
            if ev.replays > 0 {
                print!(" (replay {})", ev.replays);
            }
        }
        TR_REPLY => {
            let what = call.map_or("?", |c| label(c.0));
            let res = if is_err(ev.label) { err_name(ev.label) } else { "ok" };
            print!("{:<8} reply   {} -> {}", server, what, res);
            if ev.arg0 != 0 {
                print!(" ={}", ev.arg0);
            }
            print!(" to {}", client);
            if let Some((_, t)) = call {
                print!("  ({} us)", (ev.time_ns - t) / 1000);
            }
        }
        TR_FAIL => {
            print!("{:<8} FAIL    {} {}: {}", client, ep, label(ev.label), err_name(ev.result));
            if multi {
                print!(", state now {}", state(ev.after));
            }
        }
        TR_REPLAY => {
            print!("{:<8} replay  {} from {} to the restarted {}", "kiln", label(ev.label), client, server);
        }
        TR_LATE => {
            print!("{:<8} late    reply to {}, who stopped waiting: dropped", server, client);
        }
        TR_IRQ => print!("{:<8} irq     {} -> {}", "kiln", ev.label, server),
        _ => print!("? event {}", ev.kind),
    }
    println!();
}
