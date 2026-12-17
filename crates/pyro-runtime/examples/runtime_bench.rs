//! Event-loop microbenchmarks (public API only).
//!
//! `cargo run --release -p pyro-runtime --example runtime_bench [filter]`
//!
//! Each case reports the best of several rounds (ns per operation, or the
//! median lateness for the sleep case).
use pyro_runtime::{EventLoop, LoopState, Scheduler, TaskSource, WebPrioritySource, WebTaskPriority};
use std::cell::Cell;
use std::hint::black_box;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Default)]
struct St {
    n: u64,
}

impl LoopState for St {}

const ROUNDS: usize = 5;

fn best(rounds: usize, ops: u64, mut f: impl FnMut() -> Duration) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..rounds {
        let d = f();
        best = best.min(d.as_nanos() as f64 / ops as f64);
    }
    best
}

fn far() -> Option<Instant> {
    Some(Instant::now() + Duration::from_secs(120))
}

/// N tasks posted up front, then drained.
fn local_bulk() -> f64 {
    const N: u64 = 1_000_000;
    best(ROUNDS, N, || {
        let mut lp = EventLoop::<St>::new();
        lp.close_remote();
        let s = lp.scheduler();
        let mut st = St::default();
        let t = Instant::now();
        for _ in 0..N {
            s.post(TaskSource::DomManipulation, |st| st.n += 1);
        }
        lp.run_until_idle(&mut st, far());
        let d = t.elapsed();
        assert_eq!(st.n, N);
        d
    })
}

/// One task at a time re-posts the next (MessageChannel scheduler shape),
/// with a live remote handle and a pending far timer (every source checked).
fn local_chain_mixed() -> f64 {
    const N: u64 = 1_000_000;
    fn step(s: Scheduler<St>, left: u64) {
        let s2 = s.clone();
        s.post(TaskSource::DomManipulation, move |st| {
            st.n += 1;
            if left > 1 {
                step(s2, left - 1);
            }
        });
    }
    best(ROUNDS, N, || {
        let mut lp = EventLoop::<St>::new();
        let _h = lp.handle();
        let s = lp.scheduler();
        s.set_timer(Duration::from_secs(3600), false, false, |_| {});
        let mut st = St::default();
        step(s.clone(), N);
        let t = Instant::now();
        lp.run_until(&mut st, far(), false, |st| st.n == N);
        t.elapsed()
    })
}

/// N zero-delay timers set up front, then drained.
fn timers_zero() -> f64 {
    const N: u64 = 300_000;
    best(ROUNDS, N, || {
        let mut lp = EventLoop::<St>::new();
        lp.close_remote();
        let s = lp.scheduler();
        let mut st = St::default();
        let t = Instant::now();
        for _ in 0..N {
            s.set_timer(Duration::ZERO, false, true, |st| st.n += 1);
        }
        lp.run_until_idle(&mut st, far());
        let d = t.elapsed();
        assert_eq!(st.n, N);
        d
    })
}

/// A setTimeout(0) chain: each timer sets the next (few live timers).
fn timers_zero_chain() -> f64 {
    const N: u64 = 500_000;
    fn step(s: Scheduler<St>, left: u64) {
        let s2 = s.clone();
        s.set_timer(Duration::ZERO, false, true, move |st| {
            st.n += 1;
            if left > 1 {
                step(s2.clone(), left - 1);
            }
        });
    }
    best(ROUNDS, N, || {
        let mut lp = EventLoop::<St>::new();
        lp.close_remote();
        let s = lp.scheduler();
        let mut st = St::default();
        step(s.clone(), N);
        let t = Instant::now();
        lp.run_until_idle(&mut st, far());
        let d = t.elapsed();
        assert_eq!(st.n, N);
        d
    })
}

/// setTimeout + clearTimeout pairs (long delays, never fire) with 1k live timers.
fn timers_set_clear() -> f64 {
    const N: u64 = 1_000_000;
    best(ROUNDS, N, || {
        let lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let keep: Vec<_> = (0..1000).map(|i| s.set_timer(Duration::from_secs(100 + i), false, true, |_| {})).collect();
        let t = Instant::now();
        for i in 0..N {
            let id = s.set_timer(Duration::from_secs(10 + (i % 97)), false, true, |_| {});
            black_box(s.clear_timer(id));
        }
        let d = t.elapsed();
        black_box(keep);
        d
    })
}

/// Virtual time over 50k pending timers: advance + delay, 1k times each.
fn timers_virtual_shift() -> f64 {
    const N: u64 = 2_000;
    best(ROUNDS, N, || {
        let lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        for i in 0..50_000u64 {
            s.set_timer(Duration::from_secs(3600 + i), false, true, |_| {});
        }
        let t = Instant::now();
        for _ in 0..N / 2 {
            s.advance_timers(Duration::from_millis(3));
            s.delay_timers(Duration::from_millis(3));
        }
        let d = t.elapsed();
        black_box(s.next_timer_deadline());
        d
    })
}

/// Interval timers firing under virtual time (`run_timer_due_by`): 64 intervals.
fn timers_interval_virtual() -> f64 {
    const N: u64 = 500_000;
    best(ROUNDS, N, || {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let base = Instant::now();
        for i in 0..64u64 {
            s.set_timer(Duration::from_millis(1 + i % 16), true, true, |st| st.n += 1);
        }
        let mut st = St::default();
        let mut at = base;
        let t = Instant::now();
        while st.n < N {
            if !lp.run_timer_due_by(&mut st, at) {
                at += Duration::from_millis(1);
            }
        }
        t.elapsed()
    })
}

/// Another thread posts N tasks as fast as it can; the loop drains them.
fn remote_burst() -> f64 {
    const N: u64 = 1_000_000;
    best(ROUNDS, N, || {
        let mut lp = EventLoop::<St>::new();
        let h = lp.handle();
        let mut st = St::default();
        let t = Instant::now();
        let poster = std::thread::spawn(move || {
            for _ in 0..N {
                h.post(|st: &mut St| st.n += 1).unwrap();
            }
        });
        lp.run_until(&mut st, far(), false, |st| st.n == N);
        let d = t.elapsed();
        poster.join().unwrap();
        d
    })
}

/// Four posting threads at once.
fn remote_burst_contended() -> f64 {
    const N: u64 = 250_000;
    const THREADS: u64 = 4;
    best(ROUNDS, N * THREADS, || {
        let mut lp = EventLoop::<St>::new();
        let mut st = St::default();
        let t = Instant::now();
        let posters: Vec<_> = (0..THREADS)
            .map(|_| {
                let h = lp.handle();
                std::thread::spawn(move || {
                    for _ in 0..N {
                        h.post(|st: &mut St| st.n += 1).unwrap();
                    }
                })
            })
            .collect();
        lp.run_until(&mut st, far(), false, |st| st.n == N * THREADS);
        let d = t.elapsed();
        for p in posters {
            p.join().unwrap();
        }
        d
    })
}

/// Round trip: a thread posts one task and waits (spinning) for the loop
/// to run it before posting the next. Sleeping loop: wakeup latency.
fn remote_ping_pong() -> f64 {
    const N: u64 = 20_000;
    best(3, N, || {
        let mut lp = EventLoop::<St>::new();
        let h = lp.handle();
        let ack = Arc::new(AtomicU64::new(0));
        let ack2 = ack.clone();
        let mut st = St::default();
        let t = Instant::now();
        let poster = std::thread::spawn(move || {
            for i in 0..N {
                let a = ack2.clone();
                h.post(move |st: &mut St| {
                    st.n += 1;
                    a.store(i + 1, Ordering::Release);
                })
                .unwrap();
                while ack2.load(Ordering::Acquire) != i + 1 {
                    std::hint::spin_loop();
                }
            }
        });
        lp.run_until(&mut st, far(), false, |st| st.n == N);
        let d = t.elapsed();
        poster.join().unwrap();
        d
    })
}

/// `scheduler.postTask` chain: each task posts the next (queue empties every time).
fn web_post_chain() -> f64 {
    const N: u64 = 1_000_000;
    fn step(s: Scheduler<St>, left: u64, p: WebTaskPriority) {
        let s2 = s.clone();
        let _ = s.post_web_task(
            WebPrioritySource::Fixed(p),
            Duration::ZERO,
            Box::new(move |st: &mut St| {
                st.n += 1;
                if left > 1 {
                    step(s2, left - 1, p);
                }
            }),
        );
    }
    best(ROUNDS, N, || {
        let mut lp = EventLoop::<St>::new();
        lp.close_remote();
        let s = lp.scheduler();
        let mut st = St::default();
        step(s.clone(), N, WebTaskPriority::UserVisible);
        let t = Instant::now();
        lp.run_until_idle(&mut st, far());
        let d = t.elapsed();
        assert_eq!(st.n, N);
        d
    })
}

/// N postTask at mixed priorities queued up front (with a signal source), then drained.
fn web_post_bulk() -> f64 {
    const N: u64 = 600_000;
    best(ROUNDS, N, || {
        let mut lp = EventLoop::<St>::new();
        lp.close_remote();
        let s = lp.scheduler();
        let signal = Rc::new(Cell::new(WebTaskPriority::UserVisible));
        let mut st = St::default();
        let prios = [WebTaskPriority::Background, WebTaskPriority::UserVisible, WebTaskPriority::UserBlocking];
        let t = Instant::now();
        for i in 0..N {
            let src = if i % 5 == 0 {
                WebPrioritySource::Signal(signal.clone())
            } else {
                WebPrioritySource::Fixed(prios[(i % 3) as usize])
            };
            let _ = s.post_web_task(src, Duration::ZERO, Box::new(|st: &mut St| st.n += 1));
        }
        lp.run_until_idle(&mut st, far());
        let d = t.elapsed();
        assert_eq!(st.n, N);
        d
    })
}

/// `scheduler.yield()` chain: continuation re-posts a continuation.
fn web_yield_chain() -> f64 {
    const N: u64 = 1_000_000;
    fn step(s: Scheduler<St>, left: u64) {
        let s2 = s.clone();
        let _ = s.post_web_continuation(
            WebPrioritySource::Fixed(WebTaskPriority::UserVisible),
            Box::new(move |st: &mut St| {
                st.n += 1;
                if left > 1 {
                    step(s2, left - 1);
                }
            }),
        );
    }
    best(ROUNDS, N, || {
        let mut lp = EventLoop::<St>::new();
        lp.close_remote();
        let s = lp.scheduler();
        let mut st = St::default();
        step(s.clone(), N);
        let t = Instant::now();
        lp.run_until_idle(&mut st, far());
        let d = t.elapsed();
        assert_eq!(st.n, N);
        d
    })
}

/// A 300 us timer while idle (live remote handle): median lateness in ns.
fn sleep_sub_ms() -> f64 {
    let mut lp = EventLoop::<St>::new();
    let _h = lp.handle();
    let s = lp.scheduler();
    let mut st = St::default();
    let mut late = Vec::new();
    for _ in 0..300 {
        let fired = Rc::new(Cell::new(None));
        let f = fired.clone();
        let start = Instant::now();
        s.set_timer(Duration::from_micros(300), false, true, move |_| f.set(Some(Instant::now())));
        lp.run_until(&mut st, far(), false, |_| fired.get().is_some());
        let at = fired.get().unwrap();
        late.push(at.saturating_duration_since(start + Duration::from_micros(300)).as_nanos() as f64);
    }
    late.sort_by(f64::total_cmp);
    late[late.len() / 2]
}

fn main() {
    let filter = std::env::args().nth(1).unwrap_or_default();
    // BENCH_REPEAT=n runs each selected case n times (for profilers).
    let reps: usize = std::env::var("BENCH_REPEAT").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    type Case = (&'static str, &'static str, fn() -> f64);
    let cases: &[Case] = &[
        ("local_bulk", "ns/task", local_bulk),
        ("local_chain_mixed", "ns/task", local_chain_mixed),
        ("timers_zero", "ns/timer", timers_zero),
        ("timers_zero_chain", "ns/timer", timers_zero_chain),
        ("timers_set_clear", "ns/pair", timers_set_clear),
        ("timers_virtual_shift", "ns/shift (50k timers)", timers_virtual_shift),
        ("timers_interval_virtual", "ns/fire", timers_interval_virtual),
        ("remote_burst", "ns/task", remote_burst),
        ("remote_burst_contended", "ns/task", remote_burst_contended),
        ("remote_ping_pong", "ns/round trip", remote_ping_pong),
        ("web_post_chain", "ns/task", web_post_chain),
        ("web_post_bulk", "ns/task", web_post_bulk),
        ("web_yield_chain", "ns/task", web_yield_chain),
        ("sleep_sub_ms", "ns median lateness (300us timer)", sleep_sub_ms),
    ];
    for (name, unit, f) in cases {
        if !name.contains(filter.as_str()) {
            continue;
        }
        let mut v = f();
        for _ in 1..reps {
            v = v.min(f());
        }
        println!("{name:<26} {v:>12.1} {unit}");
    }
}
