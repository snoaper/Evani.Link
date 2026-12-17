//! The on-disk job journal and the `JournalSync` comparison (SPEC 5.7, SPEC 8
//! "App or daemon crash, restart"; BUILD-PLAN M7 "Job states and journal").
//!
//! One file per job, `<dir>/<role>-<job id>.jsonl`, JSON lines. Every line is
//! either a full [`JobRecord`] (the newest one wins on replay) or a note (for
//! example "the uncollected result was removed after 7 days", SPEC 5.4). Lines are
//! written with `fsync` at every state change, so a crash loses at most progress
//! figures. A torn last line (power cut mid-write) is skipped on replay. A file
//! grows by about ten lines per job plus one per [`SEQ_CHECKPOINT`] messages sent,
//! and is compacted to its last record when it passes [`COMPACT_AFTER`] lines.
//!
//! Sequence numbers: every job message carries the job ID and a sequence number
//! ([`JobRecord::accept_seq`]). The number of the last message sent is written at
//! least every [`SEQ_CHECKPOINT`] messages, and after a restart the count goes on
//! from the written number plus [`SEQ_RESTART_GAP`], so the other computer never
//! takes a new message for a repeat.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use link_proto::{JobId, JobState, JournalEntry, Side};
use serde::{Deserialize, Serialize};

use crate::state::JobRecord;

/// A record line is written at least every this many messages sent for a job.
pub const SEQ_CHECKPOINT: u32 = 256;
/// After a restart, sequence numbers go on from the last written one plus this.
pub const SEQ_RESTART_GAP: u32 = 2 * SEQ_CHECKPOINT;
/// A journal file is rewritten to its last record after this many lines.
pub const COMPACT_AFTER: u32 = 512;

/// Milliseconds since 1970, the journal's clock.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("Evani.Link couldn't write its job journal in {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Evani.Link couldn't read its job journal in {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct Line {
    /// Unix time in milliseconds.
    t: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rec: Option<JobRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

/// One job as found on disk at start.
#[derive(Debug, Clone, PartialEq)]
pub struct Replayed {
    pub record: JobRecord,
    /// Notes in the order written, with their time.
    pub notes: Vec<(u64, String)>,
}

/// What [`Journal::replay`] found.
#[derive(Debug, Default)]
pub struct Replay {
    pub jobs: Vec<Replayed>,
    /// Files that held no readable record; renamed to `*.damaged` and left for a
    /// person to look at.
    pub damaged: Vec<PathBuf>,
}

/// The journal of one peer pair.
#[derive(Debug)]
pub struct Journal {
    dir: PathBuf,
    lines: HashMap<(Side, JobId), u32>,
}

fn role_tag(role: Side) -> &'static str {
    match role {
        Side::Requester => "sent",
        Side::Worker => "run",
    }
}

impl Journal {
    /// Open (and create) the journal folder.
    pub fn open(dir: &Path) -> Result<Self, JournalError> {
        fs::create_dir_all(dir).map_err(|source| JournalError::Write {
            path: dir.to_path_buf(),
            source,
        })?;
        Ok(Journal {
            dir: dir.to_path_buf(),
            lines: HashMap::new(),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file of one job.
    pub fn path_of(&self, role: Side, job: JobId) -> PathBuf {
        self.dir
            .join(format!("{}-{}.jsonl", role_tag(role), job.hex()))
    }

    fn append_line(
        &mut self,
        role: Side,
        job: JobId,
        line: &Line,
        sync: bool,
    ) -> Result<(), JournalError> {
        let path = self.path_of(role, job);
        let mut text = serde_json::to_string(line).map_err(|e| JournalError::Write {
            path: path.clone(),
            source: std::io::Error::other(e),
        })?;
        text.push('\n');
        let werr = |source| JournalError::Write {
            path: path.clone(),
            source,
        };
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(werr)?;
        f.write_all(text.as_bytes()).map_err(werr)?;
        if sync {
            f.sync_data().map_err(werr)?;
        }
        let n = self.lines.entry((role, job)).or_insert(0);
        *n += 1;
        Ok(())
    }

    /// Write the record. `sync` = fsync before returning (state changes).
    pub fn write(&mut self, rec: &JobRecord, sync: bool) -> Result<(), JournalError> {
        let line = Line {
            t: now_ms(),
            rec: Some(rec.clone()),
            note: None,
        };
        self.append_line(rec.role, rec.job, &line, sync)?;
        if self.lines.get(&(rec.role, rec.job)).copied().unwrap_or(0) > COMPACT_AFTER {
            self.compact(rec)?;
        }
        Ok(())
    }

    /// Add a note to a job's journal (always fsync'd).
    pub fn note(&mut self, role: Side, job: JobId, note: &str) -> Result<(), JournalError> {
        let line = Line {
            t: now_ms(),
            rec: None,
            note: Some(note.to_string()),
        };
        self.append_line(role, job, &line, true)
    }

    /// Rewrite a job's file as its notes plus its newest record.
    fn compact(&mut self, rec: &JobRecord) -> Result<(), JournalError> {
        let path = self.path_of(rec.role, rec.job);
        let notes = read_file(&path).map(|r| r.1).unwrap_or_default();
        let tmp = path.with_extension("jsonl.tmp");
        let werr = |source| JournalError::Write {
            path: tmp.clone(),
            source,
        };
        let mut out = String::new();
        let mut count = 0u32;
        for (t, n) in notes {
            let l = Line {
                t,
                rec: None,
                note: Some(n),
            };
            if let Ok(s) = serde_json::to_string(&l) {
                out.push_str(&s);
                out.push('\n');
                count += 1;
            }
        }
        let l = Line {
            t: now_ms(),
            rec: Some(rec.clone()),
            note: None,
        };
        if let Ok(s) = serde_json::to_string(&l) {
            out.push_str(&s);
            out.push('\n');
            count += 1;
        }
        {
            let mut f = File::create(&tmp).map_err(werr)?;
            f.write_all(out.as_bytes()).map_err(werr)?;
            f.sync_data().map_err(werr)?;
        }
        fs::rename(&tmp, &path).map_err(|source| JournalError::Write {
            path: path.clone(),
            source,
        })?;
        self.lines.insert((rec.role, rec.job), count);
        Ok(())
    }

    /// Remove a job's journal file (history older than the keep period).
    pub fn forget(&mut self, role: Side, job: JobId) -> Result<(), JournalError> {
        let path = self.path_of(role, job);
        self.lines.remove(&(role, job));
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(JournalError::Write { path, source }),
        }
    }

    /// Read every job's newest record. Sequence numbers sent go on from the last
    /// written one plus [`SEQ_RESTART_GAP`].
    pub fn replay(&mut self) -> Result<Replay, JournalError> {
        let mut out = Replay::default();
        let entries = fs::read_dir(&self.dir).map_err(|source| JournalError::Read {
            path: self.dir.clone(),
            source,
        })?;
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("jsonl"))
            .collect();
        paths.sort();
        for path in paths {
            match read_file(&path) {
                Some((Some(mut rec), notes, lines)) => {
                    rec.seq_out = rec.seq_out.saturating_add(SEQ_RESTART_GAP);
                    self.lines.insert((rec.role, rec.job), lines);
                    out.jobs.push(Replayed { record: rec, notes });
                }
                _ => {
                    let damaged = path.with_extension("damaged");
                    tracing::warn!(path = %path.display(), "job journal has no readable record; set aside");
                    let _ = fs::rename(&path, &damaged);
                    out.damaged.push(damaged);
                }
            }
        }
        out.jobs.sort_by_key(|j| j.record.created_ms);
        Ok(out)
    }
}

/// One journal file read back: the newest record, the notes, the line count.
type FileRead = (Option<JobRecord>, Vec<(u64, String)>, u32);

/// The newest record, the notes and the line count of one file. `None` if the
/// file can't be opened. Unreadable lines (a torn last line) are skipped.
fn read_file(path: &Path) -> Option<FileRead> {
    let f = File::open(path).ok()?;
    let mut rec = None;
    let mut notes = Vec::new();
    let mut lines = 0u32;
    for line in BufReader::new(f).lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        lines += 1;
        match serde_json::from_str::<Line>(&line) {
            Ok(l) => {
                if let Some(r) = l.rec {
                    rec = Some(r);
                }
                if let Some(n) = l.note {
                    notes.push((l.t, n));
                }
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "skipped an unreadable journal line");
            }
        }
    }
    Some((rec, notes, lines))
}

/// The `JournalSync` line for one record.
pub fn entry_of(rec: &JobRecord, transfer: Option<(u64, u64)>) -> JournalEntry {
    JournalEntry {
        job: rec.job,
        role: rec.role,
        state: rec.sync_state(),
        last_seq: rec.seq_out,
        transfer,
    }
}

/// What to do with one of my jobs after comparing journals with the other
/// computer (SPEC 5.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncAction {
    /// Nothing to do (both agree, or the other side will act).
    Nothing,
    /// Carry on: restart a stopped transfer, send a held result, and so on.
    Resume,
    /// The other computer paused its side (low battery, heat): show it as paused.
    MirrorPause,
    /// Requester: the other computer no longer has the job.
    MarkLost,
    /// Worker: the requester no longer has the job; stop and clean up.
    DropOrphan,
    /// Worker: the requester has the result (its `ResultAck` was lost): clean up.
    TreatAsAcked,
    /// Send my final message again: the other computer missed it.
    ResendFinal,
}

/// Compare one of my records with the other computer's line for the same job
/// (`None` if it has none). Pure, so it is tested on its own.
pub fn reconcile(mine: &JobRecord, theirs: Option<&JournalEntry>) -> SyncAction {
    use JobState::*;
    let Some(t) = theirs else {
        if mine.is_ended() {
            return SyncAction::Nothing;
        }
        return match (mine.role, mine.effective()) {
            // An offer may not have arrived; the 30 s rule settles it.
            (Side::Requester, Offered) => SyncAction::Nothing,
            (Side::Requester, _) => SyncAction::MarkLost,
            (Side::Worker, _) => SyncAction::DropOrphan,
        };
    };
    if mine.is_ended() {
        if t.state.is_end() {
            return SyncAction::Nothing;
        }
        return match (mine.role, mine.state) {
            // A worker that has the ack is done; the requester will settle.
            (Side::Worker, Done) => SyncAction::Nothing,
            _ => SyncAction::ResendFinal,
        };
    }
    if t.state.is_end() {
        return match (mine.role, t.state) {
            (Side::Worker, Done) => SyncAction::TreatAsAcked,
            // The other side ended it and will send its final message again.
            _ => SyncAction::Nothing,
        };
    }
    if t.state == Paused {
        return SyncAction::MirrorPause;
    }
    SyncAction::Resume
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PauseCause;
    use link_proto::{JobOffer, JobSize, Requirements};

    fn offer(n: u8) -> JobOffer {
        JobOffer {
            job: JobId([n; 16]),
            seq: 1,
            job_type: "selftest.hash".into(),
            title: "Hash".into(),
            requirements: Requirements::default(),
            size: JobSize::default(),
            expected_secs: 10,
            deadline_unix: None,
            credentials: vec![],
            direct_only: false,
            params: vec![],
        }
    }

    fn tmp() -> tempfile::TempDir {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-jobs");
        fs::create_dir_all(&base).unwrap();
        tempfile::Builder::new()
            .prefix("journal-")
            .tempdir_in(base)
            .unwrap()
    }

    #[test]
    fn replay_returns_the_newest_record_and_bumps_sequence_numbers() {
        let d = tmp();
        let mut j = Journal::open(d.path()).unwrap();
        let mut r = JobRecord::new(Side::Worker, "Omen", offer(1), 1);
        r.seq_out = 3;
        j.write(&r, true).unwrap();
        r.move_to(JobState::Accepted, 2).unwrap();
        r.seq_out = 4;
        j.write(&r, true).unwrap();
        j.note(Side::Worker, r.job, "a note").unwrap();
        let mut j2 = Journal::open(d.path()).unwrap();
        let rep = j2.replay().unwrap();
        assert_eq!(rep.jobs.len(), 1);
        let got = &rep.jobs[0];
        assert_eq!(got.record.state, JobState::Accepted);
        assert_eq!(got.record.seq_out, 4 + SEQ_RESTART_GAP);
        assert_eq!(got.notes.len(), 1);
        assert_eq!(got.notes[0].1, "a note");
    }

    #[test]
    fn a_torn_last_line_is_skipped() {
        let d = tmp();
        let mut j = Journal::open(d.path()).unwrap();
        let mut r = JobRecord::new(Side::Requester, "Omen", offer(2), 1);
        j.write(&r, true).unwrap();
        r.move_to(JobState::Accepted, 2).unwrap();
        j.write(&r, true).unwrap();
        let p = j.path_of(Side::Requester, r.job);
        let mut f = OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"{\"t\":5,\"rec\":{\"job\":\"0").unwrap();
        drop(f);
        let rep = Journal::open(d.path()).unwrap().replay().unwrap();
        assert_eq!(rep.jobs[0].record.state, JobState::Accepted);
        assert!(rep.damaged.is_empty());
    }

    #[test]
    fn a_file_with_no_record_is_set_aside() {
        let d = tmp();
        fs::write(d.path().join("run-zz.jsonl"), b"garbage\n").unwrap();
        let rep = Journal::open(d.path()).unwrap().replay().unwrap();
        assert!(rep.jobs.is_empty());
        assert_eq!(rep.damaged.len(), 1);
        assert!(rep.damaged[0].exists());
    }

    #[test]
    fn long_journals_are_compacted_without_losing_notes() {
        let d = tmp();
        let mut j = Journal::open(d.path()).unwrap();
        let mut r = JobRecord::new(Side::Worker, "Omen", offer(3), 1);
        j.note(Side::Worker, r.job, "kept").unwrap();
        for i in 0..(COMPACT_AFTER + 5) {
            r.progress_permille = (i % 1000) as u16;
            j.write(&r, false).unwrap();
        }
        let text = fs::read_to_string(j.path_of(Side::Worker, r.job)).unwrap();
        assert!(text.lines().count() < 20, "compacted");
        let rep = Journal::open(d.path()).unwrap().replay().unwrap();
        assert_eq!(rep.jobs[0].notes[0].1, "kept");
        assert_eq!(rep.jobs[0].record.progress_permille, r.progress_permille);
    }

    fn entry(role: Side, state: JobState) -> JournalEntry {
        JournalEntry {
            job: JobId([1; 16]),
            role,
            state,
            last_seq: 1,
            transfer: None,
        }
    }

    fn rec(role: Side, state: JobState) -> JobRecord {
        let mut r = JobRecord::new(role, "Omen", offer(1), 0);
        r.state = state;
        r
    }

    /// SPEC 5.7: the comparison after a reconnect, case by case.
    #[test]
    fn reconcile_decides_resume_lost_held_and_resend() {
        use JobState::*;
        use SyncAction as A;
        let (rq, wk) = (Side::Requester, Side::Worker);
        // Both still busy: carry on.
        assert_eq!(
            reconcile(&rec(rq, Running), Some(&entry(wk, Running))),
            A::Resume
        );
        assert_eq!(
            reconcile(&rec(wk, Returning), Some(&entry(rq, Running))),
            A::Resume
        );
        assert_eq!(
            reconcile(&rec(rq, Sending), Some(&entry(wk, Sending))),
            A::Resume
        );
        // The other lost it.
        assert_eq!(reconcile(&rec(rq, Running), None), A::MarkLost);
        assert_eq!(reconcile(&rec(wk, Running), None), A::DropOrphan);
        assert_eq!(reconcile(&rec(rq, Offered), None), A::Nothing);
        // The ack was lost: the worker cleans up.
        assert_eq!(
            reconcile(&rec(wk, Returning), Some(&entry(rq, Done))),
            A::TreatAsAcked
        );
        // I ended it, the other did not hear: say it again.
        let mut c = rec(wk, Cancelled);
        c.end = None;
        assert_eq!(reconcile(&c, Some(&entry(rq, Running))), A::ResendFinal);
        assert_eq!(
            reconcile(&rec(wk, Failed), Some(&entry(rq, Running))),
            A::ResendFinal
        );
        assert_eq!(
            reconcile(&rec(rq, Done), Some(&entry(wk, Returning))),
            A::ResendFinal
        );
        assert_eq!(
            reconcile(&rec(wk, Done), Some(&entry(rq, Returning))),
            A::Nothing
        );
        // The other ended it: wait for its message.
        assert_eq!(
            reconcile(&rec(rq, Running), Some(&entry(wk, Failed))),
            A::Nothing
        );
        // Both ended: nothing.
        assert_eq!(
            reconcile(&rec(rq, Done), Some(&entry(wk, Done))),
            A::Nothing
        );
        // The other paused for its own reason.
        assert_eq!(
            reconcile(&rec(rq, Running), Some(&entry(wk, Paused))),
            A::MirrorPause
        );
    }

    #[test]
    fn sync_entries_report_link_pauses_as_the_state_left() {
        let mut r = rec(Side::Worker, JobState::Returning);
        r.pause(PauseCause::PeerAsleep, 1).unwrap();
        assert_eq!(entry_of(&r, None).state, JobState::Returning);
    }
}
