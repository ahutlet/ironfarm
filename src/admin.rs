//! `ironfarm admin ...`: the farm owner's commands, talking to the admin API.
//! The farm's address and the admin key are saved by `ironfarm admin login`
//! (or come from IRONFARM_SERVER and IRONFARM_ADMIN_KEY).

use crate::cli::{Admin, AdminBackups, AdminData, AdminFiles, AdminKeys, AdminRuns, AdminUsers};
use crate::client::commands::human;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Serialize, Deserialize)]
struct Login { server: String, key: String }

fn login_path() -> std::path::PathBuf { crate::client::sys::data_dir().join("admin.json") }

fn login() -> Result<Login> {
    if let (Ok(server), Ok(key)) = (std::env::var("IRONFARM_SERVER"), std::env::var("IRONFARM_ADMIN_KEY")) {
        return Ok(Login { server, key });
    }
    let s = std::fs::read_to_string(login_path()).context("not logged in: ironfarm admin login <farm address>")?;
    Ok(serde_json::from_str(&s)?)
}

struct Api { http: reqwest::Client, l: Login }

impl Api {
    fn new() -> Result<Api> { Ok(Api { http: reqwest::Client::new(), l: login()? }) }
    async fn send(&self, r: reqwest::RequestBuilder) -> Result<Value> {
        let r = r.bearer_auth(&self.l.key).send().await.with_context(|| format!("cannot reach the farm at {}", self.l.server))?;
        let code = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if !code.is_success() {
            bail!("{}", v["error"].as_str().map(String::from).unwrap_or_else(|| format!("the farm answered {code}")));
        }
        Ok(v)
    }
    async fn get(&self, path: &str) -> Result<Value> { self.send(self.http.get(format!("{}/api/admin{path}", self.l.server))).await }
    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        self.send(self.http.post(format!("{}/api/admin{path}", self.l.server)).json(&body)).await
    }
}

/// Prints rows as aligned columns; the first row is the header.
fn table(rows: Vec<Vec<String>>) {
    let n = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let w: Vec<usize> = (0..n).map(|i| rows.iter().map(|r| r.get(i).map_or(0, |c| c.chars().count())).max().unwrap_or(0)).collect();
    for (k, r) in rows.iter().enumerate() {
        let line: Vec<String> = r.iter().enumerate().map(|(i, c)| format!("{c:<width$}", width = w[i])).collect();
        println!("{}", line.join("  ").trim_end());
        if k == 0 {
            println!("{}", w.iter().map(|x| "-".repeat(*x)).collect::<Vec<_>>().join("  "));
        }
    }
}

fn s(v: &Value) -> String {
    match v { Value::String(x) => x.clone(), Value::Null => "-".into(), x => x.to_string() }
}

fn when(t: &Value) -> String {
    let Some(t) = t.as_i64() else { return "-".into() };
    let d = crate::server::db::now() - t;
    if d < 90 { "just now".into() } else if d < 5400 { format!("{} min ago", d / 60) } else if d < 172800 { format!("{} h ago", d / 3600) } else { format!("{} days ago", d / 86400) }
}

fn print_json(v: &Value) -> Result<()> { println!("{}", serde_json::to_string_pretty(v)?); Ok(()) }

pub async fn run(cmd: Admin) -> Result<()> {
    if let Admin::Login { server } = cmd {
        let server = server.trim_end_matches('/').to_string();
        let key = match std::env::var("IRONFARM_ADMIN_KEY") {
            Ok(k) => k,
            Err(_) => {
                use std::io::Write;
                print!("Admin key (shown when the server first started): ");
                std::io::stdout().flush()?;
                let mut k = String::new();
                std::io::stdin().read_line(&mut k)?;
                k.trim().to_string()
            }
        };
        let api = Api { http: reqwest::Client::new(), l: Login { server: server.clone(), key } };
        api.get("/status").await.context("logging in")?;
        let p = login_path();
        crate::client::config::write_private(&p, &serde_json::to_vec_pretty(&api.l)?)?;
        println!("Logged in to {server}. Try: ironfarm admin status");
        return Ok(());
    }
    let api = Api::new()?;
    match cmd {
        Admin::Login { .. } => unreachable!(),
        Admin::Status(o) => {
            let v = api.get("/status").await?;
            if o.json { return print_json(&v); }
            let m = &v["machines"];
            println!("Farm at {}  (server {})\n", api.l.server, s(&v["version"]));
            println!("  Rate       {} positions an hour", human(v["positions_last_hour"].as_u64().unwrap_or(0)));
            println!("  Today      {} positions", human(v["positions_today"].as_u64().unwrap_or(0)));
            println!("  Machines   {} working, {} idle, {} quiet, {} offline ({} in all)", m["working"], m["idle"], m["quiet"], m["offline"], m["total"]);
            match v["run"].as_object() {
                Some(r) => println!("  Run        {} ({}): {} positions, {} games", s(&r["name"]), s(&r["state"]), human(r["positions"].as_u64().unwrap_or(0)), human(r["games"].as_u64().unwrap_or(0))),
                None => println!("  Run        none: start one with ironfarm admin runs new"),
            }
            if let Some(d) = v["disk"].as_object() {
                let (u, t) = (d["used"].as_f64().unwrap_or(0.0), d["total"].as_f64().unwrap_or(1.0));
                println!("  Disk       {:.0} of {:.0} GB ({:.0}%)", u / 1e9, t / 1e9, 100.0 * u / t);
            }
        }
        Admin::Machines(o) => {
            let v = api.get("/machines").await?;
            if o.json { return print_json(&v); }
            let mut rows = vec![vec!["MACHINE".into(), "STATUS".into(), "THREADS".into(), "HOURS".into(), "BUILD".into(), "PER HOUR".into(), "TODAY".into(), "LAST SENT".into()]];
            for m in v.as_array().into_iter().flatten() {
                let status = match m["status"].as_str() { Some("idle") => format!("idle: {}", s(&m["why_idle"]).chars().take(60).collect::<String>()), Some(x) => x.into(), None => "-".into() };
                rows.push(vec![s(&m["name"]), status, format!("{} of {}", m["threads"], m["threads_total"]), s(&m["limits"]["hours"]), s(&m["build"]),
                    human(m["positions_last_hour"].as_u64().unwrap_or(0)), human(m["positions_today"].as_u64().unwrap_or(0)), when(&m["last_upload"])]);
            }
            if rows.len() == 1 { println!("No machines yet. Make a key: ironfarm admin keys new <name>"); } else { table(rows); }
            for m in v.as_array().into_iter().flatten().filter(|m| m["problem"].is_string()) {
                println!("\n{} has a problem: {}", s(&m["name"]), s(&m["problem"]));
            }
        }
        Admin::Limit(l) => {
            let all = api.get("/machines").await?;
            let found: Vec<&Value> = all.as_array().into_iter().flatten().filter(|m| m["name"] == l.machine.as_str()).collect();
            let [m] = found[..] else { bail!("{} called {}; see: ironfarm admin machines", if found.is_empty() { "no machine" } else { "several machines are" }, l.machine) };
            api.post(&format!("/machines/{}/limits", m["id"]), json!({ "threads": l.threads, "hours": l.hours, "on_battery": l.on_battery })).await?;
            println!("{} gets its new limits at its next contact, within a minute or two.", l.machine);
        }
        Admin::Runs(r) => match r {
            AdminRuns::List(o) => {
                let v = api.get("/runs").await?;
                if o.json { return print_json(&v); }
                let mut rows = vec![vec!["RUN".into(), "STATE".into(), "NET".into(), "ENGINE".into(), "POSITIONS".into(), "GAMES".into(), "MACHINES".into(), "STARTED".into()]];
                for x in v.as_array().into_iter().flatten() {
                    rows.push(vec![s(&x["name"]), s(&x["state"]), s(&x["net"]), s(&x["engine"]), human(x["positions"].as_u64().unwrap_or(0)),
                        human(x["games"].as_u64().unwrap_or(0)), s(&x["machines"]), when(&x["created"])]);
                }
                if rows.len() == 1 { println!("No runs yet: ironfarm admin runs new --help"); } else { table(rows); }
            }
            AdminRuns::New { name, net, engine, bench, nodes, options } => {
                api.post("/runs", json!({ "name": name, "net": net, "engine": engine, "bench": bench, "nodes": nodes, "options": options })).await?;
                println!("Run {name} is preparing: the farm downloads IronRook {engine} and the net from GitHub and measures the bench,\nthen every machine switches to it after its current games. Watch it with: ironfarm admin runs list");
            }
            AdminRuns::Pause { name } => { api.post(&format!("/runs/{name}/pause"), json!({})).await?; println!("{name} paused on every machine."); }
            AdminRuns::Resume { name } => { api.post(&format!("/runs/{name}/resume"), json!({})).await?; println!("{name} resumed."); }
        },
        Admin::Keys(k) => match k {
            AdminKeys::New { name, tests } => {
                let v = api.post("/keys", json!({ "name": name, "tests": tests })).await?;
                println!("Key for {name}:\n\n    {}\n\nIt is shown only now. Send the owner the line for their system:\n", s(&v["key"]));
                for (os, label) in [("linux", "Linux"), ("macos", "macOS"), ("windows", "Windows (PowerShell)"), ("docker", "Docker")] {
                    println!("  {label}:\n    {}\n", s(&v["install"][os]));
                }
            }
            AdminKeys::List(o) => {
                let v = api.get("/keys").await?;
                if o.json { return print_json(&v); }
                let mut rows = vec![vec!["KEY".into(), "MACHINES".into(), "MAY RUN".into(), "CREATED".into(), "LAST CONTACT".into(), "STATE".into()]];
                for x in v.as_array().into_iter().flatten() {
                    rows.push(vec![s(&x["name"]), s(&x["machines"]), if x["may_test"] == true { "datagen, timed tests".into() } else { "datagen".into() },
                        when(&x["created"]), when(&x["last_seen"]), if x["revoked"].is_null() { "active".into() } else { "revoked".into() }]);
                }
                table(rows);
            }
            AdminKeys::Revoke { name } => { api.post(&format!("/keys/{name}/revoke"), json!({})).await?; println!("Key {name} revoked: its machines stop at their next contact. Their data stays."); }
            AdminKeys::Delete { name } => { api.post(&format!("/keys/{name}/delete"), json!({})).await?; println!("Key {name} deleted."); }
        },
        Admin::Files(f) => match f {
            AdminFiles::List(o) => {
                let v = api.get("/files").await?;
                if o.json { return print_json(&v); }
                let mut rows = vec![vec!["NAME".into(), "KIND".into(), "PLATFORM".into(), "VERSION".into(), "SIZE".into(), "SHA256".into()]];
                for x in v.as_array().into_iter().flatten() {
                    rows.push(vec![s(&x["name"]), s(&x["kind"]), s(&x["platform"]), s(&x["version"]),
                        format!("{:.1} MB", x["bytes"].as_f64().unwrap_or(0.0) / 1e6), s(&x["sha256"])[..12].to_string()]);
                }
                table(rows);
            }
            AdminFiles::Add { path, kind, name, platform, version } => {
                let bytes = std::fs::read(&path).with_context(|| format!("reading {path}"))?;
                let name = name.unwrap_or_else(|| std::path::Path::new(&path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default());
                let mut q = vec![("kind", kind.clone()), ("name", name.clone())];
                if let Some(p) = platform { q.push(("platform", p)); }
                if let Some(v) = version { q.push(("version", v)); }
                let req = api.http.post(format!("{}/api/admin/files", api.l.server)).query(&q).body(bytes);
                let v = api.send(req).await?;
                println!("Uploaded {name} ({kind}, {:.1} MB, sha256 {}).", v["bytes"].as_f64().unwrap_or(0.0) / 1e6, &s(&v["sha256"])[..12]);
            }
        },
        Admin::Users(u) => match u {
            AdminUsers::List(o) => {
                let v = api.get("/users").await?;
                if o.json { return print_json(&v); }
                let mut rows = vec![vec!["USER".into(), "CREATED".into(), "LAST LOGIN".into()]];
                for x in v.as_array().into_iter().flatten() {
                    rows.push(vec![s(&x["name"]), when(&x["created"]), when(&x["last_login"])]);
                }
                if rows.len() == 1 { println!("No accounts yet: open the dashboard to create the first, or ironfarm admin users add <name>"); } else { table(rows); }
            }
            AdminUsers::Add { name } => {
                let pw = ask_password(&format!("Password for {name}: "))?;
                api.post("/users", json!({ "name": name, "password": pw })).await?;
                println!("Account {name} added. It can log in to the dashboard now.");
            }
            AdminUsers::Passwd { name } => {
                let pw = ask_password(&format!("New password for {name}: "))?;
                api.post(&format!("/users/{name}/password"), json!({ "password": pw })).await?;
                println!("Password changed for {name}; it is signed out everywhere.");
            }
            AdminUsers::Remove { name } => {
                api.post(&format!("/users/{name}/remove"), json!({})).await?;
                println!("Account {name} removed.");
            }
        },
        Admin::Backups(b) => match b {
            AdminBackups::Status(o) => {
                let v = api.get("/backups").await?;
                if o.json {
                    println!("{}", serde_json::to_string_pretty(&v)?);
                    return Ok(());
                }
                match (v["repo"].as_str(), v["ready"].as_bool().unwrap_or(false)) {
                    (Some(r), true) => println!("Backups go to huggingface.co/datasets/{r} every night at {}.", v["time"].as_str().unwrap_or("?")),
                    (Some(_), false) => println!("Backups are off: the server has no HF_TOKEN."),
                    _ => println!("Backups are off: no hf_repo in the server's ironfarm.toml."),
                }
                let sz = |k: &str| crate::client::commands::size(v[k].as_u64().unwrap_or(0));
                println!("Waiting: {}. Verified on Hugging Face and still on disk: {}.", sz("waiting"), sz("verified_on_disk"));
                if v["lost"].as_i64().unwrap_or(0) > 0 {
                    println!("Deleted by hand without a backup: {}.", sz("lost"));
                }
                if v["running"].as_bool().unwrap_or(false) {
                    println!("A backup is running now.");
                }
                let runs = v["runs"].as_array().cloned().unwrap_or_default();
                if !runs.is_empty() {
                    println!();
                    let rows: Vec<Vec<String>> = runs.iter().map(|r| vec![
                        when(&r["at"]),
                        r["reason"].as_str().unwrap_or("").into(),
                        if r["ok"].as_bool().unwrap_or(false) { "ok".into() } else { "FAILED".into() },
                        r["summary"].as_str().unwrap_or("").into(),
                    ]).collect();
                    table([vec!["WHEN".into(), "WHY".into(), "RESULT".into(), "WHAT".into()]].into_iter().chain(rows).collect());
                }
            }
            AdminBackups::PushNow => {
                api.post("/backups/run", json!({})).await?;
                println!("Backup started. It pushes everything waiting, checks each part on Hugging Face, and records the result:\n  ironfarm admin backups status");
            }
        },
        Admin::Data(d) => {
            let v = api.get("/data").await?;
            let files = v["files"].as_array().cloned().unwrap_or_default();
            let find = |run: &str, machine: &str| files.iter().find(|f| f["run"] == run && f["machine"] == machine).and_then(|f| f["machine_id"].as_i64())
                .ok_or_else(|| anyhow::anyhow!("no file of {machine} for {run} (see: ironfarm admin data list)"));
            match d {
                AdminData::List(o) => {
                    if o.json {
                        println!("{}", serde_json::to_string_pretty(&v)?);
                        return Ok(());
                    }
                    let mb = |f: &Value, k: &str| crate::client::commands::size(f[k].as_u64().unwrap_or(0));
                    let rows: Vec<Vec<String>> = files.iter().map(|f| vec![
                        f["run"].as_str().unwrap_or("").into(), f["machine"].as_str().unwrap_or("").into(),
                        mb(f, "on_disk"), mb(f, "verified"), mb(f, "only_here"), mb(f, "freed"),
                        f["hf_prefix"].as_str().unwrap_or("-").into(),
                    ]).collect();
                    let head = ["RUN", "MACHINE", "ON DISK", "ON HF + DISK", "ONLY HERE", "FREED", "HF NAMES"].map(String::from).to_vec();
                    table(std::iter::once(head).chain(rows).collect());
                }
                AdminData::Free { run, machine } => {
                    let id = find(&run, &machine)?;
                    let r = api.post("/data/free", json!({ "run": run, "machine_id": id })).await?;
                    println!("Freed {} (already verified on Hugging Face).", crate::client::commands::size(r["freed"].as_u64().unwrap_or(0)));
                }
                AdminData::Delete { run, machine, confirm } => {
                    let id = find(&run, &machine)?;
                    let r = api.post("/data/delete", json!({ "run": run, "machine_id": id, "confirm": confirm })).await?;
                    println!("Deleted {}.{}", crate::client::commands::size(r["deleted"].as_u64().unwrap_or(0)),
                        match r["lost"].as_u64().unwrap_or(0) { 0 => String::new(), n => format!(" {} of it was not on Hugging Face.", crate::client::commands::size(n)) });
                }
            }
        }
    }
    Ok(())
}

/// Asks for a password twice without showing it (IRONFARM_PASSWORD for scripts).
fn ask_password(prompt: &str) -> Result<String> {
    if let Ok(p) = std::env::var("IRONFARM_PASSWORD") {
        return Ok(p);
    }
    let a = rpassword::prompt_password(prompt)?;
    let b = rpassword::prompt_password("Again: ")?;
    if a != b {
        bail!("the two passwords differ");
    }
    Ok(a)
}
