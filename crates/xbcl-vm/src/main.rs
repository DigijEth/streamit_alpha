//! `xbcl-vm <mcpx_rom.bin> <bios.bin>`: boots the original Xbox's own firmware in a virtual
//! machine and reports what the hardware is asked for along the way. Work in progress: the
//! devices the firmware needs are added one by one as the log shows them.

mod machine;
mod whp;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: xbcl-vm <mcpx_rom.bin> <bios.bin> [max exits]");
        std::process::exit(2);
    }
    let max_exits = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(2000u64);
    let (mcpx, bios) = match (std::fs::read(&args[0]), std::fs::read(&args[1])) {
        (Ok(m), Ok(b)) => (m, b),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("can't read an image: {e}");
            std::process::exit(1);
        }
    };
    match machine::boot(&mcpx, &bios, max_exits) {
        Ok(report) => print!("{report}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
