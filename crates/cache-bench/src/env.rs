//! Machine and source description recorded with every result. Contains no
//! host name, user name or absolute path.

use std::process::Command;

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Env {
    pub date_utc: String,
    pub os: String,
    pub cpu: String,
    pub logical_cpus: usize,
    pub ram_bytes: Option<u64>,
    pub rustc: String,
    pub commit: String,
    pub dirty: bool,
    pub profile: &'static str,
    pub network: &'static str,
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
}

#[cfg(windows)]
fn ps(script: &str) -> Option<String> {
    run(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", script],
    )
}

fn cpu() -> String {
    #[cfg(windows)]
    let v = ps("(Get-CimInstance Win32_Processor | Select-Object -First 1).Name");
    #[cfg(not(windows))]
    let v = std::fs::read_to_string("/proc/cpuinfo").ok().and_then(|s| {
        s.lines()
            .find(|l| l.starts_with("model name"))
            .and_then(|l| l.split(':').nth(1))
            .map(|v| v.trim().to_owned())
    });
    v.unwrap_or_else(|| "unknown".into())
}

fn ram() -> Option<u64> {
    #[cfg(windows)]
    {
        ps("(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory")?
            .parse()
            .ok()
    }
    #[cfg(not(windows))]
    {
        let s = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kb: u64 = s
            .lines()
            .find(|l| l.starts_with("MemTotal"))?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()?;
        Some(kb * 1024)
    }
}

fn os() -> String {
    #[cfg(windows)]
    let v = ps(
        "$o = Get-CimInstance Win32_OperatingSystem; \"$($o.Caption) $($o.Version) $($o.OSArchitecture)\"",
    );
    #[cfg(not(windows))]
    let v = run("uname", &["-srm"]);
    v.unwrap_or_else(|| std::env::consts::OS.into())
}

/// Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

pub fn today_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d) = civil(secs.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn capture() -> Env {
    let commit =
        run("git", &["rev-parse", "--short=12", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let dirty = run("git", &["status", "--porcelain", "--untracked-files=no"]).is_some();
    Env {
        date_utc: today_utc(),
        os: os(),
        cpu: cpu(),
        logical_cpus: std::thread::available_parallelism().map_or(0, |n| n.get()),
        ram_bytes: ram(),
        rustc: run("rustc", &["-V"]).unwrap_or_else(|| "unknown".into()),
        commit,
        dirty,
        profile: if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        network: "loopback (client and server on the same machine, sharing CPU cores)",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn civil_dates() {
        assert_eq!(super::civil(0), (1970, 1, 1));
        assert_eq!(super::civil(19_723), (2024, 1, 1));
        assert_eq!(super::civil(20_434), (2025, 12, 12));
    }
}
