//! `studio-mcp --socket <path> --thread <id>`: the stdio MCP server Claude Code and Codex are
//! configured with. It relays to the running Pyro Studio app over a Unix socket; the tools are
//! the app's action bus (see `pyro_studio::assistant::mcp`).

#[cfg(unix)]
fn main() {
    let mut socket = None;
    let mut thread = String::from("unknown");
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--socket" => socket = args.next(),
            "--thread" => thread = args.next().unwrap_or(thread),
            _ => {}
        }
    }
    let Some(socket) = socket else {
        eprintln!("usage: studio-mcp --socket <path> --thread <id>");
        std::process::exit(2);
    };
    if let Err(e) = pyro_studio::assistant::mcp::run_bridge(std::path::Path::new(&socket), &thread, std::io::stdin(), std::io::stdout()) {
        eprintln!("studio-mcp: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(unix))]
fn main() {
    eprintln!("studio-mcp runs on macOS and Linux only.");
    std::process::exit(2);
}
