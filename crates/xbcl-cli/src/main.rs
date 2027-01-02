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
        Some("hdd") => match xbcl_cli::hdd(&args[1..]) {
            Ok(text) => print!("{text}"),
            Err(message) => {
                eprintln!("{message}");
                std::process::exit(1);
            }
        },
        Some("iso") => match xbcl_cli::iso(&args[1..]) {
            Ok(text) => print!("{text}"),
            Err(message) => {
                eprintln!("{message}");
                std::process::exit(1);
            }
        },
        // Not in the usage text on purpose. If you know, you know.
        Some("xyzzy") => println!("A hollow voice says \"Plugh.\""),
        _ => {
            eprintln!("usage: xbcl inspect <game file or folder>");
            std::process::exit(2);
        }
    }
}
