//! IronFarm: runs IronRook self-play datagen on many machines and collects the
//! games in one place. One program with three roles: the client (on every
//! machine that makes data), `ironfarm admin` (the farm owner's controls) and
//! `ironfarm server` (the farm itself).

mod cli;
mod proto;
mod server;

use clap::Parser;
use cli::Command;

fn main() {
    let args = cli::Cli::parse();
    let rt = tokio::runtime::Runtime::new().expect("start the async runtime");
    let result = match args.command {
        Command::Server(s) => rt.block_on(server::run(&s.config)),
        cmd => {
            eprintln!("ironfarm {}: `{}` is not built yet (version 0.1 is in progress).", env!("CARGO_PKG_VERSION"), cmd.name());
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}
