//! hello-std: what a kiln program with `std` can do so far.

#![feature(thread_local)]

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::time::{Duration, Instant};

fn main() {
    println!("hello from std, on kiln");

    let args: Vec<String> = std::env::args().collect();
    println!("args: {:?}", args);

    let mut words: BTreeMap<String, usize> = BTreeMap::new();
    for w in "the quick brown fox jumps over the lazy dog the end".split(' ') {
        *words.entry(w.to_string()).or_default() += 1;
    }
    println!("words: {:?}", words);

    let mut h: HashMap<u32, String> = HashMap::new();
    for i in 0..1000 {
        h.insert(i, format!("value {i}"));
    }
    println!("hashmap: {} entries, h[999] = {}", h.len(), h[&999]);

    let big: Vec<u64> = (0..100_000).collect();
    println!("vec: sum of {} numbers = {}", big.len(), big.iter().sum::<u64>());

    let t = Instant::now();
    std::thread::sleep(Duration::from_millis(20));
    let dt = t.elapsed();
    println!("slept 20 ms: measured {} ms", dt.as_millis());

    let mutex = std::sync::Mutex::new(5);
    *mutex.lock().unwrap() += 1;
    println!("mutex: {}", *mutex.lock().unwrap());

    thread_local! { static COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(7) }; }
    COUNT.with(|c| c.set(c.get() + 1));
    println!("thread_local: {}", COUNT.with(|c| c.get()));

    eprintln!("this is stderr");
    std::io::stdout().flush().unwrap();

    match args.get(1).map(String::as_str) {
        Some("threads") => threads(),
        Some("futex") => futex(),
        Some("tls") => tls(),
        Some("panic") => panic!("asked to"),
        Some("thread-panic") => {
            let r = std::thread::spawn(|| panic!("in a thread")).join();
            println!("never: {:?}", r.is_err());
        }
        Some("exit") => std::process::exit(args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0)),
        _ => {}
    }
}

/// Drops announce themselves, to show a thread's thread-locals end with it.
struct Noisy(&'static str);
impl Drop for Noisy {
    fn drop(&mut self) {
        println!("dropped thread-local of {}", self.0);
    }
}
thread_local! { static NOISY: std::cell::RefCell<Option<Noisy>> = const { std::cell::RefCell::new(None) }; }

fn threads() {
    use std::sync::{Arc, Mutex, mpsc};

    // Four threads add to one counter under a lock.
    let counter = Arc::new(Mutex::new(0u64));
    let handles: Vec<_> = (0..4)
        .map(|i| {
            let counter = Arc::clone(&counter);
            std::thread::spawn(move || {
                for _ in 0..1000 {
                    *counter.lock().unwrap() += 1;
                }
                i * 10
            })
        })
        .collect();
    let results: Vec<u64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    println!("threads: results {:?}, counter {}", results, *counter.lock().unwrap());

    // A channel from a worker, and a wait that has to be woken.
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        for i in 0..5 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            tx.send(i * i).unwrap();
        }
    });
    let got: Vec<i32> = rx.iter().collect();
    worker.join().unwrap();
    println!("channel: {:?}", got);

    // Each thread has its own thread-locals, and they are dropped at its end.
    std::thread::spawn(|| NOISY.with(|n| *n.borrow_mut() = Some(Noisy("worker")))).join().unwrap();
    NOISY.with(|n| *n.borrow_mut() = Some(Noisy("main")));
    println!("thread-locals: main has its own: {}", NOISY.with(|n| n.borrow().is_some()));

    // Scoped threads borrow from the stack.
    let mut data = vec![1, 2, 3, 4];
    std::thread::scope(|s| {
        for chunk in data.chunks_mut(2) {
            s.spawn(move || chunk.iter_mut().for_each(|x| *x *= 10));
        }
    });
    println!("scope: {:?}", data);
    println!("name: {:?}", std::thread::Builder::new().name("named".into()).spawn(|| std::thread::current().name().map(String::from)).unwrap().join().unwrap());
}

/// The kernel futex: a blocked thread wakes promptly when notified, a timed
/// wait ends on time, and a hand-off ping-pong loses no wake-up.
fn futex() {
    use std::sync::{Arc, Condvar, Mutex};

    // A waiter blocks until the main thread notifies it.
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let p2 = pair.clone();
    let t0 = Instant::now();
    let waiter = std::thread::spawn(move || {
        let (m, cv) = &*p2;
        let mut go = m.lock().unwrap();
        while !*go {
            go = cv.wait(go).unwrap();
        }
        t0.elapsed()
    });
    std::thread::sleep(Duration::from_millis(100));
    *pair.0.lock().unwrap() = true;
    pair.1.notify_one();
    let waited = waiter.join().unwrap();
    println!("futex: waiter woke after {} ms (want 100..140)", waited.as_millis());

    // A timed wait nobody ends takes its time.
    let (m, cv) = (Mutex::new(()), Condvar::new());
    let t = Instant::now();
    let (_g, r) = cv.wait_timeout(m.lock().unwrap(), Duration::from_millis(50)).unwrap();
    println!("futex: timed out={} after {} ms (want 50..90)", r.timed_out(), t.elapsed().as_millis());

    // Ping-pong: each side waits for its turn, 2000 round trips.
    let turn = Arc::new((Mutex::new(0u32), Condvar::new()));
    let t2 = turn.clone();
    let other = std::thread::spawn(move || {
        let (m, cv) = &*t2;
        for _ in 0..2000 {
            let mut n = m.lock().unwrap();
            while *n % 2 == 0 {
                n = cv.wait(n).unwrap();
            }
            *n += 1;
            cv.notify_all();
        }
    });
    let t = Instant::now();
    {
        let (m, cv) = &*turn;
        for _ in 0..2000 {
            let mut n = m.lock().unwrap();
            while *n % 2 == 1 {
                n = cv.wait(n).unwrap();
            }
            *n += 1;
            cv.notify_all();
        }
    }
    other.join().unwrap();
    println!("futex: ping-pong turns={} in {} ms", *turn.0.lock().unwrap(), t.elapsed().as_millis());
    println!("futex: done");
}

// Native thread-locals: `.tdata` (initial values), `.tbss` (zeros), an
// aligned one, and one that std's `thread_local!` makes from them.
#[thread_local]
static mut INIT: u64 = 0x1122_3344_5566_7788;
#[thread_local]
static mut ZEROS: [u8; 3000] = [0; 3000];
#[repr(align(64))]
struct Aligned(u8);
#[thread_local]
static mut ALIGNED: Aligned = Aligned(9);
#[thread_local]
static mut MIXED: [u32; 4] = [1, 2, 3, 4];
thread_local! {
    static STD_LOCAL: std::cell::Cell<u32> = const { std::cell::Cell::new(5) };
}

/// The thread pointer, as the CPU has it: `%fs:0` holds its own address.
fn thread_pointer() -> usize {
    let tp: usize;
    unsafe { std::arch::asm!("mov {}, fs:0", out(reg) tp, options(nostack, readonly, preserves_flags)) };
    tp
}

/// One thread's check of its own variables: initial values, then writes
/// that other threads running in between (yields) must not disturb.
fn tls_check(id: u32) -> bool {
    unsafe {
        let ok_init = INIT == 0x1122_3344_5566_7788
            && (0..3000).all(|i| (&raw const ZEROS as *const u8).add(i).read() == 0)
            && ALIGNED.0 == 9
            && MIXED == [1, 2, 3, 4]
            && STD_LOCAL.get() == 5;
        let aligned = (&raw const ALIGNED as usize) % 64 == 0;
        INIT = id as u64;
        ZEROS[2999] = id as u8;
        ALIGNED.0 = id as u8;
        MIXED[3] = id;
        STD_LOCAL.set(id);
        for _ in 0..50 {
            std::thread::yield_now();
        }
        let ok_kept = INIT == id as u64 && ZEROS[2999] == id as u8 && ALIGNED.0 == id as u8 && MIXED[3] == id && STD_LOCAL.get() == id;
        // The variables are in the thread's own block, just below its pointer.
        let near = thread_pointer().abs_diff(&raw const INIT as usize) < 16 * 1024;
        ok_init && aligned && ok_kept && near && (thread_pointer() as *const usize).read() == thread_pointer()
    }
}

fn tls() {
    let main_tp = thread_pointer();
    println!("tls: main thread pointer is its own block: {}", unsafe { *(main_tp as *const usize) } == main_tp);
    println!("tls: main: {}", tls_check(100));
    // All eight are alive at once (the barrier), so their blocks are too.
    let gate = std::sync::Arc::new(std::sync::Barrier::new(8));
    let workers: Vec<_> = (1..=8u32)
        .map(|id| {
            let gate = gate.clone();
            std::thread::spawn(move || {
                let ok = tls_check(id);
                let tp = thread_pointer();
                gate.wait();
                (ok, tp)
            })
        })
        .collect();
    let mut pointers = vec![main_tp];
    let mut all = true;
    for w in workers {
        let (ok, tp) = w.join().unwrap();
        all &= ok;
        pointers.push(tp);
    }
    pointers.sort();
    pointers.dedup();
    println!("tls: 8 threads ok: {all}");
    println!("tls: thread pointers distinct (blocks of their own): {}", pointers.len() == 9);
    // After they are gone, the main thread still has its own values.
    unsafe { println!("tls: main kept its values: {}", INIT == 100 && ALIGNED.0 == 100 && MIXED[3] == 100 && STD_LOCAL.get() == 100 && thread_pointer() == main_tp) };
    println!("tls: done");
}
