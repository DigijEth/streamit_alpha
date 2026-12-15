//! `xbcl-run32 <game.xbe or its folder> [seconds]`: runs an original-Xbox
//! game for a while (default 10 s) and reports how it ended. Build with
//! `--target i686-pc-windows-msvc`.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: xbcl-run32 <game.xbe or game folder> [seconds]");
        std::process::exit(2);
    };
    let seconds = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10);
    match xbcl_runner::run_xbe(std::path::Path::new(path), seconds) {
        Ok(report) => print!("{report}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
