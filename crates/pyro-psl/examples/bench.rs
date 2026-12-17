use std::hint::black_box;
use std::time::Instant;

const DOMAINS: &[&str] = &[
    "www.example.com",
    "api.github.com",
    "example.org",
    "sub.domain.net",
    "www.example.co.uk",
    "news.bbc.co.uk",
    "a.b.c.tokyo.jp",
    "user.github.io",
    "my-app.herokuapp.com",
    "s3.us-east-1.amazonaws.com",
    "www.ck",
    "foo.bar.ck",
    "www.city.kobe.jp",
    "foo.kobe.jp",
    "com",
    "co.uk",
    "github.io",
    "localhost",
    "www.example.com.",
    "127.0.0.1",
];

fn main() {
    // Warmup
    for _ in 0..10_000 {
        for &d in DOMAINS {
            black_box(pyro_psl::suffix_str(black_box(d)));
            black_box(pyro_psl::domain_str(black_box(d)));
        }
    }

    let iters = 200_000;
    let total_calls = iters * DOMAINS.len();

    let t0 = Instant::now();
    for _ in 0..iters {
        for &d in DOMAINS {
            black_box(pyro_psl::suffix_str(black_box(d)));
        }
    }
    let d_suffix = t0.elapsed();

    let t1 = Instant::now();
    for _ in 0..iters {
        for &d in DOMAINS {
            black_box(pyro_psl::domain_str(black_box(d)));
        }
    }
    let d_domain = t1.elapsed();

    let t2 = Instant::now();
    for _ in 0..iters {
        for &d in DOMAINS {
            black_box(pyro_psl::is_public_suffix(black_box(d)));
        }
    }
    let d_is_ps = t2.elapsed();

    println!(
        "suffix_str:      {:.2} ms ({:.2} ns/call)",
        d_suffix.as_secs_f64() * 1e3,
        d_suffix.as_nanos() as f64 / total_calls as f64
    );
    println!(
        "domain_str:      {:.2} ms ({:.2} ns/call)",
        d_domain.as_secs_f64() * 1e3,
        d_domain.as_nanos() as f64 / total_calls as f64
    );
    println!(
        "is_public_suffix:{:.2} ms ({:.2} ns/call)",
        d_is_ps.as_secs_f64() * 1e3,
        d_is_ps.as_nanos() as f64 / total_calls as f64
    );
}
