//! The input server: events from the input drivers (keys, pointer motion,
//! buttons, the wheel) to whoever subscribed, over `proto::input`.
//!
//! Drivers FEED events (with `R_FEED`). Each subscriber has a queue of its
//! own and is woken by a notification when its queue stops being empty;
//! it then READs. The server never blocks on a subscriber: one that falls
//! behind loses its oldest events (counted), and one whose endpoint died
//! is dropped. This is where a display server gets its input; later
//! sources (virtio-input, PS/2) feed it the same way.
#![no_std]
#![no_main]

use ulib::proto::input::*;
use ulib::*;

ulib::entry!(main);

const MAX_SUBS: usize = 4;
const QUEUE: usize = 256;

#[derive(Clone, Copy)]
struct Sub {
    badge: u64,
    /// Our client handle to its endpoint.
    to: u64,
    queue: [Event; QUEUE],
    head: usize,
    len: usize,
    dropped: u64,
}

impl Sub {
    fn push(&mut self, e: Event) {
        if self.len == QUEUE {
            self.head = (self.head + 1) % QUEUE;
            self.len -= 1;
            self.dropped += 1;
        }
        self.queue[(self.head + self.len) % QUEUE] = e;
        self.len += 1;
    }
    fn pop(&mut self) -> Event {
        let e = self.queue[self.head];
        self.head = (self.head + 1) % QUEUE;
        self.len -= 1;
        e
    }
}

struct Server {
    subs: [Option<Sub>; MAX_SUBS],
    fed: u64,
    feeds: u64,
    dropped: u64,
}

impl Server {
    fn find(&mut self, badge: u64) -> Option<&mut Sub> {
        self.subs.iter_mut().flatten().find(|s| s.badge == badge)
    }

    fn drop_sub(&mut self, i: usize) {
        if let Some(s) = self.subs[i].take() {
            handle_close(s.to);
            self.dropped += s.dropped;
        }
    }

    /// A fresh subscription in slot `i` (empty), set up in place.
    fn subscribe(&mut self, i: usize, badge: u64, to: u64) {
        if self.subs[i].is_none() {
            self.subs[i] = Some(Sub { badge, to, queue: [Event { kind: 0, code: 0, value: 0, x: 0, y: 0 }; QUEUE], head: 0, len: 0, dropped: 0 });
        }
        let s = self.subs[i].as_mut().unwrap();
        (s.badge, s.to, s.head, s.len, s.dropped) = (badge, to, 0, 0, 0);
    }

    fn feed(&mut self, m: &Message) {
        let n = (m.len as usize / EVENT_SIZE).min(EVENTS_PER_MSG);
        self.feeds += 1;
        self.fed += n as u64;
        for i in 0..MAX_SUBS {
            let Some(s) = self.subs[i].as_mut() else { continue };
            let was_empty = s.len == 0;
            for k in 0..n {
                s.push(Event::get(&m.data[k * EVENT_SIZE..]));
            }
            if was_empty && n > 0 && notify(s.to, NOTIFY_BIT) == E_DEAD {
                self.drop_sub(i); // its owner is gone
            }
        }
    }
}

fn main() {
    // The queues are 16 KiB: static, not on the stack.
    static mut SRV: Server = Server { subs: [None; MAX_SUBS], fed: 0, feeds: 0, dropped: 0 };
    let srv = unsafe { &mut *core::ptr::addr_of_mut!(SRV) };
    println!("input: ready, up to {} subscribers", MAX_SUBS);
    let mut m = Message::new(0);
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) || r == 0 {
            continue; // only calls come here
        }
        let badge = m.badge;
        let label = m.label;
        let passed = m.handles[0] as u64;
        let mut out = Message::new(0);
        out.label = match label {
            FEED => {
                srv.feed(&m);
                0
            }
            SUBSCRIBE => {
                let mut hi = HandleInfo::default();
                if passed == 0 || handle_info(passed, &mut hi) != 0 || hi.rights & R_SEND == 0 {
                    if passed != 0 {
                        handle_close(passed);
                    }
                    E_INVAL
                } else if let Some(i) = srv
                    .subs
                    .iter()
                    .position(|s| s.is_some_and(|s| s.badge == badge))
                    .or_else(|| srv.subs.iter().position(|s| s.is_none()))
                {
                    srv.drop_sub(i);
                    srv.subscribe(i, badge, passed);
                    0
                } else {
                    handle_close(passed);
                    E_FULL
                }
            }
            READ => match srv.find(badge) {
                Some(s) => {
                    let n = s.len.min(EVENTS_PER_MSG);
                    for k in 0..n {
                        s.pop().put(&mut out.data[k * EVENT_SIZE..]);
                    }
                    out.len = (n * EVENT_SIZE) as u64;
                    out.args = [n as u64, core::mem::take(&mut s.dropped), s.len as u64, 0];
                    srv.dropped += out.args[1];
                    0
                }
                None => E_INVAL,
            },
            UNSUBSCRIBE => match srv.subs.iter().position(|s| s.is_some_and(|s| s.badge == badge)) {
                Some(i) => {
                    srv.drop_sub(i);
                    0
                }
                None => E_INVAL,
            },
            STATS => {
                let pending: u64 = srv.subs.iter().flatten().map(|s| s.dropped).sum();
                out.args = [srv.fed, srv.subs.iter().flatten().count() as u64, srv.dropped + pending, srv.feeds];
                0
            }
            _ => E_INVAL,
        };
        reply(r, &out);
    }
}
