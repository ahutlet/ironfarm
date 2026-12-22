//! What the client needs to know about the machine it runs on: where to keep
//! its files, the CPU, the computer's name, battery and free disk.

use std::path::PathBuf;
use std::process::Command;

/// IronFarm's folder: IRONFARM_DATA if set (Docker uses /data), else the
/// usual per-user place on each system.
pub fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("IRONFARM_DATA") {
        return d.into();
    }
    let home = || std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| ".".into());
    if cfg!(target_os = "windows") {
        std::env::var("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|_| ".".into()).join("IronFarm")
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support/IronFarm")
    } else {
        std::env::var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".local/share")).join("ironfarm")
    }
}

pub fn os() -> &'static str {
    if cfg!(target_os = "windows") { "windows" } else if cfg!(target_os = "macos") { "macos" } else { "linux" }
}

pub fn arch() -> &'static str {
    if cfg!(target_arch = "x86_64") { "x86_64" } else if cfg!(target_arch = "aarch64") { "aarch64" } else { "other" }
}

/// CPU features that decide which IronRook build can run here. IronRook's
/// AVX-512 build also needs VNNI (x86-64-v4 + avx512vnni).
#[allow(clippy::vec_init_then_push)]
pub fn flags() -> Vec<String> {
    let mut v = Vec::new();
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") { v.push("avx2".into()); }
        if std::arch::is_x86_feature_detected!("bmi2") { v.push("bmi2".into()); }
        if std::arch::is_x86_feature_detected!("avx512bw") && std::arch::is_x86_feature_detected!("avx512vl")
            && std::arch::is_x86_feature_detected!("avx512vnni") { v.push("avx512".into()); }
    }
    #[cfg(target_arch = "aarch64")]
    v.push("neon".into());
    v
}

pub fn threads_total() -> u32 {
    std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1)
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn cpu_name() -> String {
    let found = if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/cpuinfo").ok().and_then(|s| {
            s.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split(':').nth(1)).map(|x| x.trim().to_string())
        })
    } else if cfg!(target_os = "macos") {
        run("sysctl", &["-n", "machdep.cpu.brand_string"])
    } else {
        run("powershell", &["-NoProfile", "-Command", "(Get-CimInstance Win32_Processor).Name"])
            .or_else(|| std::env::var("PROCESSOR_IDENTIFIER").ok())
    };
    found.map(|s| s.split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_else(|| "unknown".into())
}

/// This computer's name, cut down to what the farm accepts (letters, digits, - _ .).
pub fn host_name() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .or_else(|| run("hostname", &[]))
        .unwrap_or_else(|| "machine".into());
    let s: String = raw.trim().chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c.to_ascii_lowercase() } else { '-' }).collect();
    let s = s.trim_matches('-').chars().take(64).collect::<String>();
    if s.is_empty() { "machine".into() } else { s }
}

#[cfg(windows)]
mod win {
    #[repr(C)]
    #[derive(Default)]
    pub struct PowerStatus {
        pub ac_line: u8,
        pub battery_flag: u8,
        pub battery_percent: u8,
        pub system_flag: u8,
        pub battery_seconds: u32,
        pub battery_full_seconds: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetSystemPowerStatus(status: *mut PowerStatus) -> i32;
        pub fn GetDiskFreeSpaceExW(dir: *const u16, free: *mut u64, total: *mut u64, all_free: *mut u64) -> i32;
    }
}

/// True when running on battery (Linux: a battery present and no mains online;
/// macOS: pmset; Windows: the system's power status).
pub fn on_battery() -> bool {
    if cfg!(target_os = "linux") {
        let Ok(dir) = std::fs::read_dir("/sys/class/power_supply") else { return false };
        let (mut battery, mut mains) = (false, false);
        for e in dir.flatten() {
            let p = e.path();
            let kind = std::fs::read_to_string(p.join("type")).unwrap_or_default();
            match kind.trim() {
                "Battery" => battery = true,
                "Mains" | "USB" => mains |= std::fs::read_to_string(p.join("online")).map(|s| s.trim() == "1").unwrap_or(false),
                _ => {}
            }
        }
        battery && !mains
    } else if cfg!(target_os = "macos") {
        run("pmset", &["-g", "batt"]).is_some_and(|s| s.contains("'Battery Power'"))
    } else {
        #[cfg(windows)]
        {
            let mut s = win::PowerStatus::default();
            // 0: on battery; 1: mains; 255: unknown.
            let ok = unsafe { win::GetSystemPowerStatus(&mut s) } != 0;
            ok && s.ac_line == 0
        }
        #[cfg(not(windows))]
        false
    }
}

/// Free bytes on the disk holding `dir` (0 when unknown).
pub fn disk_free(dir: &std::path::Path) -> u64 {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let (mut free, mut total, mut all) = (0u64, 0u64, 0u64);
        let ok = unsafe { win::GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, &mut all) };
        if ok != 0 { free } else { 0 }
    }
    #[cfg(not(windows))]
    run("df", &["-Pk", &dir.to_string_lossy()])
        .and_then(|s| s.lines().nth(1).and_then(|l| l.split_whitespace().nth(3)).and_then(|x| x.parse::<u64>().ok()))
        .map(|k| k * 1024)
        .unwrap_or(0)
}

/// Opens a web page in the default browser.
pub fn open_url(url: &str) -> bool {
    let r = if cfg!(target_os = "windows") {
        Command::new("cmd").args(["/C", "start", "", url]).status()
    } else if cfg!(target_os = "macos") {
        Command::new("open").arg(url).status()
    } else {
        Command::new("xdg-open").arg(url).status()
    };
    r.is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_disk_and_the_battery_can_be_read() {
        assert!(super::disk_free(&std::env::temp_dir()) > 0);
        super::on_battery();
    }
}
