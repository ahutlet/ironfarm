//! The command line: every command, its options and its help text.
//!
//! The top-level help is written by hand so commands are grouped by who uses
//! them; each command's own help (`ironfarm <command> --help`) comes from the
//! doc comments below, with real examples after the options.

use clap::{Args, Parser, Subcommand};

const TOP_HELP: &str = "\
IronFarm runs IronRook self-play games on many machines and collects them in one
place, for training IronRook's nets.

Usage: ironfarm <command> [options]

On a machine that makes data:
  join      Connect this machine to a farm with a key
  status    Show what this machine is doing
  pause     Stop working for a while, or until resumed
  resume    Start working again after a pause
  limit     Set the most threads and the hours the farm may use here
  ui        Open this machine's status page in a browser
  service   Start IronFarm with the computer (install, remove, status)
  logs      Show recent activity
  update    Update IronFarm itself
  leave     Stop, disconnect from the farm and forget the key

For the farm's owner:
  admin     Manage the farm: machines, runs, keys, backups
  server    Run the farm server

Every command has its own help: ironfarm <command> --help
Add --json to status, logs and admin commands to get output for scripts.

Getting started on a new machine:
  ironfarm join if_xxxxxxxxxxxx     (the key comes from the farm's owner)
  ironfarm service install          (keeps it running after restarts)
";

#[derive(Parser)]
#[command(name = "ironfarm", version, override_help = TOP_HELP, disable_help_subcommand = true)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Connect this machine to a farm.
    ///
    /// The key comes from the farm's owner (Keys page of the dashboard). It is
    /// stored in this machine's IronFarm folder and sent with every request.
    #[command(after_help = "Examples:\n  ironfarm join if_7kQ2mX9vRt4pLw8Z\n  ironfarm join if_7kQ2mX9vRt4pLw8Z --server https://farm.example.org --name garage-pc")]
    Join(Join),

    /// Show what this machine is doing: the run, threads in use, positions per
    /// hour, what has been sent and what is waiting.
    #[command(after_help = "Examples:\n  ironfarm status\n  ironfarm status --json")]
    Status(Output),

    /// Stop working: the games in progress are finished and sent, then nothing
    /// runs until the time is up or `ironfarm resume`.
    #[command(after_help = "Examples:\n  ironfarm pause            (until resumed)\n  ironfarm pause --for 2h\n  ironfarm pause --until 08:00")]
    Pause(Pause),

    /// Start working again after a pause.
    Resume,

    /// Set this machine's limits. The farm never uses more threads, and only
    /// works in the allowed hours. Limits are kept here; the farm cannot raise
    /// them.
    #[command(after_help = "Examples:\n  ironfarm limit                        (show the current limits)\n  ironfarm limit --threads 8\n  ironfarm limit --hours 22:00-08:00\n  ironfarm limit --hours any --on-battery pause")]
    Limit(Limit),

    /// Open this machine's status page (only reachable from this computer).
    #[command(after_help = "The page is at http://localhost:7979 while IronFarm runs.")]
    Ui,

    /// Start IronFarm with the computer: a systemd user service on Linux, a
    /// login item on macOS, a service on Windows.
    #[command(after_help = "Examples:\n  ironfarm service install\n  ironfarm service status\n  ironfarm service remove")]
    Service(Service),

    /// Show recent activity: uploads, run changes, problems.
    #[command(after_help = "Examples:\n  ironfarm logs\n  ironfarm logs --lines 200\n  ironfarm logs --json")]
    Logs(Logs),

    /// Download and install the latest IronFarm, then restart it.
    Update,

    /// Stop, send what is waiting, disconnect from the farm and forget the key.
    /// The games already sent stay with the farm.
    Leave(Leave),

    /// Manage the farm (needs the owner's admin key).
    #[command(subcommand)]
    Admin(Admin),

    /// Run the farm server: receives games from the machines, keeps them, backs
    /// them up to Hugging Face and serves the dashboard.
    #[command(after_help = "Settings come from the file given with --config (see docs/server.md);\nsecrets such as tokens can come from the environment instead.\n\nExample:\n  ironfarm server --config /etc/ironfarm/server.toml")]
    Server(ServerArgs),
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Command::Join(_) => "join",
            Command::Status(_) => "status",
            Command::Pause(_) => "pause",
            Command::Resume => "resume",
            Command::Limit(_) => "limit",
            Command::Ui => "ui",
            Command::Service(_) => "service",
            Command::Logs(_) => "logs",
            Command::Update => "update",
            Command::Leave(_) => "leave",
            Command::Admin(_) => "admin",
            Command::Server(_) => "server",
        }
    }
}

#[derive(Args)]
pub struct Join {
    /// The key from the farm's owner (starts with if_).
    pub key: String,
    /// The farm's address.
    #[arg(long, default_value = "https://farm.ironrook.dev")]
    pub server: String,
    /// The name this machine shows on the dashboard [default: this computer's name].
    #[arg(long)]
    pub name: Option<String>,
}

#[derive(Args)]
pub struct Output {
    /// Print JSON instead of text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct Pause {
    /// Pause for this long, e.g. 30m, 2h, 1d.
    #[arg(long = "for", value_name = "DURATION", conflicts_with = "until")]
    pub duration: Option<String>,
    /// Pause until this time today (or tomorrow if it has passed), e.g. 08:00.
    #[arg(long, value_name = "HH:MM")]
    pub until: Option<String>,
}

#[derive(Args)]
pub struct Limit {
    /// The most threads IronFarm may use [default: all but one].
    #[arg(long)]
    pub threads: Option<u32>,
    /// When it may work: "any", or a range like 22:00-08:00.
    #[arg(long, value_name = "any|HH:MM-HH:MM")]
    pub hours: Option<String>,
    /// What to do on battery power.
    #[arg(long, value_name = "pause|run")]
    pub on_battery: Option<String>,
}

#[derive(Args)]
pub struct Service {
    #[command(subcommand)]
    pub action: ServiceAction,
}

#[derive(Subcommand)]
pub enum ServiceAction {
    /// Start IronFarm with the computer, and start it now.
    Install,
    /// Stop it and no longer start it with the computer.
    Remove,
    /// Show whether it is installed and running.
    Status,
}

#[derive(Args)]
pub struct Logs {
    /// How many lines to show.
    #[arg(long, default_value_t = 50)]
    pub lines: usize,
    /// Print JSON instead of text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct Leave {
    /// Do not ask for confirmation.
    #[arg(long)]
    pub yes: bool,
}

/// The farm owner's commands. They talk to the server with the admin key
/// (from `ironfarm admin login`, or the IRONFARM_ADMIN_KEY variable).
#[derive(Subcommand)]
pub enum Admin {
    /// Save the farm's address and the admin key on this computer.
    #[command(after_help = "Example:\n  ironfarm admin login https://farm.ironrook.dev")]
    Login {
        /// The farm's address.
        server: String,
    },
    /// The whole farm at a glance: rate, today, the current run, machines, backups.
    #[command(after_help = "Examples:\n  ironfarm admin status\n  ironfarm admin status --json")]
    Status(Output),
    /// List machines with their status, limits and rate.
    #[command(after_help = "Examples:\n  ironfarm admin machines\n  ironfarm admin machines --json")]
    Machines(Output),
    /// Runs: list them, start a new one, pause or resume one.
    #[command(subcommand)]
    Runs(AdminRuns),
    /// Keys: make one for a new machine, list them, revoke one.
    #[command(subcommand)]
    Keys(AdminKeys),
    /// Backups to Hugging Face: what is waiting, recent pushes, push now.
    #[command(subcommand)]
    Backups(AdminBackups),
}

#[derive(Subcommand)]
pub enum AdminRuns {
    /// List runs, newest first.
    List(Output),
    /// Start a new run; every machine switches to it after its current games.
    #[command(after_help = "Example:\n  ironfarm admin runs new gen18 --net TF17-1024.nnue --nodes 5000 --options \"unique_starts=1 plausible=50\"")]
    New {
        /// The run's name, e.g. gen18.
        name: String,
        /// The net file (uploaded to the server first) or its name on the server.
        #[arg(long)]
        net: String,
        /// Nodes searched for every move.
        #[arg(long, default_value_t = 5000)]
        nodes: u32,
        /// Other `ironrook datagen` options, passed as they are.
        #[arg(long, default_value = "")]
        options: String,
    },
    /// Pause a run on every machine.
    Pause { name: String },
    /// Resume a paused run.
    Resume { name: String },
}

#[derive(Subcommand)]
pub enum AdminKeys {
    /// Make a key for a new machine and print the install line to send its owner.
    #[command(after_help = "Example:\n  ironfarm admin keys new desktop-5")]
    New {
        /// A name for the key, usually the machine's.
        name: String,
        /// Also allow timed test games (for machines with steady speed).
        #[arg(long)]
        tests: bool,
    },
    /// List keys with the machines using them and their last contact.
    List(Output),
    /// Revoke a key: its machines stop at their next contact. Their data stays.
    Revoke { name: String },
}

#[derive(Subcommand)]
pub enum AdminBackups {
    /// What is waiting, the last pushes and the farm's disk.
    Status(Output),
    /// Push everything waiting to Hugging Face now, then verify it.
    PushNow,
}

#[derive(Args)]
pub struct ServerArgs {
    /// The server's settings file.
    #[arg(long, default_value = "ironfarm.toml")]
    pub config: String,
}
