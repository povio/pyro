//! `space-daemon [--port 47600] [--data-dir DIR] [--max-unacked 2] [--encoding auto|raw|rle|png|deflate]
//!   [--dev-token T] [--pyro PATH] [--allow-origin ORIGIN]... [--project DIR] [--dev-url URL]`
//! Serves Pyro Space's frames to a browser canvas over a loopback WebSocket.

#[cfg(not(unix))]
fn main() {
    eprintln!("space-daemon needs unix");
}

#[cfg(unix)]
fn main() {
    use pyro_studio::daemon::proto::Encoding;
    use pyro_studio::daemon::server::{Config, Daemon};
    let mut cfg = Config::default();
    cfg.print_pairing = true;
    cfg.data_dir = std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".pyro-space")).unwrap_or_else(|| ".".into());
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = |name: &str| args.next().unwrap_or_else(|| panic!("{name} needs a value"));
        match a.as_str() {
            "--port" => cfg.port = val("--port").parse().expect("port"),
            "--data-dir" => cfg.data_dir = val("--data-dir").into(),
            "--max-unacked" => cfg.max_unacked = val("--max-unacked").parse().expect("n"),
            "--encoding" => match val("--encoding").as_str() {
                "auto" => cfg.auto_encoding = true,
                other => {
                    cfg.encoding = Encoding::from_name(other).expect("encoding: auto|raw|rle|png|deflate");
                    cfg.auto_encoding = false;
                }
            },
            "--dev-token" => cfg.token = Some(val("--dev-token")),
            "--allow-origin" => cfg.allow_origins.push(val("--allow-origin")),
            "--pyro" => cfg.pyro = Some(val("--pyro").into()),
            "--project" => {
                let p = val("--project").into();
                cfg.project = Some((p, cfg.project.take().and_then(|x| x.1)));
            }
            "--dev-url" => {
                let u = val("--dev-url");
                cfg.project = Some((cfg.project.take().map(|x| x.0).unwrap_or_default(), Some(u)));
            }
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    let d = Daemon::start(cfg.clone()).unwrap_or_else(|e| {
        eprintln!("space-daemon: {e}");
        std::process::exit(1);
    });
    println!("space-daemon listening on 127.0.0.1:{} token {} data-dir {}", d.port, d.token, cfg.data_dir.display());
    // Runs until killed; SIGTERM ends the process (the data-dir file is stale then, its pid says so).
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
