//! IronFarm: runs IronRook self-play datagen on many machines and collects the
//! games in one place. One program with three roles: the client (on every
//! machine that makes data), `ironfarm admin` (the farm owner's controls) and
//! `ironfarm server` (the farm itself).

mod cli;

use clap::Parser;

fn main() {
    let args = cli::Cli::parse();
    let code = match args.command {
        cmd => {
            eprintln!("ironfarm {}: `{}` is not built yet (version 0.1 is in progress).", env!("CARGO_PKG_VERSION"), cmd.name());
            2
        }
    };
    std::process::exit(code);
}
