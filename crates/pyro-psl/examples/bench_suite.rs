use std::hint::black_box;
use std::time::Instant;

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn rand_label(rng: &mut u64, min_len: usize, max_len: usize) -> String {
    const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let len = min_len + (xorshift64(rng) as usize % (max_len - min_len + 1));
    let mut s = String::with_capacity(len);
    for i in 0..len {
        let pool = if i == 0 { 26 } else { ALPHA.len() };
        s.push(ALPHA[xorshift64(rng) as usize % pool] as char);
    }
    s
}

fn build_realistic_corpus(n: usize) -> Vec<String> {
    let mut rng = 0x1234_5678_9abc_def0u64;
    let common_tlds = [
        "com", "com", "com", "com", "org", "net", "io", "de", "uk", "jp", "fr", "ca", "au",
        "nl", "es", "it", "br", "in", "ru", "cn", "dev", "app", "ai", "co", "gov", "edu",
        "xyz", "info", "biz", "me", "tv", "ch", "se", "no", "pl", "kr", "tw", "sg", "cloud",
        "tech",
    ];
    let d2_small_fanout = [
        "co.uk", "org.uk", "herokuapp.com", "kobe.jp", "kawasaki.jp", "yokohama.jp",
        "com.au", "co.jp", "or.jp", "ne.jp", "com.br", "co.in",
    ];
    let d2_leaves = [
        "github.io", "gitlab.io", "pages.dev", "netlify.app", "vercel.app", "blogspot.com",
        "cloudfront.net", "azurewebsites.net", "firebaseapp.com", "web.app", "fly.dev",
        "workers.dev", "r2.dev", "deno.dev", "onrender.com", "up.railway.app", "myshopify.com",
        "wordpress.com", "tumblr.com", "github.io",
    ];
    let deep_suffixes = [
        "s3.us-east-1.amazonaws.com",
        "s3.eu-west-1.amazonaws.com",
        "us-east-1.compute.amazonaws.com",
        "tokyo.jp",
        "osaka.jp",
        "city.kobe.jp",
        "city.yokohama.jp",
        "dualstack.ap-northeast-1.amazonaws.com",
        "execute-api.us-west-2.amazonaws.com",
        "s3-website.us-east-2.amazonaws.com",
    ];
    let wild_and_special = [
        "www.ck",
        "foo.bar.ck",
        "sub.example.np",
        "a.b.mm",
        "localhost",
        "com",
        "co.uk",
        "github.io",
        "127.0.0.1",
        "10.0.0.1",
    ];

    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let p = xorshift64(&mut rng) % 100;
        let d = if p < 78 {
            // Common TLD miss (2-4 labels)
            let tld = common_tlds[xorshift64(&mut rng) as usize % common_tlds.len()];
            let l2 = rand_label(&mut rng, 4, 12);
            if xorshift64(&mut rng) % 3 == 0 {
                format!("{l2}.{tld}")
            } else {
                let l3 = rand_label(&mut rng, 2, 8);
                format!("{l3}.{l2}.{tld}")
            }
        } else if p < 85 {
            // Depth-2 small fanout
            let suf = d2_small_fanout[xorshift64(&mut rng) as usize % d2_small_fanout.len()];
            let l3 = rand_label(&mut rng, 3, 10);
            let l4 = rand_label(&mut rng, 2, 6);
            format!("{l4}.{l3}.{suf}")
        } else if p < 92 {
            // Depth-2 pure leaf
            let suf = d2_leaves[xorshift64(&mut rng) as usize % d2_leaves.len()];
            let l3 = rand_label(&mut rng, 3, 12);
            format!("{l3}.{suf}")
        } else if p < 97 {
            // Deep rule
            let suf = deep_suffixes[xorshift64(&mut rng) as usize % deep_suffixes.len()];
            if xorshift64(&mut rng) % 2 == 0 {
                let l = rand_label(&mut rng, 3, 8);
                format!("{l}.{suf}")
            } else {
                suf.to_string()
            }
        } else {
            // Special / wildcard / IP / single-label
            wild_and_special[xorshift64(&mut rng) as usize % wild_and_special.len()].to_string()
        };
        out.push(d);
    }
    out
}

fn bench_slice(name: &str, domains: &[&str], iters: usize) {
    for _ in 0..5_000 {
        for &d in domains {
            black_box(pyro_psl::suffix_str(black_box(d)));
            black_box(pyro_psl::domain_str(black_box(d)));
            black_box(pyro_psl::is_public_suffix(black_box(d)));
        }
    }
    let total = iters * domains.len();

    let t0 = Instant::now();
    for _ in 0..iters {
        for &d in domains {
            black_box(pyro_psl::suffix_str(black_box(d)));
        }
    }
    let ns_suf = t0.elapsed().as_nanos() as f64 / total as f64;

    let t1 = Instant::now();
    for _ in 0..iters {
        for &d in domains {
            black_box(pyro_psl::domain_str(black_box(d)));
        }
    }
    let ns_dom = t1.elapsed().as_nanos() as f64 / total as f64;

    let t2 = Instant::now();
    for _ in 0..iters {
        for &d in domains {
            black_box(pyro_psl::is_public_suffix(black_box(d)));
        }
    }
    let ns_ps = t2.elapsed().as_nanos() as f64 / total as f64;

    println!(
        "{name:22} | suffix: {ns_suf:6.2} ns | domain: {ns_dom:6.2} ns | is_ps: {ns_ps:6.2} ns"
    );
}

fn main() {
    println!("=== Per-Category Hot-Cache Breakdown ===");
    bench_slice(
        "common_miss",
        &[
            "www.example.com",
            "api.github.com",
            "example.org",
            "sub.domain.net",
            "cdn.assets.google.com",
            "blog.rust-lang.org",
            "docs.python.org",
            "mail.yahoo.com",
        ],
        300_000,
    );
    bench_slice(
        "d2_small_fanout",
        &[
            "www.example.co.uk",
            "news.bbc.co.uk",
            "my-app.herokuapp.com",
            "shop.example.co.uk",
            "foo.kobe.jp",
            "www.city.kobe.jp",
        ],
        300_000,
    );
    bench_slice(
        "d2_pure_leaf",
        &[
            "user.github.io",
            "app.netlify.app",
            "site.pages.dev",
            "blog.blogspot.com",
            "cdn.cloudfront.net",
            "app.vercel.app",
        ],
        300_000,
    );
    bench_slice(
        "deep_rules",
        &[
            "s3.us-east-1.amazonaws.com",
            "a.b.c.tokyo.jp",
            "x.eu-west-1.compute.amazonaws.com",
            "foo.bar.ck",
            "www.ck",
        ],
        300_000,
    );
    bench_slice(
        "single_label_and_ip",
        &["com", "localhost", "127.0.0.1", "org", "co.uk", "github.io"],
        300_000,
    );

    println!("\n=== Large Realistic Corpus (65,536 shuffled domains) ===");
    let corpus = build_realistic_corpus(65_536);
    let refs: Vec<&str> = corpus.iter().map(|s| s.as_str()).collect();

    // Warm corpus
    for &d in &refs {
        black_box(pyro_psl::domain_str(black_box(d)));
    }
    let passes = 40usize;
    let total = passes * refs.len();

    let t0 = Instant::now();
    for _ in 0..passes {
        for &d in &refs {
            black_box(pyro_psl::suffix_str(black_box(d)));
        }
    }
    let ns_suf = t0.elapsed().as_nanos() as f64 / total as f64;

    let t1 = Instant::now();
    for _ in 0..passes {
        for &d in &refs {
            black_box(pyro_psl::domain_str(black_box(d)));
        }
    }
    let ns_dom = t1.elapsed().as_nanos() as f64 / total as f64;

    let t2 = Instant::now();
    for _ in 0..passes {
        for &d in &refs {
            black_box(pyro_psl::is_public_suffix(black_box(d)));
        }
    }
    let ns_ps = t2.elapsed().as_nanos() as f64 / total as f64;

    println!(
        "{:22} | suffix: {ns_suf:6.2} ns | domain: {ns_dom:6.2} ns | is_ps: {ns_ps:6.2} ns",
        "corpus_65k_warm"
    );

    // Cache-pressured corpus: simulate realistic L1/L2 eviction from browser workload
    // Touch 128 KB of a 16 MB buffer between every 64 lookups to keep L1d/L2 cold for 512 KB tables
    // while small L1-resident tables re-warm quickly.
    let mut thrash = vec![0u64; 2 * 1024 * 1024]; // 16 MB
    for (i, slot) in thrash.iter_mut().enumerate() {
        *slot = (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    let mask = thrash.len() - 1;
    let batch = 64usize;
    let thrash_lines = 512usize; // 512 cache lines (32 KB) per batch -> evicts L1d/L2 pressure

    let mut acc = 0u64;
    let mut idx = 0usize;
    let tb0 = Instant::now();
    for chunk in refs.chunks(batch) {
        for _ in 0..thrash_lines {
            idx = (idx + 17) & mask;
            acc = acc.wrapping_add(thrash[idx]);
        }
        for &d in chunk {
            black_box(d);
        }
    }
    black_box(acc);
    let overhead_ns = tb0.elapsed().as_nanos() as f64;

    let mut acc = 0u64;
    let mut idx = 0usize;
    let tc0 = Instant::now();
    for chunk in refs.chunks(batch) {
        for _ in 0..thrash_lines {
            idx = (idx + 17) & mask;
            acc = acc.wrapping_add(thrash[idx]);
        }
        for &d in chunk {
            black_box(pyro_psl::domain_str(black_box(d)));
        }
    }
    black_box(acc);
    let cold_dom_net = (tc0.elapsed().as_nanos() as f64 - overhead_ns) / refs.len() as f64;

    let mut acc = 0u64;
    let mut idx = 0usize;
    let tc1 = Instant::now();
    for chunk in refs.chunks(batch) {
        for _ in 0..thrash_lines {
            idx = (idx + 17) & mask;
            acc = acc.wrapping_add(thrash[idx]);
        }
        for &d in chunk {
            black_box(pyro_psl::is_public_suffix(black_box(d)));
        }
    }
    black_box(acc);
    let cold_ps_net = (tc1.elapsed().as_nanos() as f64 - overhead_ns) / refs.len() as f64;

    println!(
        "{:22} | domain(net): {cold_dom_net:6.2} ns | is_ps(net): {cold_ps_net:6.2} ns",
        "corpus_65k_l1_cold"
    );
}
