//! A real `buildcache serve` child process on a loopback port.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

#[derive(Debug, Clone)]
pub struct ServerOpts {
    pub capacity_bytes: u64,
    pub max_blob_bytes: u64,
    pub max_concurrent_uploads: usize,
    pub max_concurrent_downloads: usize,
    pub queue_timeout_ms: u64,
    pub unreferenced_grace_secs: u64,
    pub high_water: f64,
    pub low_water: f64,
}

impl Default for ServerOpts {
    fn default() -> Self {
        ServerOpts {
            capacity_bytes: 1 << 30,
            max_blob_bytes: 16 << 20,
            max_concurrent_uploads: 32,
            max_concurrent_downloads: 64,
            queue_timeout_ms: 2000,
            unreferenced_grace_secs: 900,
            high_water: 0.90,
            low_water: 0.75,
        }
    }
}

#[derive(Debug)]
pub struct Server {
    child: Child,
    pub url: String,
    pub dir: PathBuf,
}

/// Resource use of the server process, from the operating system's own
/// per-process accounting (Windows: `PeakWorkingSet64`/`TotalProcessorTime`;
/// Linux: `VmHWM` and utime+stime).
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Resources {
    pub peak_rss_bytes: u64,
    pub cpu_seconds: f64,
}

impl Server {
    pub fn start(bin: &Path, dir: &Path, o: &ServerOpts) -> Result<Server> {
        std::fs::create_dir_all(dir)?;
        let root = dir.join("store").to_string_lossy().replace('\\', "/");
        let cfg = dir.join("server.toml");
        std::fs::write(
            &cfg,
            format!(
                "listen = \"127.0.0.1:0\"\n\
                 [storage]\nroot = \"{root}\"\ncapacity_bytes = {}\nmax_blob_bytes = {}\n\
                 unreferenced_grace_secs = {}\nhigh_water = {}\nlow_water = {}\n\
                 [limits]\nmax_concurrent_uploads = {}\nmax_concurrent_downloads = {}\n\
                 queue_timeout_ms = {}\n\
                 [log]\nformat = \"json\"\n\
                 [gc]\ninterval_secs = 0\nscrub_interval_secs = 0\n",
                o.capacity_bytes,
                o.max_blob_bytes,
                o.unreferenced_grace_secs,
                o.high_water,
                o.low_water,
                o.max_concurrent_uploads,
                o.max_concurrent_downloads,
                o.queue_timeout_ms,
            ),
        )?;
        let mut child = Command::new(bin)
            .args(["serve", "--config"])
            .arg(&cfg)
            .env("BUILDCACHE_LOG", "warn,cache_server=info")
            .env_remove("BUILDCACHE_LISTEN")
            .env_remove("BUILDCACHE_STORAGE_ROOT")
            .env_remove("BUILDCACHE_LOG_FORMAT")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("cannot start {}", bin.display()))?;
        let stderr = child.stderr.take().ok_or_else(|| anyhow!("no stderr"))?;
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(|l| l.ok()) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(line) => {
                    let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
                        continue;
                    };
                    if v["fields"]["message"] == "listening" {
                        let addr = v["fields"]["addr"]
                            .as_str()
                            .ok_or_else(|| anyhow!("listening line without addr"))?
                            .to_owned();
                        // Keep draining so the server never blocks on stderr.
                        std::thread::spawn(move || for _ in rx {});
                        return Ok(Server {
                            child,
                            url: format!("http://{addr}"),
                            dir: dir.to_path_buf(),
                        });
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if child.try_wait()?.is_some() {
                        bail!("server exited during startup");
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("server closed stderr"),
            }
        }
        let _ = child.kill();
        bail!("server did not start within 30 s")
    }

    pub fn resources(&self) -> Option<Resources> {
        resources(self.child.id())
    }

    /// Stop the process and delete its store.
    pub fn stop(mut self) -> Result<()> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        std::fs::remove_dir_all(&self.dir).ok();
        Ok(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(windows)]
fn resources(pid: u32) -> Option<Resources> {
    let script = format!(
        "$p = Get-Process -Id {pid}; \"$($p.PeakWorkingSet64) $($p.TotalProcessorTime.TotalSeconds)\""
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut it = text.split_whitespace();
    let peak = it.next()?.parse().ok()?;
    // TotalSeconds is printed with the current culture's decimal separator.
    let cpu = it.next()?.replace(',', ".").parse().ok()?;
    Some(Resources {
        peak_rss_bytes: peak,
        cpu_seconds: cpu,
    })
}

#[cfg(not(windows))]
fn resources(pid: u32) -> Option<Resources> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kb: u64 = status
        .lines()
        .find(|l| l.starts_with("VmHWM"))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Fields after the parenthesised command name; utime and stime are the
    // 14th and 15th fields overall, in clock ticks (assumed 100 Hz).
    let rest = stat.rsplit_once(')')?.1;
    let f: Vec<&str> = rest.split_whitespace().collect();
    let ticks: f64 = f.get(11)?.parse::<f64>().ok()? + f.get(12)?.parse::<f64>().ok()?;
    Some(Resources {
        peak_rss_bytes: kb * 1024,
        cpu_seconds: ticks / 100.0,
    })
}
