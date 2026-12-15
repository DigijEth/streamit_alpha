//! `xbcl`: StreamIt's Xbox compatibility layer tool.
//!
//! ```text
//! xbcl inspect <game file or folder>
//! ```

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("inspect") if args.len() == 2 => match xbcl_cli::inspect(std::path::Path::new(&args[1])) {
            Ok(report) => print!("{report}"),
            Err(message) => {
                eprintln!("{message}");
                std::process::exit(1);
            }
        },
        _ => {
            eprintln!("usage: xbcl inspect <game file or folder>");
            std::process::exit(2);
        }
    }
}
