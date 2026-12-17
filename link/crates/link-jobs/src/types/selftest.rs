//! Self-test job types for tests and demos (BUILD-PLAN M7): `selftest.hash` (hashes
//! its inputs, CPU), `selftest.sleep` (runs N seconds with progress, for cancel and
//! sleep tests), `selftest.gpu-info` (reports what the GPU back-end sees). All three
//! run the job host `evani-link-jobhost` with typed sub-commands.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use link_proto::{Param, ParamValue, Requirements};

use crate::jobtype::{
    DefaultLimits, Invocation, InvocationContext, JobType, JobTypeError, ParamKind, ParamSpec,
    Params, ToolLocations, ToolStatus,
};

use super::{find_jobhost, list_inputs};

pub const HASH_ID: &str = "selftest.hash";
pub const SLEEP_ID: &str = "selftest.sleep";
pub const GPU_INFO_ID: &str = "selftest.gpu-info";

/// The file `selftest.hash` writes in `out/`, in `b3sum` format.
pub const HASH_OUTPUT: &str = "hashes.txt";
/// The manifest `selftest.hash` reads from `work/`: input paths relative to `in/`,
/// `/` between parts, UTF-8, each ended by a NUL (a name can hold a line break on
/// a Mac, never a NUL). The job host checks every entry again and refuses one that
/// would leave the input folder.
pub const HASH_MANIFEST: &str = ".evani-link-inputs.txt";
/// The file `selftest.gpu-info` writes in `out/`.
pub const GPU_INFO_OUTPUT: &str = "gpu.json";

/// `selftest.hash`: BLAKE3 of the input files.
pub struct Hash;

const HASH_PARAMS: &[ParamSpec] = &[ParamSpec::repeated("file", ParamKind::InputPath)];

impl JobType for Hash {
    fn id(&self) -> &'static str {
        HASH_ID
    }
    fn name(&self) -> &'static str {
        "File hash self-test"
    }
    fn params(&self) -> &'static [ParamSpec] {
        HASH_PARAMS
    }
    fn requirements(&self, _params: &Params<'_>) -> Requirements {
        Requirements {
            cpu_cores: 1,
            ram_bytes: 64 << 20,
            tools: vec![super::JOBHOST_TOOL.into()],
            ..Default::default()
        }
    }
    fn find_tool(&self, locations: &ToolLocations) -> ToolStatus {
        find_jobhost(locations)
    }
    fn invocation(&self, ctx: &InvocationContext<'_>) -> Result<Invocation, JobTypeError> {
        let named = ctx.params.all_input_paths("file");
        let rels: Vec<String> = if named.is_empty() {
            list_inputs(&ctx.folder.inputs())
        } else {
            named.iter().map(|s| s.to_string()).collect()
        };
        // The file list goes in a manifest in the job's working folder, never on the
        // command line: a folder of thousands of files would pass the 32,767
        // character limit of a Windows command line (and ARG_MAX on a Mac). The
        // argument list stays a fixed handful of entries whatever the input count.
        let mut list = String::new();
        for r in &rels {
            ctx.input(r)?;
            list.push_str(r);
            list.push('\0');
        }
        let manifest = ctx.folder.work().join(HASH_MANIFEST);
        std::fs::write(&manifest, list).map_err(|e| {
            JobTypeError::Input(format!(
                "The job's list of input files could not be written ({e})."
            ))
        })?;
        let args: Vec<OsString> = vec![
            "hash".into(),
            "--out".into(),
            ctx.folder.outputs().join(HASH_OUTPUT).into(),
            "--base".into(),
            ctx.folder.inputs().into(),
            "--list".into(),
            manifest.into(),
        ];
        Ok(Invocation {
            args,
            env: Vec::new(),
        })
    }
    fn default_limits(&self) -> DefaultLimits {
        DefaultLimits {
            time: Duration::from_secs(6 * 3600),
            memory_bytes: 256 << 20,
            ..Default::default()
        }
    }
    /// Split by files: each part hashes a share of the inputs.
    fn split(
        &self,
        params: &Params<'_>,
        inputs: &[String],
        max_parts: u32,
    ) -> Option<Vec<Vec<Param>>> {
        let named = params.all_input_paths("file");
        let files: Vec<String> = if named.is_empty() {
            inputs.to_vec()
        } else {
            named.iter().map(|s| s.to_string()).collect()
        };
        if files.is_empty() || max_parts == 0 {
            return None;
        }
        let parts = (max_parts as usize).min(files.len());
        let mut out: Vec<Vec<Param>> = vec![Vec::new(); parts];
        for (i, f) in files.into_iter().enumerate() {
            out[i % parts].push(Param {
                name: "file".into(),
                value: ParamValue::InputPath(f),
            });
        }
        Some(out)
    }
    /// Merge: one `hashes.txt` with every part's lines, sorted by file name.
    fn merge(&self, parts: &[PathBuf], into: &Path) -> Result<(), JobTypeError> {
        let mut lines = Vec::new();
        for p in parts {
            let text = std::fs::read_to_string(p.join(HASH_OUTPUT)).map_err(|_| {
                JobTypeError::Output("A part of the hash job has no result.".into())
            })?;
            lines.extend(text.lines().filter(|l| !l.is_empty()).map(str::to_string));
        }
        lines.sort_by(|a, b| a.get(66..).cmp(&b.get(66..)));
        lines.dedup();
        std::fs::create_dir_all(into)
            .and_then(|_| {
                let mut s = lines.join("\n");
                s.push('\n');
                std::fs::write(into.join(HASH_OUTPUT), s)
            })
            .map_err(|e| {
                JobTypeError::Output(format!("The merged result could not be written ({e})."))
            })
    }
}

/// `selftest.sleep`: runs `secs` seconds and reports progress each second.
pub struct Sleep;

const SLEEP_PARAMS: &[ParamSpec] = &[ParamSpec::required(
    "secs",
    ParamKind::Int {
        min: 0,
        max: 24 * 3600,
    },
)];

impl JobType for Sleep {
    fn id(&self) -> &'static str {
        SLEEP_ID
    }
    fn name(&self) -> &'static str {
        "Wait self-test"
    }
    fn params(&self) -> &'static [ParamSpec] {
        SLEEP_PARAMS
    }
    fn requirements(&self, _params: &Params<'_>) -> Requirements {
        Requirements {
            tools: vec![super::JOBHOST_TOOL.into()],
            ..Default::default()
        }
    }
    fn find_tool(&self, locations: &ToolLocations) -> ToolStatus {
        find_jobhost(locations)
    }
    fn invocation(&self, ctx: &InvocationContext<'_>) -> Result<Invocation, JobTypeError> {
        let secs = ctx.params.int("secs").unwrap_or(0);
        Ok(Invocation {
            args: vec!["sleep".into(), "--secs".into(), secs.to_string().into()],
            env: Vec::new(),
        })
    }
    fn default_limits(&self) -> DefaultLimits {
        DefaultLimits {
            time: Duration::from_secs(25 * 3600),
            memory_bytes: 64 << 20,
            ..Default::default()
        }
    }
}

/// `selftest.gpu-info`: what the GPU back-end sees from inside the sandbox.
pub struct GpuInfo;

impl JobType for GpuInfo {
    fn id(&self) -> &'static str {
        GPU_INFO_ID
    }
    fn name(&self) -> &'static str {
        "Graphics card self-test"
    }
    fn params(&self) -> &'static [ParamSpec] {
        &[]
    }
    fn requirements(&self, _params: &Params<'_>) -> Requirements {
        Requirements {
            tools: vec![super::JOBHOST_TOOL.into()],
            ..Default::default()
        }
    }
    fn find_tool(&self, locations: &ToolLocations) -> ToolStatus {
        find_jobhost(locations)
    }
    fn invocation(&self, ctx: &InvocationContext<'_>) -> Result<Invocation, JobTypeError> {
        Ok(Invocation {
            args: vec![
                "gpu-info".into(),
                "--out".into(),
                ctx.folder.outputs().join(GPU_INFO_OUTPUT).into(),
            ],
            env: Vec::new(),
        })
    }
    fn default_limits(&self) -> DefaultLimits {
        DefaultLimits {
            time: Duration::from_secs(120),
            memory_bytes: 512 << 20,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_splits_by_file_and_merges_sorted() {
        let inputs: Vec<String> = (0..5).map(|i| format!("f{i}")).collect();
        let empty: Vec<Param> = vec![];
        let parts = Hash
            .split(&Params::check(HASH_PARAMS, &empty).unwrap(), &inputs, 2)
            .unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].len() + parts[1].len(), 5);

        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-jobs");
        std::fs::create_dir_all(&base).unwrap();
        let t = tempfile::Builder::new()
            .prefix("merge-")
            .tempdir_in(base)
            .unwrap();
        let a = t.path().join("a");
        let b = t.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let h = "0".repeat(64);
        std::fs::write(a.join(HASH_OUTPUT), format!("{h}  z\n{h}  b\n")).unwrap();
        std::fs::write(b.join(HASH_OUTPUT), format!("{h}  a\n")).unwrap();
        Hash.merge(&[a, b], &t.path().join("m")).unwrap();
        let m = std::fs::read_to_string(t.path().join("m").join(HASH_OUTPUT)).unwrap();
        assert_eq!(m, format!("{h}  a\n{h}  b\n{h}  z\n"));
    }
}
