//! Release microbenchmark suite for `pyro-runtime`.
//!
//! Run with:
//!   CARGO_TARGET_DIR=/Users/xban1x/pyro/target cargo run --release -p pyro-runtime --example bench_runtime

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pyro_runtime::{EventLoop, LoopState, RunOutcome, TaskSource, WebPrioritySource, WebTaskPriority};

#[derive(Default)]
struct BenchState {
    count: u64,
}

impl LoopState for BenchState {}

fn median_ns(mut samples: Vec<u128>) -> f64 {
    samples.sort_unstable();
    samples[samples.len() / 2] as f64
}

fn bench<F: FnMut() -> u64>(name: &str, rounds: usize, mut f: F) {
    // 1 warmup round
    let _ = f();
    let mut times = Vec::with_capacity(rounds);
    let mut ops = 0u64;
    for _ in 0..rounds {
        let t0 = Instant::now();
        ops = f();
        times.push(t0.elapsed().as_nanos());
    }
    let med_ns = median_ns(times);
    let ms = med_ns / 1_000_000.0;
    let ns_per_op = med_ns / (ops.max(1) as f64);
    println!("{name:<48} | {ms:>9.3} ms | {ns_per_op:>9.1} ns/op | ({ops} ops)");
}

/// 1a. Multi-signal WebQueues drain: N tasks across K distinct TaskSignals.
fn bench_web_signals(n: usize, k: usize, mutate_every: usize) -> u64 {
    let mut lp = EventLoop::<BenchState>::new();
    let s = lp.scheduler();
    let mut st = BenchState::default();
    let prios = [
        WebTaskPriority::Background,
        WebTaskPriority::UserVisible,
        WebTaskPriority::UserBlocking,
    ];
    let signals: Vec<Rc<Cell<WebTaskPriority>>> = (0..k)
        .map(|i| Rc::new(Cell::new(prios[i % 3])))
        .collect();

    let mut cancels = Vec::with_capacity(n);
    for i in 0..n {
        let src = WebPrioritySource::Signal(signals[i % k].clone());
        let cancel = s.post_web_task(src, Duration::ZERO, Box::new(|st| st.count += 1));
        cancels.push(cancel);
    }
    let mut ran = 0usize;
    while lp.run_one(&mut st) {
        ran += 1;
        if mutate_every > 0 && ran % mutate_every == 0 {
            let idx = (ran * 7) % k;
            let next = prios[(ran / mutate_every) % 3];
            signals[idx].set(next);
        }
    }
    assert_eq!(st.count, n as u64);
    drop(cancels);
    n as u64
}

/// 1b. Fixed-priority burst + drain (exercises fixed queue alloc/dealloc churn).
fn bench_web_fixed_bursts(bursts: usize, per_burst: usize) -> u64 {
    let mut lp = EventLoop::<BenchState>::new();
    let s = lp.scheduler();
    let mut st = BenchState::default();
    let prios = [
        WebTaskPriority::Background,
        WebTaskPriority::UserVisible,
        WebTaskPriority::UserBlocking,
    ];
    for _ in 0..bursts {
        for i in 0..per_burst {
            let p = prios[i % 3];
            let _cancel = if i % 4 == 0 {
                s.post_web_continuation(WebPrioritySource::Fixed(p), Box::new(|st| st.count += 1))
            } else {
                s.post_web_task(WebPrioritySource::Fixed(p), Duration::ZERO, Box::new(|st| st.count += 1))
            };
        }
        while lp.run_one(&mut st) {}
    }
    let total = (bursts * per_burst) as u64;
    assert_eq!(st.count, total);
    total
}

/// 2. Virtual-time stepping through T staggered timers (next_timer_deadline + advance_timers + run_one).
fn bench_virtual_time_advance(t: usize) -> u64 {
    let mut lp = EventLoop::<BenchState>::new();
    let s = lp.scheduler();
    let mut st = BenchState::default();
    for i in 1..=t {
        // Staggered from 10s upward so none fire until advanced.
        s.set_timer(Duration::from_millis(10_000 + (i as u64) * 10), false, true, |st| st.count += 1);
    }
    while let Some(at) = s.next_timer_deadline() {
        let now = Instant::now();
        if at > now {
            s.advance_timers(at.saturating_duration_since(now) + Duration::from_micros(1));
        }
        assert!(lp.run_one(&mut st));
    }
    assert_eq!(st.count, t as u64);
    t as u64
}

/// 3a. Cross-thread burst posting from 4 producer threads into an active/sleeping EventLoop.
fn bench_remote_burst(producers: usize, per_producer: usize) -> u64 {
    let mut lp = EventLoop::<BenchState>::new();
    let handle = lp.handle();
    let mut st = BenchState::default();
    let total = producers * per_producer;
    let barrier = Arc::new(std::sync::Barrier::new(producers));
    let mut threads = Vec::with_capacity(producers);
    for _ in 0..producers {
        let h = handle.clone();
        let b = barrier.clone();
        threads.push(std::thread::spawn(move || {
            b.wait();
            for _ in 0..per_producer {
                h.post(|st| st.count += 1).unwrap();
            }
        }));
    }
    drop(handle);
    lp.close_remote();
    let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(30)), false, |st| {
        st.count as usize == total
    });
    assert_eq!(r, RunOutcome::Done);
    for t in threads {
        t.join().unwrap();
    }
    total as u64
}

/// 3b. Cross-thread wake ping-pong (producer wakes sleeping EventLoop one task at a time).
fn bench_remote_ping_pong(rounds: usize) -> u64 {
    let mut lp = EventLoop::<BenchState>::new();
    let handle = lp.handle();
    let mut st = BenchState::default();
    let ack = Arc::new(AtomicUsize::new(0));
    let ack2 = ack.clone();
    let (ping_tx, ping_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let producer = std::thread::spawn(move || {
        for i in 1..=rounds {
            let a = ack2.clone();
            let tx = ping_tx.clone();
            handle
                .post(move |st| {
                    st.count += 1;
                    a.store(i, Ordering::Release);
                    let _ = tx.send(());
                })
                .unwrap();
            ping_rx.recv().unwrap();
        }
    });
    let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(30)), false, |st| {
        st.count as usize == rounds
    });
    assert_eq!(r, RunOutcome::Done);
    producer.join().unwrap();
    rounds as u64
}

/// 4a. Tight self-reposting local task chain (with optional pending 16ms frame timer).
fn bench_local_task_chain(n: usize, with_frame_timer: bool) -> u64 {
    let mut lp = EventLoop::<BenchState>::new();
    let s = lp.scheduler();
    let mut st = BenchState::default();
    let frame_id = with_frame_timer.then(|| {
        s.set_frame_timer(Duration::from_secs(60), false, |_| {})
    });
    fn step(s: &pyro_runtime::Scheduler<BenchState>, rem: usize) {
        let s2 = s.clone();
        s.post(TaskSource::DomManipulation, move |st| {
            st.count += 1;
            if rem > 1 {
                step(&s2, rem - 1);
            }
        });
    }
    step(&s, n);
    let r = lp.run_until(&mut st, None, true, |st| st.count as usize == n);
    assert_eq!(r, RunOutcome::Done);
    if let Some(id) = frame_id {
        s.clear_timer(id);
    }
    n as u64
}

/// 4b. Zero-delay timer chain alongside 5,000 long-lived background timers.
fn bench_zero_delay_timers(n: usize, bg_timers: usize) -> u64 {
    let mut lp = EventLoop::<BenchState>::new();
    let s = lp.scheduler();
    let mut st = BenchState::default();
    let mut bg = Vec::with_capacity(bg_timers);
    for i in 0..bg_timers {
        bg.push(s.set_timer(Duration::from_secs(3600 + (i as u64 % 600)), false, false, |_| {}));
    }
    fn step(s: &pyro_runtime::Scheduler<BenchState>, rem: usize) {
        let s2 = s.clone();
        s.set_timer(Duration::ZERO, false, true, move |st| {
            st.count += 1;
            if rem > 1 {
                step(&s2, rem - 1);
            }
        });
    }
    step(&s, n);
    let r = lp.run_until(&mut st, None, true, |st| st.count as usize == n);
    assert_eq!(r, RunOutcome::Done);
    for id in bg {
        s.clear_timer(id);
    }
    n as u64
}

/// 4c. Debounce timer set+clear churn alongside 5,000 live timers.
fn bench_timer_set_clear_churn(n: usize, bg_timers: usize) -> u64 {
    let lp = EventLoop::<BenchState>::new();
    let s = lp.scheduler();
    let mut bg = Vec::with_capacity(bg_timers);
    for i in 0..bg_timers {
        bg.push(s.set_timer(Duration::from_secs(3600 + (i as u64 % 600)), false, false, |_| {}));
    }
    for i in 0..n {
        let id = s.set_timer(Duration::from_millis(50 + (i as u64 % 100)), false, true, |_| {});
        assert!(s.clear_timer(id));
    }
    for id in bg {
        s.clear_timer(id);
    }
    n as u64
}

fn main() {
    println!("{:<48} | {:>12} | {:>15} | {}", "Benchmark", "Median", "Per-op", "Ops");
    println!("{}", "-".repeat(96));

    // #1: WebQueues
    bench("1a. web_signals (N=5000, K=100, 0% mut)", 5, || bench_web_signals(5_000, 100, 0));
    bench("1a. web_signals (N=5000, K=1000, 0% mut)", 5, || bench_web_signals(5_000, 1_000, 0));
    bench("1a. web_signals (N=5000, K=5000, 0% mut)", 3, || bench_web_signals(5_000, 5_000, 0));
    bench("1a. web_signals (N=5000, K=1000, 1% mut)", 5, || bench_web_signals(5_000, 1_000, 100));
    bench("1b. web_fixed_bursts (10k x 10)", 5, || bench_web_fixed_bursts(10_000, 10));

    // #2: Virtual-time advance_timers
    bench("2. virtual_time_advance (T=500)", 5, || bench_virtual_time_advance(500));
    bench("2. virtual_time_advance (T=2000)", 3, || bench_virtual_time_advance(2_000));
    bench("2. virtual_time_advance (T=5000)", 3, || bench_virtual_time_advance(5_000));

    // #3: Remote channel + wakeups
    bench("3a. remote_burst (4 threads x 25k)", 5, || bench_remote_burst(4, 25_000));
    bench("3b. remote_ping_pong (5k wakes)", 5, || bench_remote_ping_pong(5_000));

    // #4: Task + Timer hot paths
    bench("4a. local_task_chain (500k, no frame)", 5, || bench_local_task_chain(500_000, false));
    bench("4a. local_task_chain (500k, +frame timer)", 5, || bench_local_task_chain(500_000, true));
    bench("4b. zero_delay_timers (200k, 5k bg)", 5, || bench_zero_delay_timers(200_000, 5_000));
    bench("4c. timer_set_clear_churn (200k, 5k bg)", 5, || bench_timer_set_clear_churn(200_000, 5_000));
}
