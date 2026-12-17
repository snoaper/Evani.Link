//! Job types: the allow-list compiled into each release (BUILD-PLAN M7, SPEC 5,
//! SPEC 7.1 "A job misbehaves on the worker: only known job types run").
//!
//! A job type is Rust code implementing [`JobType`]. It names the fixed executable it
//! runs (found at a known install location and checked by version, optionally by
//! hash), states its typed parameters, turns them into requirements for the offer
//! (SPEC 4.4), and builds the tool's argument list from those typed fields itself.
//! There is no job type that takes a command line or a script, so no remote shell
//! exists. An unknown type ID is declined with `missing_capability`.
//!
//! The [`Registry`] holds the allow-list ([`crate::types::builtin`]) and what was
//! found of each type's tool on this computer.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use link_proto::{DeclineReason, Hash32, Param, ParamValue, Requirements, ToolInfo};

use crate::runner::folder::{JobFolder, OutputFile};

/// Most parameters one job may carry.
pub const MAX_PARAMS: usize = 256;
/// Longest parameter name.
pub const MAX_PARAM_NAME: usize = 64;
/// Longest relative input path (in characters).
pub const MAX_INPUT_PATH: usize = 1024;

/// What kind of value a parameter takes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamKind {
    /// Free text, passed to the tool as one argument, never through a shell.
    Text { max_len: usize },
    /// A whole number in a range.
    Int { min: i64, max: i64 },
    /// A number in a range.
    Float { min: f64, max: f64 },
    /// Yes or no.
    Bool,
    /// A path relative to the job's input folder (SPEC 5.2). Checked to stay inside it.
    InputPath,
    /// One word out of a fixed list.
    Choice(&'static [&'static str]),
}

impl ParamKind {
    fn plain(&self) -> String {
        match self {
            ParamKind::Text { .. } => "text".into(),
            ParamKind::Int { .. } => "a whole number".into(),
            ParamKind::Float { .. } => "a number".into(),
            ParamKind::Bool => "yes or no".into(),
            ParamKind::InputPath => "a file in the job's inputs".into(),
            ParamKind::Choice(c) => format!("one of {}", c.join(", ")),
        }
    }
}

/// One parameter a job type accepts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamSpec {
    pub name: &'static str,
    pub kind: ParamKind,
    pub required: bool,
    /// May appear more than once (for example one `file` per input file).
    pub repeatable: bool,
}

impl ParamSpec {
    pub const fn required(name: &'static str, kind: ParamKind) -> Self {
        Self {
            name,
            kind,
            required: true,
            repeatable: false,
        }
    }
    pub const fn optional(name: &'static str, kind: ParamKind) -> Self {
        Self {
            name,
            kind,
            required: false,
            repeatable: false,
        }
    }
    pub const fn repeated(name: &'static str, kind: ParamKind) -> Self {
        Self {
            name,
            kind,
            required: false,
            repeatable: true,
        }
    }
}

/// Why a job's parameters were refused. Every message is a plain sentence.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ParamError {
    #[error("The job has too many settings ({0}).")]
    TooMany(usize),
    #[error("The job has a setting \"{0}\" that this kind of job doesn't use.")]
    Unknown(String),
    #[error("The job is missing the setting \"{0}\".")]
    Missing(&'static str),
    #[error("The job gives the setting \"{0}\" more than once.")]
    Duplicate(&'static str),
    #[error("The setting \"{name}\" should be {expected}.")]
    WrongKind {
        name: &'static str,
        expected: String,
    },
    #[error("The setting \"{name}\" must be between {min} and {max}.")]
    OutOfRange {
        name: &'static str,
        min: String,
        max: String,
    },
    #[error("The setting \"{name}\" is longer than {max} characters.")]
    TooLong { name: &'static str, max: usize },
    #[error("The setting \"{name}\" contains a character that can't be passed to a program.")]
    NulCharacter { name: &'static str },
    #[error("The setting \"{name}\" must be {expected}.")]
    NotAChoice {
        name: &'static str,
        expected: String,
    },
    #[error(
        "The file \"{path}\" in the setting \"{name}\" is not a plain path inside the job's inputs."
    )]
    BadPath { name: &'static str, path: String },
    #[error("{0}")]
    Invalid(String),
}

/// A job's parameters, checked against its type's [`ParamSpec`]s. Accessors return
/// `None` for an optional parameter that was left out.
#[derive(Debug, Clone, Copy)]
pub struct Params<'a> {
    list: &'a [Param],
}

impl<'a> Params<'a> {
    /// Check `list` against `specs`: no unknown names, no duplicates of a
    /// non-repeatable parameter, every required one present, every value of the
    /// right kind and in range, input paths relative and inside the inputs.
    pub fn check(specs: &[ParamSpec], list: &'a [Param]) -> Result<Self, ParamError> {
        if list.len() > MAX_PARAMS {
            return Err(ParamError::TooMany(list.len()));
        }
        let mut seen: HashMap<&'static str, usize> = HashMap::new();
        for p in list {
            let spec = specs.iter().find(|s| s.name == p.name).ok_or_else(|| {
                let mut n = p.name.clone();
                n.truncate(MAX_PARAM_NAME);
                ParamError::Unknown(n)
            })?;
            let count = seen.entry(spec.name).or_insert(0);
            *count += 1;
            if *count > 1 && !spec.repeatable {
                return Err(ParamError::Duplicate(spec.name));
            }
            check_value(spec, &p.value)?;
        }
        for s in specs {
            if s.required && !seen.contains_key(s.name) {
                return Err(ParamError::Missing(s.name));
            }
        }
        Ok(Self { list })
    }

    /// A view of a list that was already checked (the runner keeps the list it
    /// checked at start and reads it again while the job runs).
    pub(crate) fn unchecked(list: &'a [Param]) -> Self {
        Self { list }
    }

    /// The raw list (already checked).
    pub fn raw(&self) -> &'a [Param] {
        self.list
    }

    fn first(&self, name: &str) -> Option<&'a ParamValue> {
        self.list.iter().find(|p| p.name == name).map(|p| &p.value)
    }

    pub fn text(&self, name: &str) -> Option<&'a str> {
        match self.first(name)? {
            ParamValue::Text(s) => Some(s),
            _ => None,
        }
    }
    pub fn int(&self, name: &str) -> Option<i64> {
        match self.first(name)? {
            ParamValue::Int(v) => Some(*v),
            _ => None,
        }
    }
    pub fn float(&self, name: &str) -> Option<f64> {
        match self.first(name)? {
            ParamValue::Float(v) => Some(*v),
            ParamValue::Int(v) => Some(*v as f64),
            _ => None,
        }
    }
    pub fn bool(&self, name: &str) -> Option<bool> {
        match self.first(name)? {
            ParamValue::Bool(v) => Some(*v),
            _ => None,
        }
    }
    pub fn input_path(&self, name: &str) -> Option<&'a str> {
        match self.first(name)? {
            ParamValue::InputPath(s) => Some(s),
            _ => None,
        }
    }
    /// Every value of a repeatable text parameter, in order.
    pub fn all_text(&self, name: &str) -> Vec<&'a str> {
        self.list
            .iter()
            .filter(|p| p.name == name)
            .filter_map(|p| match &p.value {
                ParamValue::Text(s) => Some(s.as_str()),
                _ => None,
            })
            .collect()
    }
    /// Every value of a repeatable input-path parameter, in order.
    pub fn all_input_paths(&self, name: &str) -> Vec<&'a str> {
        self.list
            .iter()
            .filter(|p| p.name == name)
            .filter_map(|p| match &p.value {
                ParamValue::InputPath(s) => Some(s.as_str()),
                _ => None,
            })
            .collect()
    }
    /// The value of a choice parameter (stored as text).
    pub fn choice(&self, name: &str) -> Option<&'a str> {
        self.text(name)
    }
}

fn check_value(spec: &ParamSpec, v: &ParamValue) -> Result<(), ParamError> {
    let wrong = || ParamError::WrongKind {
        name: spec.name,
        expected: spec.kind.plain(),
    };
    match (&spec.kind, v) {
        (ParamKind::Text { max_len }, ParamValue::Text(s)) => {
            if s.chars().count() > *max_len {
                return Err(ParamError::TooLong {
                    name: spec.name,
                    max: *max_len,
                });
            }
            if s.contains('\0') {
                return Err(ParamError::NulCharacter { name: spec.name });
            }
            Ok(())
        }
        (ParamKind::Int { min, max }, ParamValue::Int(i)) => {
            if i < min || i > max {
                return Err(ParamError::OutOfRange {
                    name: spec.name,
                    min: min.to_string(),
                    max: max.to_string(),
                });
            }
            Ok(())
        }
        (ParamKind::Float { min, max }, ParamValue::Float(f)) => {
            if !f.is_finite() || f < min || f > max {
                return Err(ParamError::OutOfRange {
                    name: spec.name,
                    min: min.to_string(),
                    max: max.to_string(),
                });
            }
            Ok(())
        }
        (ParamKind::Bool, ParamValue::Bool(_)) => Ok(()),
        (ParamKind::InputPath, ParamValue::InputPath(p)) => check_input_path(spec.name, p),
        (ParamKind::Choice(choices), ParamValue::Text(s)) => {
            if choices.contains(&s.as_str()) {
                Ok(())
            } else {
                Err(ParamError::NotAChoice {
                    name: spec.name,
                    expected: spec.kind.plain(),
                })
            }
        }
        _ => Err(wrong()),
    }
}

/// An input path must be relative, use `/`, and stay inside the input folder: no
/// `..`, no `.`, no drive letters, no `:` (Windows alternate streams), no backslash,
/// no NUL, no empty parts.
pub fn check_input_path(name: &'static str, p: &str) -> Result<(), ParamError> {
    let bad = || ParamError::BadPath {
        name,
        path: p.chars().take(200).collect(),
    };
    if p.is_empty()
        || p.chars().count() > MAX_INPUT_PATH
        || p.contains(['\0', '\\', ':'])
        || p.starts_with('/')
    {
        return Err(bad());
    }
    for part in p.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.ends_with(' ') {
            return Err(bad());
        }
    }
    // Belt and braces: the platform's own parser must agree it is plain and relative.
    for c in Path::new(p).components() {
        if !matches!(c, Component::Normal(_)) {
            return Err(bad());
        }
    }
    Ok(())
}

/// The fixed program a job type runs, as found on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundTool {
    /// Name shown in the capability report (`ToolInfo.name`), e.g. `blender`.
    pub name: String,
    /// Version as the tool reports it, e.g. `4.2.3`.
    pub version: String,
    /// Full path of the executable.
    pub path: PathBuf,
    /// BLAKE3 of the executable when the type pins hashes.
    pub blake3: Option<Hash32>,
    /// Size and modification time when found, so a replaced file is noticed.
    pub stamp: Option<(u64, SystemTime)>,
}

impl FoundTool {
    pub fn to_proto(&self) -> ToolInfo {
        ToolInfo {
            name: self.name.clone(),
            version: self.version.clone(),
        }
    }

    /// True when the file on disk still has the size and time it had when found.
    pub fn unchanged(&self) -> bool {
        match (&self.stamp, file_stamp(&self.path)) {
            (Some(a), Some(b)) => *a == b,
            (None, _) => self.path.is_file(),
            _ => false,
        }
    }
}

/// Size and modification time of a file.
pub fn file_stamp(p: &Path) -> Option<(u64, SystemTime)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// Whether a job type can run here, and if not, why (a plain sentence).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolStatus {
    Ready(FoundTool),
    Unavailable(String),
}

/// Where to look for tools. Empty fields mean "the known install locations".
#[derive(Debug, Clone, Default)]
pub struct ToolLocations {
    /// The job host. Default: `evani-link-jobhost` next to the running program.
    pub jobhost: Option<PathBuf>,
    /// Blender's executable, when the owner points at a copy in an unusual place.
    pub blender: Option<PathBuf>,
}

impl ToolLocations {
    /// The job host's path: the explicit one, else next to the running program.
    pub fn jobhost_path(&self) -> Option<PathBuf> {
        if let Some(p) = &self.jobhost {
            return Some(p.clone());
        }
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        Some(dir.join(format!(
            "evani-link-jobhost{}",
            std::env::consts::EXE_SUFFIX
        )))
    }
}

/// What a job type needs from the sandbox beyond the limits in `JobStart`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxNeeds {
    /// Most processes alive at once (Windows Job Object active-process limit).
    pub max_processes: u32,
    /// Stop the job with `timeout` when it prints nothing for this long (SPEC 8,
    /// "Stall or timeout"). `None`: only the time limit applies.
    pub stall_secs: Option<u64>,
    /// Remove every privilege from the job's token (Windows). Keep `true` unless a
    /// tool is shown to need one (BUILD-PLAN 8.2, "Low-integrity sandbox breaks a job
    /// tool").
    pub minimal_privileges: bool,
}

impl Default for SandboxNeeds {
    fn default() -> Self {
        Self {
            max_processes: 16,
            stall_secs: None,
            minimal_privileges: true,
        }
    }
}

/// Limits a job type uses when `JobStart` leaves one at zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefaultLimits {
    pub time: Duration,
    pub memory_bytes: u64,
    pub disk_bytes: u64,
}

impl Default for DefaultLimits {
    fn default() -> Self {
        Self {
            time: Duration::from_secs(60 * 60),
            memory_bytes: 2 << 30,
            disk_bytes: 8 << 30,
        }
    }
}

/// Everything a job type may use to build its tool's arguments.
pub struct InvocationContext<'a> {
    pub params: Params<'a>,
    pub tool: &'a FoundTool,
    pub folder: &'a JobFolder,
    /// Threads the job may use (the open-to-jobs CPU share of this computer).
    pub cpu_threads: u32,
}

impl InvocationContext<'_> {
    /// The full path of an input file named by an input-path parameter. The file
    /// must exist in the input folder and be a plain file, not a link.
    pub fn input(&self, rel: &str) -> Result<PathBuf, JobTypeError> {
        check_input_path("file", rel).map_err(JobTypeError::Params)?;
        let p = self.folder.inputs().join(rel);
        match std::fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_file() => Ok(p),
            Ok(_) => Err(JobTypeError::Input(format!(
                "The input \"{rel}\" is not a plain file."
            ))),
            Err(_) => Err(JobTypeError::Input(format!(
                "The input file \"{rel}\" did not arrive."
            ))),
        }
    }
}

/// The argument list and extra environment a job type builds. The program is always
/// the type's [`FoundTool`]; a job type cannot choose another one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Invocation {
    pub args: Vec<OsString>,
    /// Extra variables (names: `A-Z`, `0-9`, `_`). Values are built by the type's
    /// own code, never copied from the peer.
    pub env: Vec<(String, OsString)>,
}

/// A line the tool printed, as the job type reads it.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolLine {
    Progress {
        permille: u16,
        note: String,
    },
    Log(String),
    Summary(String),
    /// The tool said something that means the job cannot do what was asked (e.g.
    /// Blender found no CUDA device and would fall back to the processor). The
    /// runner stops the job with `tool_error` and this plain sentence.
    Fatal(String),
}

/// Why a job type could not prepare or finish a run.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum JobTypeError {
    #[error(transparent)]
    Params(#[from] ParamError),
    #[error("{0}")]
    Input(String),
    #[error("{0}")]
    Output(String),
    #[error("This kind of job can't be split into parts.")]
    NotSplittable,
    #[error("{0}")]
    Other(String),
}

/// A job type: Rust code compiled into the release (BUILD-PLAN M7).
pub trait JobType: Send + Sync + 'static {
    /// The type ID sent in `JobOffer.job_type`, e.g. `selftest.hash`.
    fn id(&self) -> &'static str;
    /// A short plain name for the UI, e.g. "Blender render".
    fn name(&self) -> &'static str;
    /// The parameters this type accepts.
    fn params(&self) -> &'static [ParamSpec];
    /// Checks across parameters beyond each one's own range (e.g. start <= end).
    fn validate(&self, _params: &Params<'_>) -> Result<(), ParamError> {
        Ok(())
    }
    /// The offer's requirements, from the typed parameters (SPEC 4.4). Disk for the
    /// inputs and the result is added by the dispatch side from `JobSize`.
    fn requirements(&self, params: &Params<'_>) -> Requirements;
    /// Find this type's fixed executable at its known locations and check its
    /// version (and hash, if the type pins one). May run the tool briefly.
    fn find_tool(&self, locations: &ToolLocations) -> ToolStatus;
    /// Build the argument list from typed fields. Never a shell, never a command line.
    fn invocation(&self, ctx: &InvocationContext<'_>) -> Result<Invocation, JobTypeError>;
    /// Sandbox needs beyond the agreed limits.
    fn sandbox(&self) -> SandboxNeeds {
        SandboxNeeds::default()
    }
    /// Limits used when `JobStart` leaves one at zero.
    fn default_limits(&self) -> DefaultLimits {
        DefaultLimits::default()
    }
    /// Read a plain (non-protocol) line the tool printed, e.g. Blender's
    /// "Saved: ..." lines as progress. `None`: treat it as a log line.
    fn parse_line(
        &self,
        _line: &str,
        _params: &Params<'_>,
        _state: &mut LineState,
    ) -> Option<ToolLine> {
        None
    }
    /// The result files once the tool has finished well. Default: every plain file
    /// in the output folder (links and reparse points refused).
    fn collect_output(&self, folder: &JobFolder) -> Result<Vec<OutputFile>, JobTypeError> {
        folder
            .collect_outputs()
            .map_err(|e| JobTypeError::Output(e.to_string()))
    }
    /// A plain sentence for a tool that stopped with an error.
    fn failure_message(&self, exit_code: Option<i32>) -> String {
        match exit_code {
            Some(c) => format!("{} stopped with an error (exit code {c}).", self.name()),
            None => format!("{} stopped unexpectedly.", self.name()),
        }
    }
    /// For splittable types (M8): the parameters of each part, at most `max_parts`.
    /// `inputs` lists the job's input files (relative paths). `None`: not splittable.
    fn split(
        &self,
        _params: &Params<'_>,
        _inputs: &[String],
        _max_parts: u32,
    ) -> Option<Vec<Vec<Param>>> {
        None
    }
    /// For splittable types (M8): merge the parts' output folders into `into`.
    fn merge(&self, _parts: &[PathBuf], _into: &Path) -> Result<(), JobTypeError> {
        Err(JobTypeError::NotSplittable)
    }
}

/// Per-run scratch state a job type may keep while reading its tool's lines.
#[derive(Debug, Default, Clone)]
pub struct LineState {
    pub counter: u64,
}

impl fmt::Debug for dyn JobType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JobType({})", self.id())
    }
}

/// An offer or a start the worker refuses, with the SPEC 4.4 reason and a sentence.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct Refusal {
    pub reason: DeclineReason,
    pub message: String,
}

impl Refusal {
    fn missing(message: String) -> Self {
        Self {
            reason: DeclineReason::MissingCapability,
            message,
        }
    }
}

/// The allow-list of job types and what was found of their tools.
pub struct Registry {
    types: BTreeMap<&'static str, Arc<dyn JobType>>,
    tools: RwLock<HashMap<&'static str, ToolStatus>>,
    locations: ToolLocations,
}

impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registry")
            .field("types", &self.types.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Registry {
    /// A registry of exactly these types. Tools are looked for on first use, or by
    /// [`Registry::refresh_tools`].
    pub fn new(types: Vec<Arc<dyn JobType>>, locations: ToolLocations) -> Self {
        let mut map = BTreeMap::new();
        for t in types {
            map.insert(t.id(), t);
        }
        Self {
            types: map,
            tools: RwLock::new(HashMap::new()),
            locations,
        }
    }

    /// The release allow-list ([`crate::types::builtin`]); with the cargo feature
    /// `test-job-types`, the test-only types too.
    pub fn builtin(locations: ToolLocations) -> Self {
        Self::new(crate::types::builtin(), locations)
    }

    pub fn locations(&self) -> &ToolLocations {
        &self.locations
    }

    /// Every type ID compiled in, sorted.
    pub fn ids(&self) -> Vec<&'static str> {
        self.types.keys().copied().collect()
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn JobType>> {
        self.types.get(id).cloned()
    }

    /// Look for every type's tool again (at agent start, after an install, on demand).
    /// Blocking: may run each tool's version check. Call off the async runtime.
    pub fn refresh_tools(&self) {
        let found: Vec<(&'static str, ToolStatus)> = self
            .types
            .iter()
            .map(|(id, t)| (*id, t.find_tool(&self.locations)))
            .collect();
        if let Ok(mut map) = self.tools.write() {
            for (id, st) in found {
                map.insert(id, st);
            }
        }
    }

    /// Look for one type's tool again.
    pub fn refresh_tool(&self, id: &str) -> Option<ToolStatus> {
        let t = self.types.get(id)?;
        let st = t.find_tool(&self.locations);
        if let Ok(mut map) = self.tools.write() {
            map.insert(t.id(), st.clone());
        }
        Some(st)
    }

    /// Whether a type's tool is here; looks for it the first time.
    pub fn status(&self, id: &str) -> Option<ToolStatus> {
        if let Ok(map) = self.tools.read()
            && let Some(st) = map.get(id)
        {
            return Some(st.clone());
        }
        self.refresh_tool(id)
    }

    /// For `CapabilityReport.job_types` (SPEC 4.2): the types whose tool is here.
    pub fn available_job_types(&self) -> Vec<String> {
        self.ids()
            .into_iter()
            .filter(|id| matches!(self.status(id), Some(ToolStatus::Ready(_))))
            .map(str::to_string)
            .collect()
    }

    /// For `CapabilityReport.tools` (SPEC 4.2): the tools found, one entry per tool.
    pub fn tool_report(&self) -> Vec<ToolInfo> {
        let mut seen = BTreeMap::new();
        for id in self.ids() {
            if let Some(ToolStatus::Ready(t)) = self.status(id) {
                seen.insert(t.name.clone(), t.to_proto());
            }
        }
        seen.into_values().collect()
    }

    /// Type and parameter checks of an offer (part of SPEC 4.4's "requirements fit"):
    /// unknown type or missing tool → `missing_capability`; parameters that break the
    /// type's rules → `policy`. On success, the requirements the parameters imply.
    pub fn check_offer(&self, job_type: &str, params: &[Param]) -> Result<Requirements, Refusal> {
        let (t, _) = self.resolve(job_type)?;
        let p = Params::check(t.params(), params).map_err(|e| Refusal {
            reason: DeclineReason::Policy,
            message: e.to_string(),
        })?;
        t.validate(&p).map_err(|e| Refusal {
            reason: DeclineReason::Policy,
            message: e.to_string(),
        })?;
        Ok(t.requirements(&p))
    }

    /// The requirements a requester puts in its offer for this type and parameters.
    pub fn offer_requirements(
        &self,
        job_type: &str,
        params: &[Param],
    ) -> Result<Requirements, Refusal> {
        let t = self.get(job_type).ok_or_else(|| unknown_type(job_type))?;
        let p = Params::check(t.params(), params).map_err(|e| Refusal {
            reason: DeclineReason::Policy,
            message: e.to_string(),
        })?;
        t.validate(&p).map_err(|e| Refusal {
            reason: DeclineReason::Policy,
            message: e.to_string(),
        })?;
        Ok(t.requirements(&p))
    }

    /// The type and its ready tool, or `missing_capability` with a plain sentence.
    pub fn resolve(&self, job_type: &str) -> Result<(Arc<dyn JobType>, FoundTool), Refusal> {
        let t = self.get(job_type).ok_or_else(|| unknown_type(job_type))?;
        let mut st = self.status(t.id());
        if let Some(ToolStatus::Ready(tool)) = &st
            && !tool.unchanged()
        {
            st = self.refresh_tool(t.id());
        }
        match st {
            Some(ToolStatus::Ready(tool)) => Ok((t, tool)),
            Some(ToolStatus::Unavailable(why)) => Err(Refusal::missing(why)),
            None => Err(unknown_type(job_type)),
        }
    }
}

fn unknown_type(job_type: &str) -> Refusal {
    let shown: String = job_type
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    Refusal::missing(format!(
        "This computer's Evani.Link doesn't know the job type \"{shown}\"."
    ))
}

/// Run `program args` (outside the sandbox, for a version check) and return what it
/// printed, or `None` if it did not finish in `timeout` or could not start.
pub fn run_for_version(program: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut out).take(64 * 1024).read_to_end(&mut buf);
        buf
    });
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let buf = reader.join().ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// BLAKE3 of a file, for job types that pin their tool's hash.
pub fn hash_file(path: &Path) -> std::io::Result<Hash32> {
    let mut f = std::fs::File::open(path)?;
    let mut h = blake3::Hasher::new();
    std::io::copy(&mut f, &mut h)?;
    Ok(*h.finalize().as_bytes())
}

/// Parse "major.minor[.patch]" from the start of `s`.
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let s = s.trim();
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let mut it = s[..end].split('.').filter(|p| !p.is_empty());
    let major = it.next()?.parse().ok()?;
    let minor = it.next()?.parse().ok()?;
    let patch = it.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPECS: &[ParamSpec] = &[
        ParamSpec::required("file", ParamKind::InputPath),
        ParamSpec::optional("n", ParamKind::Int { min: 1, max: 10 }),
        ParamSpec::optional("mode", ParamKind::Choice(&["A", "B"])),
        ParamSpec::repeated("arg", ParamKind::Text { max_len: 8 }),
    ];

    fn p(name: &str, value: ParamValue) -> Param {
        Param {
            name: name.into(),
            value,
        }
    }

    #[test]
    fn good_parameters_pass_and_read_back() {
        let list = vec![
            p("file", ParamValue::InputPath("scenes/a.blend".into())),
            p("n", ParamValue::Int(3)),
            p("arg", ParamValue::Text("x".into())),
            p("arg", ParamValue::Text("y".into())),
            p("mode", ParamValue::Text("B".into())),
        ];
        let ps = Params::check(SPECS, &list).unwrap();
        assert_eq!(ps.input_path("file"), Some("scenes/a.blend"));
        assert_eq!(ps.int("n"), Some(3));
        assert_eq!(ps.all_text("arg"), vec!["x", "y"]);
        assert_eq!(ps.choice("mode"), Some("B"));
    }

    #[test]
    fn each_bad_parameter_has_its_own_plain_error() {
        let base = p("file", ParamValue::InputPath("a".into()));
        let cases: Vec<(Vec<Param>, &str)> = vec![
            (vec![], "missing"),
            (
                vec![base.clone(), p("zzz", ParamValue::Bool(true))],
                "doesn't use",
            ),
            (vec![base.clone(), base.clone()], "more than once"),
            (vec![p("file", ParamValue::Text("a".into()))], "should be"),
            (
                vec![base.clone(), p("n", ParamValue::Int(11))],
                "between 1 and 10",
            ),
            (
                vec![base.clone(), p("arg", ParamValue::Text("123456789".into()))],
                "longer than",
            ),
            (
                vec![base.clone(), p("arg", ParamValue::Text("a\0b".into()))],
                "can't be passed",
            ),
            (
                vec![base.clone(), p("mode", ParamValue::Text("C".into()))],
                "one of A, B",
            ),
        ];
        for (list, want) in cases {
            let e = Params::check(SPECS, &list).unwrap_err().to_string();
            assert!(e.contains(want), "{e:?} should mention {want:?}");
            assert!(e.ends_with('.'), "{e:?} is a sentence");
        }
    }

    #[test]
    fn input_paths_cannot_leave_the_input_folder() {
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a/./b",
            "C:/x",
            "C:x",
            "a\\b",
            "a//b",
            "a/",
            "file.txt:stream",
            "x\0y",
            "dir /x",
        ] {
            assert!(
                check_input_path("f", bad).is_err(),
                "{bad:?} should be refused"
            );
        }
        for good in [
            "a",
            "a/b.blend",
            "scènes/日本/frame 01.png",
            ".hidden",
            "a..b",
        ] {
            assert!(check_input_path("f", good).is_ok(), "{good:?} should pass");
        }
    }

    #[test]
    fn versions_parse() {
        assert_eq!(parse_version("4.2.3 LTS"), Some((4, 2, 3)));
        assert_eq!(parse_version("3.6"), Some((3, 6, 0)));
        assert_eq!(parse_version("x"), None);
    }

    #[test]
    fn unknown_type_is_missing_capability() {
        let r = Registry::new(vec![], ToolLocations::default());
        let e = r.check_offer("no.such.type", &[]).unwrap_err();
        assert_eq!(e.reason, DeclineReason::MissingCapability);
        assert!(e.message.contains("no.such.type"));
    }
}
