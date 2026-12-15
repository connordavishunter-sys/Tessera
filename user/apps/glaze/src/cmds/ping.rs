//! The ping server: IPC round trips (`ping`), timeouts (`timeout`), and
//! `spin`.

use crate::*;

pub(crate) fn ping(n: u64) {
    let n = n.max(1);
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    let t0 = si.uptime_ns;
    let c0 = rdtsc();
    let mut m = Message::new(0);
    let h = handle("ping");
    for i in 0..n {
        m.label = proto::ping::ECHO;
        m.args[0] = i;
        let r = call(h, &mut m);
        if is_err(r) || m.label != 0 || m.args[0] != i + 1 {
            println!("ping: bad reply at {} (err {:#x})", i, r);
            return;
        }
    }
    let cycles = rdtsc() - c0;
    sysinfo(&mut si);
    let ms = (si.uptime_ns - t0) / 1_000_000;
    println!(
        "{} round trips to the ping server in ~{} ms: {} cycles per call+reply",
        n,
        ms,
        cycles / n
    );
}

/// Nanoseconds since boot.

/// `spin <ms>`: run flat out in user mode, never blocking, and show how
/// often the kernel took the CPU away meanwhile. With nothing else ready
/// that is never: no tick interrupts the spin. If another task becomes
/// ready (a key arrives for the console), the time-slice timer preempts.
pub(crate) fn spin(ms: u64) {
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    let (t0, irq0, cs0) = (si.uptime_ns, si.timer_irqs, si.ctx_switches);
    let end = t0 + ms * 1_000_000;
    while now_ns() < end {}
    sysinfo(&mut si);
    println!(
        "spun {} ms: timer irqs +{}, context switches +{}",
        (si.uptime_ns - t0) / 1_000_000,
        si.timer_irqs - irq0,
        si.ctx_switches - cs0
    );
}

pub(crate) fn timeouts() {
    let mut m = Message::new(0);
    let show = |what: &str, r: u64, t0: u64| {
        let res = if r == E_TIMEOUT { "timed out" } else if is_err(r) { "failed" } else { "returned" };
        println!("{:<40} {} after {} ms (result {:#x})", what, res, ms_since(t0), r);
    };

    // Let any alarm still set from printing the command line go off first,
    // so this timeout is the only thing the timer is set for (nothing
    // printed in between): it must be enough on its own.
    sleep(20);
    // Nobody holds a handle to glaze's endpoint, so nothing ever arrives.
    let t0 = now_ns();
    let r = recv_timeout(service(), &mut m, 50);
    show("recv on my endpoint, 50 ms timeout:", r, t0);

    // The ping server takes DROP messages and never replies.
    m.label = proto::ping::DROP;
    let t0 = now_ns();
    let r = call_timeout(handle("ping"), &mut m, 100);
    show("call with no reply, 100 ms timeout:", r, t0);

    let t0 = now_ns();
    let r = recv_timeout(service(), &mut m, 0);
    show("recv poll (0 ms):", r, t0);

    // The server is fine afterwards; its dropped call doesn't linger.
    m.label = proto::ping::ECHO;
    m.args[0] = 41;
    let r = call_timeout(handle("ping"), &mut m, 1000);
    println!("ping server still answers: {}", if r == 0 && m.args[0] == 42 { "yes" } else { "no" });

    // The dropped call was delivered but never answered, so the kernel no
    // longer knows the handle's protocol state. RESET puts it back to idle.
    println!("ping handle after the dropped call: {}", handle_state(handle("ping")));
    m.label = proto::ping::RESET;
    call(handle("ping"), &mut m);
    println!("ping handle after RESET: {}", handle_state(handle("ping")));
}
