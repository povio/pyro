//! `space-daemon [--port 47600] [--data-dir DIR] [--max-unacked 2] [--encoding auto|raw|rle|png|deflate]
//!   [--dev-token T] [--pyro PATH] [--login-shell PATH] [--allow-origin ORIGIN]... [--idle-exit SECONDS] [--remove-data-dir] [--project DIR] [--dev-url URL] [--pairing-prompt]`
//! `space-daemon install|uninstall|status|code [--data-dir DIR] [--port N] [--launch-agents-dir DIR] [--no-launchctl]`
//!   (`install` also takes `--pyro PATH` and `--allow-origin ORIGIN`): the per-user LaunchAgent. Serves Pyro Space's frames to a browser canvas over a loopback WebSocket.

#[cfg(not(unix))]
fn main() {
    eprintln!("space-daemon needs unix");
}

#[cfg(unix)]
fn main() {
    use pyro_studio::daemon::proto::Encoding;
    use pyro_studio::daemon::server::{Config, Daemon};
    use pyro_studio::daemon::service;
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if let Some(sub) = argv.first().filter(|a| service::is_subcommand(a)) {
        let exe = std::env::current_exe().unwrap_or_else(|e| {
            eprintln!("space-daemon: cannot find itself: {e}");
            std::process::exit(1);
        });
        let (code, text) = service::run_cli(sub, &argv[1..], &service::SystemLaunchctl, &exe);
        if code == 0 || sub == "status" {
            print!("{text}");
        } else {
            eprint!("{text}");
        }
        std::process::exit(code);
    }
    let mut cfg = Config::default();
    cfg.print_pairing = true;
    cfg.data_dir = service::default_data_dir();
    let mut remove_data_dir = false;
    let mut args = argv.into_iter();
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
            "--pairing-prompt" => {
                cfg.pairing_prompt = Some(service::PairingPrompt::system());
                // The log is readable by others of the user's tools; the code goes to the dialog and `space-daemon code`.
                cfg.print_pairing = false;
            }
            "--pyro" => cfg.pyro = Some(val("--pyro").into()),
            "--remove-data-dir" => remove_data_dir = true,
            "--idle-exit" => cfg.idle_exit = Some(std::time::Duration::from_secs_f64(val("--idle-exit").parse().expect("seconds"))),
            "--login-shell" => cfg.login_shell = Some(val("--login-shell").into()),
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
    // Runs until SIGTERM (launchd stopping the agent), SIGINT or SIGHUP, or `--idle-exit` seconds without a client: then the frames close and the dev servers this service started
    // are stopped, so none is left behind. SIGKILL cannot be caught: the next start reaps those (`dev-pids.json`).
    static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn on_signal(_: libc::c_int) {
        STOP.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    // SAFETY: the handler only stores into an atomic, which is async-signal-safe.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as libc::sighandler_t);
        // The terminal that started it closed: stop like for SIGTERM, so the page's "close the terminal" leaves nothing behind.
        libc::signal(libc::SIGHUP, on_signal as libc::sighandler_t);
    }
    while !STOP.load(std::sync::atomic::Ordering::SeqCst) && !d.idle_expired() {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    d.shutdown();
    // A start that made its own data directory (the Design page does, one per start) leaves nothing behind.
    if remove_data_dir {
        let _ = std::fs::remove_dir_all(&cfg.data_dir);
    }
}
