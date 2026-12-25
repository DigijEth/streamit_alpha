//! `xbcl-run32 <game.xbe or its folder> [seconds]`: runs an original-Xbox
//! game for a while (default 10 s) and reports how it ended; `--dump-frame
//! out.png` also saves the picture the display is showing. Build with
//! `--target i686-pc-windows-msvc`.

/// The game wants its code at 0x10000, and Windows sometimes already has
/// something of its own there (it places a few things at random low addresses).
/// The catch is that the layout is decided per *program file*, not per launch:
/// running the same file again gives the same clash. A copy of the file under a
/// new name gets a fresh layout, so on a clash the program runs a temporary
/// copy of itself, a few times if need be.
const RETRIES: u32 = 8;
const RETRY_ENV: &str = "XBCL_RUN32_ATTEMPT";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: xbcl-run32 <game.xbe or game folder> [seconds] [--dump-frame out.png]");
        std::process::exit(2);
    };
    let seconds = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10);
    if let Some(script) = args.iter().position(|a| a == "--press").and_then(|i| args.get(i + 1)) {
        std::env::set_var("XBCL_PRESS", script);
    }
    // `--mount C=folder` (repeatable) shows a folder on this PC as that drive.
    let mounts: Vec<String> = args.windows(2).filter(|w| w[0] == "--mount").map(|w| w[1].clone()).collect();
    if !mounts.is_empty() {
        std::env::set_var("XBCL_MOUNTS", mounts.join(";"));
    }
    // `--window` shows the picture in a window (arrow keys, Enter, Z, X, A, S, Q, W, Esc); with no
    // time given it runs until the window is closed.
    let windowed = args.iter().any(|a| a == "--window");
    if windowed {
        std::env::set_var("XBCL_WINDOW", "1");
    }
    let seconds = if windowed && args.get(1).is_none_or(|s| s.starts_with("--")) { 86_400 } else { seconds };
    let dump = args.iter().position(|a| a == "--dump-frame").and_then(|i| args.get(i + 1)).map(std::path::PathBuf::from);
    match xbcl_runner::run_xbe(std::path::Path::new(path), seconds, dump.as_deref()) {
        Ok(report) => print!("{report}"),
        Err(e) if e.starts_with(xbcl_runner::ADDRESS_CLASH) => {
            let attempt: u32 = std::env::var(RETRY_ENV).ok().and_then(|v| v.parse().ok()).unwrap_or(0);
            if attempt < RETRIES {
                if let Some(code) = run_a_copy(&args, attempt + 1) {
                    std::process::exit(code);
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

/// Runs a uniquely named copy of this program with the same arguments and
/// returns its exit code (`None` if the copy couldn't be made or started).
fn run_a_copy(args: &[String], attempt: u32) -> Option<i32> {
    let me = std::env::current_exe().ok()?;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.subsec_nanos();
    let copy = std::env::temp_dir().join(format!("xbcl-run32-{}-{attempt}-{nanos}.exe", std::process::id()));
    std::fs::copy(&me, &copy).ok()?;
    let home = me.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let home = std::env::var_os("XBCL_HOME").map(std::path::PathBuf::from).unwrap_or(home);
    let status = std::process::Command::new(&copy).env("XBCL_HOME", &home).env("XBCL_EXE", std::env::var_os("XBCL_EXE").unwrap_or(me.clone().into_os_string())).args(args).env(RETRY_ENV, attempt.to_string()).status();
    let _ = std::fs::remove_file(&copy);
    status.ok().map(|s| s.code().unwrap_or(1))
}
