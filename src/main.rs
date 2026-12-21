//! IronFarm: runs IronRook self-play datagen on many machines and collects the
//! games in one place. One program with three roles: the client (on every
//! machine that makes data), `ironfarm admin` (the farm owner's controls) and
//! `ironfarm server` (the farm itself).

mod admin;
mod cli;
mod client;
mod proto;
mod server;

use clap::Parser;
use cli::Command;
use client::commands;

fn main() {
    let args = cli::Cli::parse();
    let rt = tokio::runtime::Runtime::new().expect("start the async runtime");
    let result = match args.command {
        Command::Join(j) => rt.block_on(commands::join(j)),
        Command::Run => rt.block_on(client::run()),
        Command::Status(o) => commands::status(o.json),
        Command::Pause(p) => commands::pause(p),
        Command::Resume => commands::resume(),
        Command::Limit(l) => commands::limit(l),
        Command::Ui => commands::ui(),
        Command::Service(s) => client::service::run(s.action),
        Command::Logs(l) => commands::logs(l.lines, l.json),
        Command::Leave(l) => commands::leave(l.yes),
        Command::Admin(a) => rt.block_on(admin::run(a)),
        Command::Server(s) => rt.block_on(server::run(&s.config)),
        Command::Update => {
            println!("Self-update arrives with the first release. Until then, download the newest build from\nhttps://github.com/ahutlet/ironfarm/releases");
            Ok(())
        }
    };
    if let Err(e) = result {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}
