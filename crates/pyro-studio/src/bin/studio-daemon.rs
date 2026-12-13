//! `studio-daemon [--port 47600] [--data-dir DIR] [--max-unacked 2] [--encoding raw|rle|png|deflate]`
//! Serves Pyro Studio's frames to a browser canvas over a loopback WebSocket.

#[cfg(not(unix))]
fn main() {
    eprintln!("studio-daemon needs unix");
}

#[cfg(unix)]
fn main() {
    use pyro_studio::daemon::proto::Encoding;
    use pyro_studio::daemon::server::{Config, Daemon};
    let mut cfg = Config::default();
    cfg.data_dir = std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".pyro-studio")).unwrap_or_else(|| ".".into());
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = |name: &str| args.next().unwrap_or_else(|| panic!("{name} needs a value"));
        match a.as_str() {
            "--port" => cfg.port = val("--port").parse().expect("port"),
            "--data-dir" => cfg.data_dir = val("--data-dir").into(),
            "--max-unacked" => cfg.max_unacked = val("--max-unacked").parse().expect("n"),
            "--encoding" => cfg.encoding = Encoding::from_name(&val("--encoding")).expect("encoding: raw|rle|png|deflate"),
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    let d = Daemon::start(cfg.clone()).unwrap_or_else(|e| {
        eprintln!("studio-daemon: {e}");
        std::process::exit(1);
    });
    println!("studio-daemon listening on 127.0.0.1:{} token {} data-dir {}", d.port, d.token, cfg.data_dir.display());
    // Runs until killed; SIGTERM ends the process (the data-dir file is stale then, its pid says so).
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
