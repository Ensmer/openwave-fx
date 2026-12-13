//! `fxtool log`: shows the audio filter's log, then follows it.
//!
//! The filter runs inside `audiodg.exe` as LOCAL SERVICE and writes
//! `openwave-fx.log` to that account's temporary folder, which only
//! administrators (and the service) may read.

use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};

/// The name the filter writes (`LOG_FILE` in the filter's crate).
const LOG_FILE: &str = "openwave-fx.log";

/// Lines shown from before `fxtool log` started.
const BACKLOG: usize = 40;

fn path() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
        .join(r"ServiceProfiles\LocalService\AppData\Local\Temp")
        .join(LOG_FILE)
}

/// `1765660000.123 [4242] text`, with the time as UTC `hh:mm:ss.mmm`.
fn pretty(line: &str) -> String {
    let parsed = line.split_once(' ').and_then(|(stamp, rest)| {
        let (secs, millis) = stamp.split_once('.')?;
        Some((secs.parse::<u64>().ok()?, millis, rest))
    });
    let Some((secs, millis, rest)) = parsed else {
        return line.to_string();
    };
    let day = secs % 86400;
    format!(
        "{:02}:{:02}:{:02}.{millis}  {rest}",
        day / 3600,
        day / 60 % 60,
        day % 60
    )
}

/// Prints the end of the log, then new lines as they come (Ctrl+C to stop).
pub fn run() -> Result<()> {
    let path = path();
    println!("{} (times in UTC; Ctrl+C to stop)", path.display());
    let mut pos = 0u64;
    let mut partial = String::new();
    let mut first = true;
    loop {
        match std::fs::File::open(&path) {
            Ok(mut f) => {
                let len = f.metadata().map(|m| m.len()).unwrap_or(0);
                if len < pos {
                    println!("-- the log started over --");
                    pos = 0;
                    partial.clear();
                }
                f.seek(SeekFrom::Start(pos))?;
                let mut bytes = Vec::new();
                f.read_to_end(&mut bytes)?;
                pos += bytes.len() as u64;
                partial.push_str(&String::from_utf8_lossy(&bytes));
                let complete = partial.rfind('\n').map_or(0, |i| i + 1);
                let lines: Vec<String> = partial[..complete].lines().map(pretty).collect();
                partial.drain(..complete);
                let skip = if first {
                    lines.len().saturating_sub(BACKLOG)
                } else {
                    0
                };
                for l in &lines[skip..] {
                    println!("{l}");
                }
                if first && lines.is_empty() {
                    println!("(empty so far)");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if first {
                    println!("(no log yet: the filter hasn't run since it was installed)");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                bail!("reading the filter's log needs an administrator terminal");
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        }
        first = false;
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_times_of_day() {
        assert_eq!(pretty("3723.045 [7] hi"), "01:02:03.045  [7] hi");
        assert_eq!(pretty("not a stamp"), "not a stamp");
    }
}
