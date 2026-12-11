//! `aired-mock`: starts the pretend station on 127.0.0.1 and says where it is and the key the
//! app needs. It runs until it is stopped (Ctrl+C, or closing its window).

use aired_mock::{Mock, Options};
use clap::Parser;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

/// A pretend Aired station for trying the Aired app: it answers like a real station, plays
/// no sound and controls nothing.
#[derive(Parser)]
#[command(name = "aired-mock", version)]
struct Args {
    /// The port on 127.0.0.1 to answer on (0: any free port).
    #[arg(long, default_value_t = 8788)]
    port: u16,
    /// Open the app (or, without it, the pretend station's page) in the web browser.
    #[arg(long)]
    open: bool,
    /// The folder of the app's browser build, served at /app/.
    #[arg(long, value_name = "FOLDER")]
    app_dir: Option<PathBuf>,
    /// Use this key (64 characters, 0 to 9 and a to f) instead of a new one.
    #[arg(long, value_name = "KEY")]
    token: Option<String>,
}

/// Opens `url` in the default browser, if it can (nothing waits for it).
fn open_browser(url: &str) {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg(url);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    match cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(mut child) => {
            // Collected when it ends, so nothing is left behind.
            std::thread::spawn(move || child.wait());
        }
        Err(_) => println!("The web browser could not be opened. Open this address in it: {url}"),
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    if let Some(dir) = &args.app_dir {
        if !dir.join("index.html").is_file() {
            eprintln!("The folder {} has no index.html, so it is not the app's browser build. Start the mock again with the right folder, or without --app-dir.", dir.display());
            return ExitCode::FAILURE;
        }
    }
    let has_app = args.app_dir.is_some();
    let mock = match Mock::start(Options { port: args.port, token: args.token, app_dir: args.app_dir, clock: None }) {
        Ok(m) => m,
        Err(why) => {
            eprintln!("{why}");
            return ExitCode::FAILURE;
        }
    };
    let base = format!("http://{}", mock.addr());
    let app = format!("{base}/app/#key={}", mock.token());
    let troubles = format!("{base}/mock#key={}", mock.token());
    println!("Aired mock (a pretend station) is answering at {base}/ - pretend troubles at {troubles}");
    println!("Key for the app: {}   Open the app: {app}", mock.token());
    println!("Press Ctrl+C or close this window to stop it.");
    if args.open {
        let page = if has_app { app.clone() } else { troubles.clone() };
        open_browser(&page);
    }
    loop {
        std::thread::park();
    }
}
