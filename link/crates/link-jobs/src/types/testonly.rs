//! Test-only job types (cargo feature `test-job-types`; BUILD-PLAN M7 acceptance 6
//! and 7). They misbehave on purpose so the sandbox tests can show it holds. The
//! job host refuses these behaviours when built without the feature, and a release
//! build has neither these types nor the behaviours.

use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

use link_proto::Requirements;

use crate::jobtype::{
    DefaultLimits, Invocation, InvocationContext, JobType, JobTypeError, ParamKind, ParamSpec,
    Params, SandboxNeeds, ToolLocations, ToolStatus,
};

use super::find_jobhost;

pub const WRITE_FILE_ID: &str = "test.write-file";
pub const MEMORY_HOG_ID: &str = "test.memory-hog";
pub const OVERRUN_ID: &str = "test.overrun";
pub const STALL_ID: &str = "test.stall";
pub const GRANDCHILD_ID: &str = "test.grandchild";
pub const ECHO_ARGS_ID: &str = "test.echo-args";
pub const FILL_DISK_ID: &str = "test.fill-disk";

/// The file `test.echo-args` writes in `out/`: a JSON array of every argument the
/// job host received after its program name.
pub const ECHO_OUTPUT: &str = "args.json";

const PATH_PARAMS: &[ParamSpec] = &[ParamSpec::required(
    "path",
    ParamKind::Text { max_len: 4096 },
)];
const MB_PARAMS: &[ParamSpec] = &[ParamSpec::required(
    "mb",
    ParamKind::Int {
        min: 1,
        max: 1 << 20,
    },
)];
const SECS_PARAMS: &[ParamSpec] = &[ParamSpec::required(
    "secs",
    ParamKind::Int { min: 1, max: 3600 },
)];
const ARG_PARAMS: &[ParamSpec] = &[ParamSpec::repeated(
    "arg",
    ParamKind::Text { max_len: 4096 },
)];

/// Every test-only type.
pub fn all() -> Vec<Arc<dyn JobType>> {
    vec![
        Arc::new(TestType {
            id: WRITE_FILE_ID,
            params: PATH_PARAMS,
            needs: SandboxNeeds::default(),
            build: |ctx| {
                Ok(vec![
                    "write-file".into(),
                    "--path".into(),
                    ctx.params.text("path").unwrap_or("").into(),
                ])
            },
        }),
        Arc::new(TestType {
            id: MEMORY_HOG_ID,
            params: MB_PARAMS,
            needs: SandboxNeeds::default(),
            build: |ctx| {
                Ok(vec![
                    "alloc".into(),
                    "--mb".into(),
                    ctx.params.int("mb").unwrap_or(1).to_string().into(),
                ])
            },
        }),
        Arc::new(TestType {
            id: OVERRUN_ID,
            params: &[],
            needs: SandboxNeeds::default(),
            build: |_| Ok(vec!["overrun".into()]),
        }),
        Arc::new(TestType {
            id: STALL_ID,
            params: &[],
            needs: SandboxNeeds {
                stall_secs: Some(2),
                ..SandboxNeeds::default()
            },
            build: |_| Ok(vec!["overrun".into(), "--quiet".into()]),
        }),
        Arc::new(TestType {
            id: GRANDCHILD_ID,
            params: SECS_PARAMS,
            needs: SandboxNeeds {
                max_processes: 8,
                ..SandboxNeeds::default()
            },
            build: |ctx| {
                Ok(vec![
                    "spawn-tree".into(),
                    "--depth".into(),
                    "2".into(),
                    "--secs".into(),
                    ctx.params.int("secs").unwrap_or(60).to_string().into(),
                ])
            },
        }),
        Arc::new(TestType {
            id: ECHO_ARGS_ID,
            params: ARG_PARAMS,
            needs: SandboxNeeds::default(),
            build: |ctx| {
                let mut a: Vec<OsString> = vec![
                    "echo-args".into(),
                    "--out".into(),
                    ctx.folder.outputs().join(ECHO_OUTPUT).into(),
                    "--".into(),
                ];
                a.extend(ctx.params.all_text("arg").into_iter().map(OsString::from));
                Ok(a)
            },
        }),
        Arc::new(TestType {
            id: FILL_DISK_ID,
            params: MB_PARAMS,
            needs: SandboxNeeds::default(),
            build: |ctx| {
                Ok(vec![
                    "fill".into(),
                    "--mb".into(),
                    ctx.params.int("mb").unwrap_or(1).to_string().into(),
                    "--dir".into(),
                    ctx.folder.outputs().into(),
                ])
            },
        }),
    ]
}

type Build = fn(&InvocationContext<'_>) -> Result<Vec<OsString>, JobTypeError>;

struct TestType {
    id: &'static str,
    params: &'static [ParamSpec],
    needs: SandboxNeeds,
    build: Build,
}

impl JobType for TestType {
    fn id(&self) -> &'static str {
        self.id
    }
    fn name(&self) -> &'static str {
        "Sandbox test"
    }
    fn params(&self) -> &'static [ParamSpec] {
        self.params
    }
    fn requirements(&self, _params: &Params<'_>) -> Requirements {
        Requirements::default()
    }
    fn find_tool(&self, locations: &ToolLocations) -> ToolStatus {
        find_jobhost(locations)
    }
    fn invocation(&self, ctx: &InvocationContext<'_>) -> Result<Invocation, JobTypeError> {
        Ok(Invocation {
            args: (self.build)(ctx)?,
            env: Vec::new(),
        })
    }
    fn sandbox(&self) -> SandboxNeeds {
        self.needs.clone()
    }
    fn default_limits(&self) -> DefaultLimits {
        DefaultLimits {
            time: Duration::from_secs(120),
            memory_bytes: 256 << 20,
            disk_bytes: 256 << 20,
        }
    }
}
