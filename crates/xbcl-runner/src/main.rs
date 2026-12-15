//! `xbcl-run32 <game.xbe or its folder> [seconds]`: runs an original-Xbox
//! game for a while (default 10 s) and reports how it ended; `--dump-frame
//! out.png` also saves the picture the display is showing. Build with
//! `--target i686-pc-windows-msvc`.

/// The game wants its code at 0x10000, and now and then Windows has already
/// put something of its own there (it places a few things at random). That
/// can't be fixed from inside the process, but the next launch will almost
/// always be fine, so the program starts itself again a few times.
const RETRIES: u32 = 12;
const RETRY_ENV: &str = "XBCL_RUN32_ATTEMPT";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: xbcl-run32 <game.xbe or game folder> [seconds]");
        std::process::exit(2);
    };
    let seconds = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10);
    // `--dump-frame out.png` writes what the display is showing when the run ends.
    let dump = args.iter().position(|a| a == "--dump-frame").and_then(|i| args.get(i + 1)).map(std::path::PathBuf::from);
    match xbcl_runner::run_xbe(std::path::Path::new(path), seconds, dump.as_deref()) {
        Ok(report) => print!("{report}"),
        Err(e) if e.starts_with(xbcl_runner::ADDRESS_CLASH) => {
            let attempt: u32 = std::env::var(RETRY_ENV).ok().and_then(|v| v.parse().ok()).unwrap_or(0);
            if attempt < RETRIES {
                if let Ok(status) = std::process::Command::new(std::env::current_exe().unwrap_or_default()).args(&args).env(RETRY_ENV, (attempt + 1).to_string()).status() {
                    std::process::exit(status.code().unwrap_or(1));
                }
            }
            eprintln!("{e}");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
