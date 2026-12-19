//! rcpd: the RCP reference runtime. Runs in the foreground as the current user.
//!
//!   rcpd [--home DIR] [--socket PATH] [--mock-pier-dir DIR] [--fake-clock FILE] [--verbose]

use rcp_core::client::{default_home, socket_path};
use rcp_core::server::{run, Config};
use rcp_core::time::Clock;
use std::path::PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    let mut home = None;
    let mut socket = None;
    let mut mock = None;
    let mut clock = Clock::System;
    let mut verbose = false;
    while let Some(a) = args.next() {
        let mut val = |name: &str| args.next().unwrap_or_else(|| die(&format!("{name} needs a value")));
        match a.as_str() {
            "--home" => home = Some(PathBuf::from(val("--home"))),
            "--socket" => socket = Some(PathBuf::from(val("--socket"))),
            "--mock-pier-dir" => mock = Some(PathBuf::from(val("--mock-pier-dir"))),
            "--fake-clock" => clock = Clock::Fake(PathBuf::from(val("--fake-clock"))),
            "--verbose" | "-v" => verbose = true,
            "--version" => {
                println!("rcpd {} (protocol {})", env!("CARGO_PKG_VERSION"), rcp_core::PROTOCOL_VERSION);
                return;
            }
            "-h" | "--help" => {
                println!("usage: rcpd [--home DIR] [--socket PATH] [--mock-pier-dir DIR] [--fake-clock FILE] [--verbose]\n\nRuns in the foreground. Defaults: home $RCP_HOME or ~/.rcp; socket $RCP_SOCKET or <home>/rcp.sock.\nPier sync needs `rcp pier login` and is off per project until `rcp project sync on`.\n`rcp setup service` keeps rcpd running at login.");
                return;
            }
            o => die(&format!("unknown argument {o}")),
        }
    }
    let home = home.unwrap_or_else(default_home);
    let socket = socket.unwrap_or_else(|| socket_path(&home));
    let cfg = Config {
        home,
        socket,
        clock,
        mock_pier_dir: mock,
        crash_after_commit: std::env::var("RCP_TEST_CRASH_AFTER_COMMIT").ok().filter(|s| !s.is_empty()),
        verbose,
    };
    if let Err(e) = run(cfg) {
        die(&e.to_string());
    }
}

fn die(m: &str) -> ! {
    eprintln!("rcpd: {m}");
    std::process::exit(1)
}
