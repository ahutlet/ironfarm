//! A whole farm in a temporary folder: the real server and clients, with a
//! stand-in engine (fake_ironrook.py) and a stand-in Hugging Face (fakehub/).
//! What is checked, whatever is killed, cut short or copied: the farm's copy
//! of every machine's games is whole games only, none missing, none twice,
//! and what is on the hub is the same bytes.
#![cfg(unix)]

use rusqlite::Connection;
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

const BIN: &str = env!("CARGO_BIN_EXE_ironfarm");
const ROOT: &str = env!("CARGO_MANIFEST_DIR");

fn free_port() -> u16 { std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port() }

fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(x) = f() {
            return x;
        }
        assert!(Instant::now() < end, "waited a minute for: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The games in a file; panics when it does not end on a whole game.
fn games(b: &[u8]) -> Vec<&[u8]> {
    let (mut v, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let end = i + 34 + 4 * u16::from_le_bytes([b[i + 32], b[i + 33]]) as usize;
        assert!(end <= b.len(), "cut inside a game");
        assert_eq!(b[i..i + 8].iter().map(|x| x.count_ones()).sum::<u32>(), 3, "not one of the engine's games");
        v.push(&b[i..end]);
        i = end;
    }
    v
}

struct Farm { dir: PathBuf, url: String, server: Option<Child>, key: String }

impl Farm {
    fn new(name: &str) -> Farm {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("ironfarm-farm-{}-{}-{name}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("hub/files")).unwrap();
        let port = free_port();
        fs::write(dir.join("ironfarm.toml"), format!(
            "listen = \"127.0.0.1:{port}\"\ndata_dir = \"{0}/data\"\npublic_url = \"http://127.0.0.1:{port}\"\npoll_seconds = 1\n\
             hf_repo = \"user/dataset\"\nbackup_min_bytes = 1\nbackup_time = \"never\"\nhf_helper = \"{ROOT}/tools/hf_push.py\"\n", dir.display())).unwrap();
        let mut f = Farm { dir, url: format!("http://127.0.0.1:{port}"), server: None, key: String::new() };
        f.start();
        let log = f.dir.join("server.log");
        f.key = wait("the admin key", || fs::read_to_string(&log).ok()?.split_whitespace().find(|w| w.starts_with("ifa_")).map(String::from));
        for (i, p) in ["linux-avx512", "linux-avx2", "linux-arm64", "macos-arm64", "macos-avx2"].iter().enumerate() {
            let exe = f.dir.join(format!("engine-{p}"));
            let script = fs::read_to_string(format!("{ROOT}/tests/fake_ironrook.py")).unwrap();
            fs::write(&exe, format!("{script}# {i}\n")).unwrap();
            f.admin(&["files", "add", exe.to_str().unwrap(), "--kind", "engine", "--platform", p, "--version", "v0.0.0-test"]);
        }
        fs::write(f.dir.join("net1.nnue"), b"a net").unwrap();
        f.admin(&["files", "add", f.dir.join("net1.nnue").to_str().unwrap(), "--kind", "net"]);
        f
    }

    fn start(&mut self) {
        let log = fs::OpenOptions::new().create(true).append(true).open(self.dir.join("server.log")).unwrap();
        self.server = Some(Command::new(BIN).args(["server", "--config"]).arg(self.dir.join("ironfarm.toml"))
            .env("HF_TOKEN", "x").env("FAKE_HUB", self.dir.join("hub")).env("PYTHONPATH", format!("{ROOT}/tests/fakehub")).env("PYTHONDONTWRITEBYTECODE", "1")
            .stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap());
        let addr = self.url.trim_start_matches("http://").to_string();
        wait("the server", || std::net::TcpStream::connect(&addr).ok());
    }

    /// As a power cut: no chance to finish anything.
    fn cut(&mut self) {
        let mut s = self.server.take().unwrap();
        s.kill().unwrap();
        s.wait().unwrap();
    }

    fn try_admin(&self, args: &[&str]) -> Result<String, String> {
        let o = Command::new(BIN).arg("admin").args(args).env("IRONFARM_SERVER", &self.url).env("IRONFARM_ADMIN_KEY", &self.key)
            .env("IRONFARM_DATA", self.dir.join("admin")).output().unwrap();
        let text = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
        if o.status.success() { Ok(text) } else { Err(text) }
    }

    fn admin(&self, args: &[&str]) -> String { self.try_admin(args).unwrap_or_else(|e| panic!("admin {args:?}: {e}")) }

    /// Pushes everything waiting and waits for the outcome.
    fn backup(&self) -> bool {
        let last = || self.db().query_row("SELECT COUNT(*), COALESCE(SUM(ok), 0) FROM backup_runs", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).unwrap();
        let before = last();
        wait("the backup to start", || self.try_admin(&["backups", "push-now"]).ok());
        let now = wait("the backup to end", || Some(last()).filter(|n| n.0 > before.0));
        now.1 > before.1
    }

    fn new_key(&self, name: &str) -> String {
        let text = self.admin(&["keys", "new", name]);
        text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').find(|w| w.starts_with("if_")).expect("a key").into()
    }

    fn new_run(&self, name: &str) {
        self.admin(&["runs", "new", name, "--engine", "v0.0.0-test", "--net", "net1", "--options", "unique_starts=1 shard=auto"]);
        wait("the run to start", || self.admin(&["runs", "list"]).lines().any(|l| l.starts_with(name) && l.contains("active")).then_some(()));
    }

    fn db(&self) -> Connection {
        let c = Connection::open(self.dir.join("data/ironfarm.db")).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c
    }

    /// (id, name) of every machine.
    fn machines(&self) -> Vec<(i64, String)> {
        self.db().prepare("SELECT id, name FROM machines ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect()
    }

    fn file(&self, run: &str, id: i64) -> PathBuf { self.dir.join(format!("data/runs/{run}/{id}.games")) }
    fn held(&self, run: &str, id: i64) -> Vec<u8> { fs::read(self.file(run, id)).unwrap_or_default() }

    /// Waits until the farm holds `more` bytes more of a machine's file.
    fn grow(&self, run: &str, id: i64, more: usize) {
        let from = self.held(run, id).len();
        wait(&format!("{more} more bytes of machine {id}'s games"), || (self.held(run, id).len() >= from + more).then_some(()));
    }

    /// The parts of a machine's file on the hub, put together.
    fn on_hub(&self, prefix: &str) -> Vec<u8> {
        let mut parts: Vec<PathBuf> = fs::read_dir(self.dir.join("hub/files").join(prefix.split('/').next().unwrap())).into_iter().flatten().flatten().map(|e| e.path())
            .filter(|p| p.to_string_lossy().contains(prefix)).collect();
        parts.sort();
        let o = Command::new("python3").args(["-c", "import sys, zlib\nfor p in sys.argv[1:]: sys.stdout.buffer.write(zlib.decompress(open(p, 'rb').read()))"]).args(&parts).output().unwrap();
        assert!(o.status.success());
        o.stdout
    }
}

impl Drop for Farm {
    fn drop(&mut self) {
        if let Some(mut s) = self.server.take() {
            let _ = s.kill();
            let _ = s.wait();
        }
        if std::thread::panicking() {
            eprintln!("--- server log ({})\n{}", self.dir.display(), fs::read_to_string(self.dir.join("server.log")).unwrap_or_default());
        } else {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

struct Machine { dir: PathBuf, child: Option<Child>, port: u16, clear_below: &'static str }

impl Machine {
    fn at(dir: PathBuf) -> Machine {
        fs::create_dir_all(&dir).unwrap();
        Machine { dir, child: None, port: free_port(), clear_below: "0" }
    }

    fn join(farm: &Farm, folder: &str, key: &str, name: &str) -> Machine {
        let m = Machine::at(farm.dir.join(folder));
        m.cmd(&["join", key, "--server", &farm.url, "--name", name]);
        m.cmd(&["limit", "--threads", "1", "--on-battery", "run", "--custom-builds", "allow"]);
        m
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.args(args).env("IRONFARM_DATA", &self.dir).env("IRONFARM_UPLOAD_SECONDS", "1").env("IRONFARM_RETRY_SECONDS", "2")
            .env("IRONFARM_UI_PORT", self.port.to_string()).env("IRONFARM_CLEAR_BELOW_MB", self.clear_below)
            .env_remove("IRONFARM_KEY").env_remove("IRONFARM_SERVER");
        c
    }

    fn cmd(&self, args: &[&str]) -> String {
        let o = self.command(args).output().unwrap();
        let text = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success(), "{args:?}: {text}");
        text
    }

    fn run(&mut self) {
        let out = fs::OpenOptions::new().create(true).append(true).open(self.dir.join("out.log")).unwrap();
        self.child = Some(self.command(&["run"]).stdin(Stdio::null()).stdout(out.try_clone().unwrap()).stderr(out).spawn().unwrap());
    }

    /// Ends on request: finishes its games and sends them.
    fn stop(&mut self) {
        let mut c = self.child.take().unwrap();
        assert!(Command::new("kill").args(["-TERM", &c.id().to_string()]).status().unwrap().success());
        assert!(c.wait().unwrap().success());
    }

    /// As a power cut: client and engine end at once.
    fn cut(&mut self, run: &str) {
        let mut c = self.child.take().unwrap();
        c.kill().unwrap();
        c.wait().unwrap();
        // Linux ends the engine with its parent; elsewhere the next client asks it to stop.
        let file = self.file(run);
        let mut size = u64::MAX;
        wait("the engine to end", || {
            if !cfg!(target_os = "linux") {
                let _ = fs::write(format!("{}.stop", file.display()), b"");
            }
            let now = fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
            std::thread::sleep(Duration::from_millis(300));
            let same = now == size;
            size = now;
            same.then_some(())
        });
    }

    fn file(&self, run: &str) -> PathBuf { self.dir.join(format!("runs/{run}.games")) }
    fn games(&self, run: &str) -> Vec<u8> { fs::read(self.file(run)).unwrap_or_default() }
    fn status(&self) -> serde_json::Value { fs::read(self.dir.join("state.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default() }
}

impl Drop for Machine {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
            for e in fs::read_dir(self.dir.join("runs")).into_iter().flatten().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "games")) {
                let _ = fs::write(format!("{}.stop", e.path().display()), b"");
            }
        }
        if std::thread::panicking() {
            eprintln!("--- {}\n{}", self.dir.display(), fs::read_to_string(self.dir.join("out.log")).unwrap_or_default());
        }
    }
}

fn append(p: &Path, b: &[u8]) { fs::OpenOptions::new().append(true).open(p).unwrap().write_all(b).unwrap(); }

/// Half a game, as a write that was cut short leaves it.
fn half_a_game() -> Vec<u8> {
    let mut g = vec![0u8; 34];
    g[..8].copy_from_slice(&(1u64 << 4 | 1 << 12 | 1 << 60).to_le_bytes());
    (g[8], g[9], g[32]) = (5, 13, 80);
    g.extend([7; 100]);
    g
}

#[test]
fn nothing_is_lost_or_doubled() {
    let mut farm = Farm::new("lost");
    farm.new_run("gen1");
    let mut m = Machine::join(&farm, "m1", &farm.new_key("one"), "one");
    m.run();
    farm.grow("gen1", 1, 40_000);
    let args = fs::read_to_string(m.dir.join("runs/gen1.games.args")).unwrap();
    assert!(args.contains("unique_starts=1") && args.contains("threads=1") && !args.contains("shard"), "{args}");

    // The farm goes down, in the middle of writing an upload.
    farm.cut();
    append(&farm.file("gen1", 1), &half_a_game());
    std::thread::sleep(Duration::from_secs(3)); // the machine works on
    farm.start();
    farm.grow("gen1", 1, 40_000);
    assert!(m.games("gen1").starts_with(&farm.held("gen1", 1)), "the farm's copy is the machine's own file");

    // The machine is killed with half a game written.
    m.cut("gen1");
    append(&m.file("gen1"), &half_a_game());
    m.run();
    farm.grow("gen1", 1, 40_000);
    m.stop();
    assert_eq!(m.games("gen1"), farm.held("gen1", 1), "all sent when it stops");

    // A power cut that loses the end of the machine's file, sent already.
    let before = farm.held("gen1", 1);
    fs::File::options().write(true).open(m.file("gen1")).unwrap().set_len(before.len() as u64 * 6 / 10 + 5).unwrap();
    let kept = m.games("gen1").len();
    m.run();
    farm.grow("gen1", 1, 30_000);
    m.stop();
    let (now, own) = (farm.held("gen1", 1), m.games("gen1"));
    assert!(now.starts_with(&before));
    let new = now.len() - before.len();
    assert!(own.ends_with(&now[before.len()..]) && own.len() - new <= kept, "its new games follow what the farm had");
    let all = games(&now);
    assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len(), "no game twice");

    // A backup whose connection breaks before, then after the upload.
    let hub = farm.dir.join("hub");
    fs::write(hub.join("fail-before-commit"), b"").unwrap();
    assert!(!farm.backup());
    assert!(farm.on_hub("gen1/gen1-f01-p").is_empty());
    fs::write(hub.join("fail-after-commit"), b"").unwrap();
    assert!(!farm.backup());
    assert_eq!(farm.db().query_row("SELECT backed_up FROM sent", [], |r| r.get::<_, i64>(0)).unwrap(), 0, "not known to be there yet");
    m.run();
    farm.grow("gen1", 1, 20_000);
    assert!(farm.backup());
    let up = farm.on_hub("gen1/gen1-f01-p");
    assert!(up.len() > now.len() && farm.held("gen1", 1).starts_with(&up), "the hub holds the same bytes, none twice");
    assert_eq!(fs::read_to_string(hub.join("commits")).unwrap().lines().count(), 2);
    let safe = farm.db().query_row("SELECT backed_up FROM sent", [], |r| r.get::<_, i64>(0)).unwrap() as usize;
    assert_eq!(safe, up.len());
    m.stop();

    // A small disk: the machine clears what is on the hub, and goes on.
    let (before, had) = (farm.held("gen1", 1), games(&m.games("gen1")).len());
    let size = m.games("gen1").len();
    m.clear_below = "999999999";
    m.run();
    wait("the clearing", || (m.games("gen1").len() < size / 2).then_some(()));
    farm.grow("gen1", 1, 30_000);
    let left = m.games("gen1");
    let end = left.len() - games_end(&left);
    assert!(games(&left[..end]).len() >= had, "every game leaves its header for unique_starts");
    m.stop();
    let now = farm.held("gen1", 1);
    assert!(now.starts_with(&before) && m.games("gen1").ends_with(&now[before.len()..]));
    let all = games(&now);
    assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len(), "no game twice");

    // Freeing the farm's own disk changes nothing for the machine.
    farm.admin(&["data", "free", "gen1", "one"]);
    assert_eq!(farm.held("gen1", 1), now[safe..]);
    m.run();
    farm.grow("gen1", 1, 20_000);
    assert!(farm.backup());
    m.stop();
    assert!(farm.backup());
    let up = farm.on_hub("gen1/gen1-f01-p");
    assert_eq!(up[safe..], farm.held("gen1", 1));
    assert!(up.starts_with(&now));

    // Leaving: the last games go, then the key.
    m.run();
    wait("some unsent games", || (m.games("gen1").len() > left.len()).then_some(()));
    m.cmd(&["leave", "--yes"]);
    wait("the client to end", || m.child.as_mut().unwrap().try_wait().unwrap());
    m.child = None;
    assert!(!m.dir.join("config.json").exists());
    assert!(m.games("gen1").ends_with(&farm.held("gen1", 1)[up.len() - safe..]));
    let counted: (i64, i64) = farm.db().query_row("SELECT bytes, games FROM sent", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let held = farm.held("gen1", 1);
    assert_eq!(counted, ((safe + held.len()) as i64, (games(&up[..safe]).len() + games(&held).len()) as i64));
}

/// Bytes after the last whole game.
fn games_end(b: &[u8]) -> usize {
    let mut i = 0;
    while i + 34 <= b.len() {
        let end = i + 34 + 4 * u16::from_le_bytes([b[i + 32], b[i + 33]]) as usize;
        if end > b.len() { break; }
        i = end;
    }
    b.len() - i
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        if e.path().is_dir() { copy_dir(&e.path(), &to.join(e.file_name())); } else { fs::copy(e.path(), to.join(e.file_name())).unwrap(); }
    }
}

#[test]
fn computers_that_look_alike_stay_apart() {
    let farm = Farm::new("alike");
    farm.new_run("gen1");
    let key = farm.new_key("shared");
    // Two computers with one key and one name.
    let mut a = Machine::join(&farm, "a", &key, "vm");
    let mut b = Machine::join(&farm, "b", &key, "vm");
    a.run();
    b.run();
    farm.grow("gen1", 1, 20_000);
    farm.grow("gen1", 2, 20_000);
    assert_eq!(farm.machines(), [(1, "vm".into()), (2, "vm-2".into())]);
    wait("their own shards", || {
        let args = |m: &Machine| fs::read_to_string(m.dir.join("runs/gen1.games.args")).unwrap_or_default();
        (args(&a).contains("shard=0/2") && args(&b).contains("shard=1/2")).then_some(())
    });
    // A third made by copying the first one's disk.
    a.stop();
    copy_dir(&a.dir, &farm.dir.join("c"));
    let mut c = Machine::at(farm.dir.join("c"));
    a.run();
    c.run();
    wait("the copy to get a place of its own", || (farm.machines().len() == 3).then_some(()));
    farm.grow("gen1", 3, 20_000);
    farm.grow("gen1", 1, 20_000);
    for m in [&mut a, &mut b, &mut c] {
        m.stop();
    }
    let files: Vec<Vec<u8>> = (1..=3).map(|i| farm.held("gen1", i)).collect();
    let all: Vec<&[u8]> = files.iter().flat_map(|f| games(f)).collect();
    assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len(), "no game twice");
}

#[test]
fn a_new_key_continues_where_the_old_one_stopped() {
    let farm = Farm::new("key");
    farm.new_run("gen1");
    let mut m = Machine::join(&farm, "m", &farm.new_key("old"), "box");
    m.run();
    farm.grow("gen1", 1, 20_000);
    farm.admin(&["keys", "revoke", "old"]);
    wait("the machine to stop", || m.status()["why_idle"].as_str().is_some_and(|w| w.contains("key")).then_some(()));
    let key = farm.new_key("new");
    m.cmd(&["join", &key, "--server", &farm.url, "--name", "box"]);
    farm.grow("gen1", 1, 20_000);
    m.stop();
    assert_eq!(farm.machines(), [(1, "box".into())]);
    assert_eq!(farm.held("gen1", 1), m.games("gen1"));
}

#[test]
fn a_revoked_key_can_be_deleted() {
    let farm = Farm::new("delete");
    let names = || farm.db().prepare("SELECT name FROM keys ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<Result<Vec<String>, _>>().unwrap();
    let refused = |name: &str, why: &str| {
        let e = farm.try_admin(&["keys", "delete", name]).expect_err("refused");
        assert!(e.contains(why), "{name}: {e}");
    };
    farm.new_run("gen1");
    farm.new_key("spare");
    refused("spare", "revoke it first");
    refused("nobody", "no key called");
    // Its name is taken until it is deleted.
    farm.admin(&["keys", "revoke", "spare"]);
    assert!(farm.try_admin(&["keys", "new", "spare"]).is_err());
    farm.admin(&["keys", "delete", "spare"]);
    assert_eq!(names(), Vec::<String>::new());
    // A key that a machine has used stays, and so does the machine.
    let mut m = Machine::join(&farm, "m", &farm.new_key("spare"), "box");
    m.run();
    farm.grow("gen1", 1, 5_000);
    farm.admin(&["keys", "revoke", "spare"]);
    m.stop();
    refused("spare", "used by a machine");
    assert_eq!((names(), farm.machines()), (vec!["spare".to_string()], vec![(1, "box".into())]));
}

#[test]
fn limits_change_from_the_farm_only_where_allowed() {
    let farm = Farm::new("limits");
    farm.new_run("gen1");
    let total = std::thread::available_parallelism().unwrap().get() as u32;
    let limits = |m: &Machine| -> serde_json::Value { serde_json::from_slice::<serde_json::Value>(&fs::read(m.dir.join("config.json")).unwrap()).unwrap()["limits"].clone() };
    let waiting = || farm.db().query_row("SELECT COUNT(*) FROM machines WHERE wanted IS NOT NULL", [], |r| r.get::<_, i64>(0)).unwrap();
    let (mut own, mut friends) = (Machine::join(&farm, "a", &farm.new_key("a"), "own"), Machine::join(&farm, "b", &farm.new_key("b"), "friends"));
    own.cmd(&["limit", "--remote", "allow"]);
    own.run();
    friends.run();
    farm.grow("gen1", 1, 2_000);
    farm.grow("gen1", 2, 2_000);
    // Refused for a machine that does not allow it, for values it cannot use, and with nothing to change.
    let refused = |args: &[&str], why: &str| {
        let e = farm.try_admin(&[&["limit"], args].concat()).expect_err("refused");
        assert!(e.contains(why), "{args:?}: {e}");
    };
    refused(&["friends", "--hours", "22:00-08:00"], "does not allow this");
    refused(&["own", "--threads", &(total + 1).to_string()], "threads must be");
    refused(&["own", "--threads", "0"], "threads must be");
    refused(&["own", "--hours", "8-9"], "hours are");
    refused(&["own"], "nothing to change");
    refused(&["nobody", "--threads", "1"], "no machine called");
    // Taken over, both parts, and what was not named stays.
    let threads = total.min(2);
    farm.admin(&["limit", "own", "--threads", &threads.to_string()]);
    farm.admin(&["limit", "own", "--hours", "00:00-23:59"]);
    wait("the new limits", || (limits(&own)["threads"] == threads && limits(&own)["hours"] == "00:00-23:59").then_some(()));
    assert_eq!((&limits(&own)["on_battery"], &limits(&own)["remote"]), (&"run".into(), &true.into()));
    wait("work with them", || (own.status()["threads"] == threads && own.status()["working"] == true).then_some(()));
    wait("the farm to know", || (waiting() == 0).then_some(()));
    // A change on the machine afterwards stays.
    own.cmd(&["limit", "--threads", "1"]);
    wait("one thread again", || (own.status()["threads"] == 1).then_some(()));
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(limits(&own)["threads"], 1);
    // Turned off there: refused, and a change still on its way is dropped, also for later.
    own.stop();
    farm.admin(&["limit", "own", "--threads", &total.to_string()]);
    own.cmd(&["limit", "--remote", "refuse"]);
    own.run();
    wait("the change to be dropped", || (waiting() == 0).then_some(()));
    refused(&["own", "--threads", "1"], "does not allow this");
    own.cmd(&["limit", "--remote", "allow"]);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!((&limits(&own)["threads"], &limits(&friends)["threads"], &limits(&friends)["remote"]), (&1.into(), &1.into(), &false.into()));
    own.stop();
    friends.stop();
    for (id, m) in [(1, &own), (2, &friends)] {
        assert_eq!(farm.held("gen1", id), m.games("gen1"));
    }
}

#[test]
fn a_machine_decides_what_it_runs() {
    let farm = Farm::new("trust");
    // Options that would reach past the machine owner's limits are refused at the farm…
    for o in ["threads=64", "out=/tmp/x", "net=/etc/passwd"] {
        assert!(farm.try_admin(&["runs", "new", "bad", "--engine", "v0.0.0-test", "--net", "net1", "--options", o]).is_err(), "{o}");
    }
    farm.new_run("gen1");
    let mut m = Machine::join(&farm, "m", &farm.new_key("k"), "box");
    m.cmd(&["limit", "--custom-builds", "refuse"]);
    m.run();
    // …and a build that is not in an IronRook release, on the machine.
    wait("the refusal", || m.status()["problem"].as_str().map(String::from));
    assert!(!m.file("gen1").exists());
    wait("the farm to hear of it", || farm.admin(&["machines"]).contains("has a problem").then_some(()));
    m.cmd(&["limit", "--custom-builds", "allow"]);
    farm.grow("gen1", 1, 10_000);
    m.stop();
}

#[test]
fn every_thread_unless_the_owner_says_less() {
    let farm = Farm::new("threads");
    farm.new_run("gen1");
    let mut m = Machine::at(farm.dir.join("m"));
    m.cmd(&["join", &farm.new_key("k"), "--server", &farm.url, "--name", "box"]);
    m.cmd(&["limit", "--on-battery", "run", "--custom-builds", "allow"]);
    let started_on = |m: &Machine, threads: usize| {
        let args = m.dir.join("runs/gen1.games.args");
        wait("the engine's threads", || fs::read_to_string(&args).ok()?.split_whitespace().any(|a| a == format!("threads={threads}")).then_some(()));
    };
    m.run();
    started_on(&m, std::thread::available_parallelism().unwrap().get());
    m.stop();
    // Docker's way to give it less.
    m.child = Some(m.command(&["run"]).env("IRONFARM_MAX_THREADS", "1").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    started_on(&m, 1);
    m.stop();
}

#[test]
fn strangers_get_nothing() {
    let farm = Farm::new("auth");
    let addr = farm.url.trim_start_matches("http://");
    // The answer comes before the body is sent, so the key was checked first.
    for path in ["/api/v1/hello", "/api/v1/upload?run=x&offset=0&name=x", "/api/admin/files?kind=net&name=x"] {
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        write!(s, "POST {path} HTTP/1.1\r\nhost: x\r\nauthorization: Bearer if_wrong\r\ncontent-type: application/json\r\ncontent-length: 50000000\r\n\r\n").unwrap();
        let mut b = [0u8; 12];
        s.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"HTTP/1.1 401", "{path}");
    }
}
