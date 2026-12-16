//! My handles: `handles`, `dup`, `mint`, and raw IPC through any of them
//! (`call`, `send`).

use crate::*;

/// The protocol a handle speaks, by name.
pub(crate) fn handle_protocol(hi: &HandleInfo) -> Option<&'static Protocol> {
    let n = hi.protocol.iter().position(|&c| c == 0).unwrap_or(16);
    protocol(core::str::from_utf8(&hi.protocol[..n]).ok()?)
}

/// The protocol state of client handle `h`, by name.
pub(crate) fn handle_state(h: u64) -> &'static str {
    let mut hi = HandleInfo::default();
    if handle_info(h, &mut hi) == 0 && hi.kind == HANDLE_MEMORY && hi.state == MEM_REVOKED {
        return "revoked";
    }
    if handle_info(h, &mut hi) != 0 || hi.kind != HANDLE_CLIENT {
        return "-";
    }
    handle_protocol(&hi).map_or("?", |p| p.state_name(hi.state))
}

/// `call <h> <label> [ms] [=arg] [+h ...] [text]` / `send ...`: send
/// any label, by name or number, through one of my handles, with `args[0]`,
/// up to two handles (`+h`) and some text, and show what the kernel and
/// the server made of it.
pub(crate) fn raw(is_call: bool, mut args: core::str::SplitWhitespace) {
    let op = if is_call { "call" } else { "send" };
    // The handle as it was given (a slot or a name), to show.
    let (Some(given), Some(label)) = (args.next(), args.next()) else {
        println!("usage: {} <h> <label> [timeout ms] [=arg ...] [+h ...] [text]", op);
        return;
    };
    let Some(h) = slot_arg(given) else {
        println!("{}: no handle '{}'", op, given);
        return;
    };
    let mut ms = 1000;
    let mut arg = [0u64; 4];
    let mut nargs = 0;
    let mut pass = [0u32; 2];
    let mut npass = 0;
    let mut text = [0u8; MSG_DATA];
    let mut ntext = 0;
    for a in args {
        if let Some(slot) = a.strip_prefix('+').and_then(slot_arg) {
            if npass == 2 {
                println!("{}: at most two handles per message", op);
                return;
            }
            pass[npass] = slot as u32;
            npass += 1;
        } else if let Some(n) = a.strip_prefix('=').and_then(|s| s.parse().ok()) {
            if nargs == 4 {
                println!("{}: at most four arguments", op);
                return;
            }
            arg[nargs] = n;
            nargs += 1;
        } else if let (Ok(n), 0) = (a.parse(), ntext) {
            ms = n;
        } else {
            for &b in if ntext > 0 { b" ".as_slice() } else { b"".as_slice() }.iter().chain(a.as_bytes()) {
                if ntext < MSG_DATA {
                    text[ntext] = b;
                    ntext += 1;
                }
            }
        }
    }
    let mut hi = HandleInfo::default();
    if handle_info(h, &mut hi) != 0 {
        println!("{}: no handle in slot {}", op, h);
        return;
    }
    let proto = handle_protocol(&hi);
    let Some(l) = label.parse().ok().or_else(|| proto.and_then(|p| p.label(label))) else {
        println!("{}: unknown label '{}'", op, label);
        return;
    };
    let name = proto.and_then(|p| p.label_name(l)).unwrap_or("?");
    let mut m = Message::new(l);
    m.handles = pass;
    m.args = arg;
    m.set_bytes(&text[..ntext]);
    let r = if is_call { call_timeout(h, &mut m, ms) } else { send_timeout(h, &m, ms) };
    let res = if r == 0 && is_call { m.label } else { r };
    println!("{} {} {} ({}): {} ({:#x}), state now {}", op, given, name, l, err_name(res), res, handle_state(h));
    if r == 0 && is_call && m.args[0] != 0 {
        println!("reply args[0] = {}", m.args[0]);
    }
    // Handles the reply carried are in my table now (close them when done).
    for h in m.handles.iter().filter(|&&h| r == 0 && is_call && h != 0) {
        println!("reply handle in slot {h}");
    }
}

/// A handle argument: a slot number, or the name of one of my handles
/// (`handles` shows them).
pub(crate) fn slot_arg(s: &str) -> Option<u64> {
    if let Some(j) = s.strip_prefix('%') {
        // `%N`: job N's task handle.
        return crate::cmds::jobs::job_handle(j.parse().ok()?);
    }
    s.parse().ok().or_else(|| match handle(s) {
        0 => None,
        h => Some(h),
    })
}

pub(crate) fn show_new(op: &str, r: u64) {
    if is_err(r) {
        println!("{}: {} ({:#x})", op, err_name(r), r);
    } else {
        println!("{}: new handle in slot {}", op, r);
    }
}

/// `dup <h> <rights...>`: copy a client handle with fewer rights.
pub(crate) fn dup(mut args: core::str::SplitWhitespace) {
    let Some(h) = args.next().and_then(slot_arg) else {
        println!("usage: dup <h> <rights...|none>");
        return;
    };
    let Some(rights) = parse_rights(args) else {
        println!("dup: rights are send, call, grant, trace, POWER, WIRE, WRITE, REVOKE, WAIT, KILL or none");
        return;
    };
    show_new("dup", handle_dup(h, rights));
}

/// `mint <owner h> <badge> <rights...>`: a badge is a number or up to 8
/// characters of text.
pub(crate) fn mint(mut args: core::str::SplitWhitespace) {
    let (Some(h), Some(b)) = (args.next().and_then(slot_arg), args.next()) else {
        println!("usage: mint <owner h> <badge> <rights...|none>");
        return;
    };
    let badge = b.parse().unwrap_or_else(|_| {
        let mut bytes = [0u8; 8];
        let n = b.len().min(8);
        bytes[..n].copy_from_slice(&b.as_bytes()[..n]);
        u64::from_le_bytes(bytes)
    });
    let Some(rights) = parse_rights(args) else {
        println!("mint: rights are send, call, grant, trace, POWER, WIRE or none");
        return;
    };
    show_new("mint", handle_mint(h, rights, badge));
}

/// Print a badge as text if it is printable ASCII ('glaze'), else as hex.
pub(crate) fn show_badge(b: u64) {
    let bytes = b.to_le_bytes();
    let n = bytes.iter().position(|&c| c == 0).unwrap_or(8);
    if n > 0 && bytes[n..].iter().all(|&c| c == 0) && bytes[..n].iter().all(|c| c.is_ascii_graphic()) {
        let s = core::str::from_utf8(&bytes[..n]).unwrap_or("?");
        print!("'{}'", s);
        for _ in n..8 {
            print!(" ");
        }
    } else {
        print!("{:#010x}", b);
    }
}

pub(crate) fn handles() {
    println!("SLOT  NAME      KIND    BADGE       ENDPOINT  STATE      EPOCH  RIGHTS");
    for h in 1..MAX_HANDLES as u64 {
        let mut hi = HandleInfo::default();
        if handle_info(h, &mut hi) != 0 {
            continue;
        }
        let name = if hi.name == 0 { "-" } else { handle_name_str(&hi.name) };
        print!("{:>4}  {:<8}  {:<6}  ", h, name, handle_kind_name(hi.kind));
        show_badge(hi.badge);
        let n = hi.protocol.iter().position(|&c| c == 0).unwrap_or(16);
        let proto = core::str::from_utf8(&hi.protocol[..n]).unwrap_or("?");
        print!("  {:<8}  {:<9}  ", proto, handle_state(h));
        if hi.kind == HANDLE_REPLY {
            print!("{:<5} ", "-");
        } else {
            print!("{:<5} ", hi.epoch);
        }
        for (bit, name) in RIGHT_NAMES {
            if hi.rights & bit != 0 {
                print!(" {}", name);
            }
        }
        for (p, bit, name) in PROTOCOL_RIGHTS {
            if p == proto && hi.rights & bit != 0 {
                print!(" {}", name);
            }
        }
        if hi.kind == HANDLE_MEMORY && hi.rights & R_MEM_WRITE != 0 {
            print!(" WRITE");
        }
        if hi.kind == HANDLE_MEMORY && hi.rights & R_MEM_REVOKE != 0 {
            print!(" REVOKE");
        }
        if hi.kind == HANDLE_TASK && hi.rights & R_TASK_WAIT != 0 {
            print!(" WAIT");
        }
        if hi.kind == HANDLE_TASK && hi.rights & R_TASK_KILL != 0 {
            print!(" KILL");
        }
        println!();
    }
}
