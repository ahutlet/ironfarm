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
  run       Work in the foreground (what the service runs)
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
  admin     Manage the farm: machines, runs, keys, data, backups, users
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

    /// Work in the foreground until stopped (Ctrl-C): what `ironfarm service`
    /// and the Docker image run. Joins first if IRONFARM_KEY is set and this
    /// machine has not joined yet.
    #[command(after_help = "Examples:\n  ironfarm run\n  IRONFARM_KEY=if_7kQ2mX9vRt4pLw8Z ironfarm run      (Docker, or a one-off machine)")]
    Run,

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
    /// them unless you allow it (--remote allow).
    #[command(after_help = "Examples:\n  ironfarm limit                        (show the current limits)\n  ironfarm limit --threads 8\n  ironfarm limit --hours 22:00-08:00\n  ironfarm limit --hours any --on-battery pause\n  ironfarm limit --remote allow         (your own machine: change it from the dashboard)")]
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

    /// Finish the games in progress, send what is waiting, disconnect from the
    /// farm, forget the key and remove the service. The games already sent stay
    /// with the farm.
    Leave(Leave),

    /// Manage the farm (needs the owner's admin key).
    #[command(subcommand)]
    Admin(Admin),

    /// Run the farm server: receives games from the machines, keeps them, backs
    /// them up to Hugging Face and serves the dashboard.
    #[command(after_help = "Settings come from the file given with --config (see docs/server.md);\nsecrets such as tokens can come from the environment instead.\n\nExample:\n  ironfarm server --config /etc/ironfarm/server.toml")]
    Server(ServerArgs),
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
    /// Let the farm's owner change this machine's limits (threads, hours,
    /// battery) from the dashboard, as `ironfarm limit --remote allow`.
    #[arg(long)]
    pub remote_limits: bool,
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
    /// The most threads IronFarm may use [default: all of them].
    #[arg(long)]
    pub threads: Option<u32>,
    /// When it may work: "any", or a range like 22:00-08:00.
    #[arg(long, value_name = "any|HH:MM-HH:MM")]
    pub hours: Option<String>,
    /// What to do on battery power.
    #[arg(long, value_name = "pause|run")]
    pub on_battery: Option<String>,
    /// Whether the farm may run engine builds of its own here. Normally only
    /// builds in a published IronRook release are accepted; allow this only if
    /// you trust the farm's owner with this computer.
    #[arg(long, value_name = "allow|refuse")]
    pub custom_builds: Option<String>,
    /// Whether the farm's owner may change these limits (threads, hours,
    /// battery) from the dashboard. Refused unless you allow it here; what you
    /// set here afterwards still counts.
    #[arg(long, value_name = "allow|refuse")]
    pub remote: Option<String>,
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
    /// Do not wait for the farm to have the last games (when it cannot be reached).
    #[arg(long)]
    pub now: bool,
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
    /// Change the limits of a machine whose own settings allow it (on that
    /// machine: `ironfarm limit --remote allow`). Applies within a minute or two.
    #[command(after_help = "Examples:\n  ironfarm admin limit desktop-5 --threads 6\n  ironfarm admin limit desktop-5 --hours 22:00-08:00")]
    Limit(AdminLimit),
    /// Runs: list them, start a new one, pause or resume one.
    #[command(subcommand)]
    Runs(AdminRuns),
    /// Keys: make one for a new machine, list them, revoke or delete one.
    #[command(subcommand)]
    Keys(AdminKeys),
    /// Nets and IronRook builds the machines download: list or add them.
    #[command(subcommand)]
    Files(AdminFiles),
    /// Backups to Hugging Face: what is waiting, recent pushes, push now.
    #[command(subcommand)]
    Backups(AdminBackups),
    /// The farm's game files: what is on disk and on Hugging Face; free or delete.
    #[command(subcommand)]
    Data(AdminData),
    /// Dashboard accounts: list, add, reset a password, remove.
    #[command(subcommand)]
    Users(AdminUsers),
}

#[derive(Subcommand)]
pub enum AdminUsers {
    /// List the dashboard's accounts.
    List(Output),
    /// Add an account (asks for its password).
    #[command(after_help = "Example:\n  ironfarm admin users add alex")]
    Add { name: String },
    /// Set a new password for an account (asks for it) and sign it out everywhere.
    #[command(after_help = "For a forgotten password: this works with the admin key.\n\nExample:\n  ironfarm admin users passwd alex")]
    Passwd { name: String },
    /// Remove an account.
    Remove { name: String },
}

#[derive(Subcommand)]
pub enum AdminFiles {
    /// List the nets and engine builds on the server.
    List(Output),
    /// Upload a net or an IronRook build. Machines download it from the farm,
    /// never from anywhere else, and check its checksum.
    #[command(after_help = "Examples:\n  ironfarm admin files add nets/TF17-1024.nnue --kind net\n  ironfarm admin files add ironrook-linux-avx512 --kind engine --platform linux-avx512 --version 1.3.0\n\nPlatforms: linux-avx512, linux-avx2, linux-arm64, windows-avx2, macos-arm64, macos-avx2")]
    Add {
        /// The file to upload.
        path: String,
        /// What it is.
        #[arg(long, value_name = "net|engine")]
        kind: String,
        /// The name it is known by [default: the file name without its extension].
        #[arg(long)]
        name: Option<String>,
        /// Which machines can run it (engines only).
        #[arg(long)]
        platform: Option<String>,
        /// The IronRook version (engines only), e.g. 1.3.0.
        #[arg(long)]
        version: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum AdminRuns {
    /// List runs, newest first.
    List(Output),
    /// Start a new run; every machine switches to it after its current games.
    #[command(after_help = "Example:\n  ironfarm admin runs new gen18 --engine v1.2.2 --net TF17-1024 --options \"unique_starts=1 plausible=50\"\n\nThe builds come from that IronRook release on GitHub and the net from its nets release; the farm\ndownloads them, measures the bench, then switches every machine over. `runs list` shows progress.\n\nIn --options, shard=auto gives each machine its own slice of openings (IronRook 1.2.3 or later),\nso no two machines play the same opening.")]
    New {
        /// The run's name, e.g. gen18.
        name: String,
        /// A net on IronRook's nets release, e.g. TF17-1024.
        #[arg(long)]
        net: String,
        /// The IronRook release to run, e.g. v1.2.2 (its builds come from GitHub).
        #[arg(long)]
        engine: String,
        /// The bench node count; the farm measures it when left out.
        #[arg(long)]
        bench: Option<u64>,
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

#[derive(Args)]
pub struct AdminLimit {
    /// The machine's name, as `ironfarm admin machines` shows it.
    pub machine: String,
    /// The most threads it may use.
    #[arg(long)]
    pub threads: Option<u32>,
    /// When it may work: "any", or a range like 22:00-08:00 (that machine's time).
    #[arg(long, value_name = "any|HH:MM-HH:MM")]
    pub hours: Option<String>,
    /// What to do on battery power.
    #[arg(long, value_name = "pause|run")]
    pub on_battery: Option<String>,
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
    /// Delete a revoked key that no machine has used. Its name can be used again.
    Delete { name: String },
}

#[derive(Subcommand)]
pub enum AdminBackups {
    /// What is waiting, the last pushes and the farm's disk.
    Status(Output),
    /// Push everything waiting to Hugging Face now, then verify it.
    PushNow,
}

#[derive(Subcommand)]
pub enum AdminData {
    /// Every machine's file for every run: on disk, verified on Hugging Face, only here.
    List(Output),
    /// Free the part of a file already verified on Hugging Face.
    #[command(after_help = "Example:\n  ironfarm admin data free gen18 oci-e5-1")]
    Free { run: String, machine: String },
    /// Delete a machine's whole file for a run.
    #[command(after_help = "When part of the file is not on Hugging Face, --confirm must repeat the run's name.\n\nExample:\n  ironfarm admin data delete gen17 old-laptop --confirm gen17")]
    Delete {
        run: String,
        machine: String,
        #[arg(long, default_value = "")]
        confirm: String,
    },
}

#[derive(Args)]
pub struct ServerArgs {
    /// The server's settings file.
    #[arg(long, default_value = "ironfarm.toml")]
    pub config: String,
}
