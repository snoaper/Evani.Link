//! The connection log, `connections.jsonl` (BUILD-PLAN M2, SPEC 7.4).
//!
//! One JSON line per attempt to reach a peer: the outcome, time to the first direct
//! path, whether port mapping worked, whether IPv6 was available, and whether the
//! introductions server was used. It stays on this computer; nothing is sent
//! anywhere. `evani-link stats connections` sums it up, which gives our own
//! direct-path rate before launch (research, 15 Nov 2026: expect 10-30 % of pairs
//! without a direct path, mostly on phone hotspots).

use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

/// File name inside the settings folder.
pub const FILE: &str = "connections.jsonl";
/// Above this size the log starts a new file and keeps one old one.
const MAX_BYTES: u64 = 5 * 1024 * 1024;

/// How an attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    DirectSameNetwork,
    DirectInternet,
    /// Loopback (tests on one computer).
    DirectThisComputer,
    NoDirectPath,
    RelayedOwn,
    /// The other computer could not be reached at all, or refused.
    Failed,
}

impl Outcome {
    pub fn is_direct(&self) -> bool {
        matches!(
            self,
            Outcome::DirectSameNetwork | Outcome::DirectInternet | Outcome::DirectThisComputer
        )
    }
}

/// One attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Seconds since 1970-01-01 UTC.
    pub at: u64,
    /// The peer's fingerprint (never its addresses).
    pub peer: String,
    pub outcome: Outcome,
    /// For `no_direct_path` and `failed`: what was found, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Milliseconds from the start of the attempt to the first direct path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms_to_direct: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_mapping: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<bool>,
    pub introductions_used: bool,
    /// The kind of the winning address: `lan`, `internet_v4`, `internet_v6`,
    /// `relay` (or `this_computer` in tests). Robustness 4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address_kind: Option<String>,
    /// The local network adapter that carried the first direct path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    /// Its kind: `wifi`, `ethernet`, `vpn`, `virtual`, `loopback`, `other`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_kind: Option<String>,
}

/// Appends records to the log. Cheap to share between sessions.
#[derive(Debug)]
pub struct ConnLog {
    path: PathBuf,
    lock: Mutex<()>,
}

impl ConnLog {
    pub fn new(config_dir: &Path) -> Self {
        Self {
            path: config_dir.join(FILE),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Adds one record. Errors are logged, never fatal: the log is a convenience.
    pub fn add(&self, rec: &Record) {
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        if let Err(e) = self.append(rec) {
            tracing::warn!("could not write the connection log: {e}");
        }
    }

    fn append(&self, rec: &Record) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if std::fs::metadata(&self.path).is_ok_and(|m| m.len() > MAX_BYTES) {
            let old = self.path.with_extension("jsonl.1");
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&self.path, &old)?;
        }
        let mut line = serde_json::to_vec(rec).map_err(std::io::Error::other)?;
        line.push(b'\n');
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        f.write_all(&line)
    }

    /// Every record in the log (the older file first). Damaged lines are skipped.
    pub fn read_all(&self) -> Vec<Record> {
        let mut out = Vec::new();
        for p in [self.path.with_extension("jsonl.1"), self.path.clone()] {
            let Ok(f) = std::fs::File::open(&p) else {
                continue;
            };
            for line in std::io::BufReader::new(f).lines().map_while(Result::ok) {
                if let Ok(r) = serde_json::from_str::<Record>(&line) {
                    out.push(r);
                }
            }
        }
        out
    }
}

/// The summary `evani-link stats connections` shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Stats {
    pub attempts: usize,
    pub direct: usize,
    pub direct_same_network: usize,
    pub direct_internet: usize,
    pub direct_this_computer: usize,
    pub no_direct_path: usize,
    pub relayed_own: usize,
    pub failed: usize,
    pub introductions_used: usize,
    /// Share of attempts that reached a direct path, 0 to 100.
    pub direct_percent: f64,
    /// Median milliseconds to the first direct path, over direct attempts.
    pub median_ms_to_direct: Option<u64>,
}

/// Sums up records.
pub fn summarize(records: &[Record]) -> Stats {
    let mut s = Stats {
        attempts: records.len(),
        ..Default::default()
    };
    let mut times = Vec::new();
    for r in records {
        match r.outcome {
            Outcome::DirectSameNetwork => s.direct_same_network += 1,
            Outcome::DirectInternet => s.direct_internet += 1,
            Outcome::DirectThisComputer => s.direct_this_computer += 1,
            Outcome::NoDirectPath => s.no_direct_path += 1,
            Outcome::RelayedOwn => s.relayed_own += 1,
            Outcome::Failed => s.failed += 1,
        }
        if r.outcome.is_direct() {
            s.direct += 1;
            if let Some(ms) = r.ms_to_direct {
                times.push(ms);
            }
        }
        if r.introductions_used {
            s.introductions_used += 1;
        }
    }
    if s.attempts > 0 {
        s.direct_percent = (s.direct as f64) * 100.0 / (s.attempts as f64);
    }
    times.sort_unstable();
    if !times.is_empty() {
        let n = times.len();
        s.median_ms_to_direct = Some(if n % 2 == 1 {
            times[n / 2]
        } else {
            (times[n / 2 - 1] + times[n / 2]) / 2
        });
    }
    s
}

impl Stats {
    /// The plain lines `evani-link stats connections` prints.
    pub fn lines(&self) -> Vec<String> {
        let mut v = vec![format!(
            "Attempts: {}. Direct: {} ({:.0} %).",
            self.attempts, self.direct, self.direct_percent
        )];
        v.push(format!(
            "Direct on the same network: {}. Direct across the internet: {}. On this computer: {}.",
            self.direct_same_network, self.direct_internet, self.direct_this_computer
        ));
        v.push(format!(
            "No direct path: {}. Through your own relay: {}. Could not connect: {}.",
            self.no_direct_path, self.relayed_own, self.failed
        ));
        v.push(match self.median_ms_to_direct {
            Some(ms) => format!("Median time to a direct path: {:.1} s.", ms as f64 / 1000.0),
            None => "Median time to a direct path: none yet.".into(),
        });
        v.push(format!(
            "The introductions server was used {} times.",
            self.introductions_used
        ));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(outcome: Outcome, ms: Option<u64>, intro: bool) -> Record {
        Record {
            at: 1,
            peer: "9f2c-1a0b-77de-0311".into(),
            outcome,
            reason: None,
            ms_to_direct: ms,
            port_mapping: None,
            ipv6: Some(false),
            introductions_used: intro,
            address_kind: None,
            adapter: None,
            adapter_kind: None,
        }
    }

    /// BUILD-PLAN M2 check 7 (counting half): 20 connections, 5 forced failures.
    #[test]
    fn twenty_attempts_with_five_failures_are_counted_right() {
        let dir = std::env::temp_dir().join("evani-link-unit-connlog");
        let _ = std::fs::remove_dir_all(&dir);
        let log = ConnLog::new(&dir);
        for i in 0..20u64 {
            let r = if i % 4 == 3 {
                Record {
                    reason: Some("The other computer is asleep or offline.".into()),
                    ..rec(Outcome::NoDirectPath, None, true)
                }
            } else {
                rec(Outcome::DirectThisComputer, Some(100 + i), false)
            };
            log.add(&r);
        }
        let s = summarize(&log.read_all());
        assert_eq!(s.attempts, 20);
        assert_eq!(s.direct, 15);
        assert_eq!(s.no_direct_path, 5);
        assert_eq!(s.introductions_used, 5);
        assert!((s.direct_percent - 75.0).abs() < 1e-9);
        // Direct times are 100..=118 without every 4th (103, 107, 111, 115, 119).
        assert_eq!(s.median_ms_to_direct, Some(109));
        assert!(s.lines()[0].contains("Attempts: 20. Direct: 15 (75 %)."));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_lines_are_skipped() {
        let dir = std::env::temp_dir().join("evani-link-unit-connlog-damaged");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE), "not json\n").unwrap();
        let log = ConnLog::new(&dir);
        log.add(&rec(Outcome::DirectSameNetwork, Some(5), false));
        assert_eq!(log.read_all().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outcome_names_match_the_plan() {
        let j = serde_json::to_string(&Outcome::DirectSameNetwork).unwrap();
        assert_eq!(j, "\"direct_same_network\"");
        let j = serde_json::to_string(&Outcome::NoDirectPath).unwrap();
        assert_eq!(j, "\"no_direct_path\"");
    }
}
