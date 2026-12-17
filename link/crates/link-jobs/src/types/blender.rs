//! `blender.render`: a Blender frame-range render, the first real job type (D7
//! default; BUILD-PLAN M7, M8 split jobs; SPEC 5, 9.1 "the RTX 5080 is reported with
//! the CUDA back-end", 9.2 "the GPU back-end is Metal").
//!
//! Blender is found at its known install locations (or a path the owner sets),
//! and its version is checked (3.6 or later). Its arguments are built from typed
//! fields only: the `.blend` input, the frame range, the device (CUDA, Metal or
//! CPU) and the image format. Blender starts with factory settings and with
//! Python auto-run switched off (`--disable-autoexec`), so a `.blend` file cannot
//! run scripts on the worker. Present in every build; reported unavailable (and
//! offers declined with `missing_capability`) when Blender is not installed.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use link_proto::{GpuBackend, Param, ParamValue, Requirements};

use crate::jobtype::{
    DefaultLimits, FoundTool, Invocation, InvocationContext, JobType, JobTypeError, LineState,
    ParamError, ParamKind, ParamSpec, Params, SandboxNeeds, ToolLine, ToolLocations, ToolStatus,
    file_stamp, parse_version, run_for_version,
};

pub const ID: &str = "blender.render";
/// Oldest Blender accepted.
pub const MIN_VERSION: (u32, u32, u32) = (3, 6, 0);
/// Blender's last frame number.
pub const MAX_FRAME: i64 = 1_048_574;
/// Most frames in one job.
pub const MAX_FRAMES: i64 = 100_000;

pub const DEVICES: &[&str] = &["CUDA", "METAL", "CPU"];
pub const FORMATS: &[&str] = &["PNG", "OPEN_EXR", "JPEG", "TIFF"];

const PARAMS: &[ParamSpec] = &[
    ParamSpec::required("blend_file", ParamKind::InputPath),
    ParamSpec::required(
        "frame_start",
        ParamKind::Int {
            min: 0,
            max: MAX_FRAME,
        },
    ),
    ParamSpec::required(
        "frame_end",
        ParamKind::Int {
            min: 0,
            max: MAX_FRAME,
        },
    ),
    ParamSpec::optional("device", ParamKind::Choice(DEVICES)),
    ParamSpec::optional("format", ParamKind::Choice(FORMATS)),
];

/// The Blender render job type.
pub struct BlenderRender;

fn frames(p: &Params<'_>) -> (i64, i64) {
    (
        p.int("frame_start").unwrap_or(0),
        p.int("frame_end").unwrap_or(0),
    )
}

/// Where Blender is usually installed on this system.
pub fn known_locations(locations: &ToolLocations) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = &locations.blender {
        out.push(p.clone());
    }
    #[cfg(windows)]
    {
        let mut roots = Vec::new();
        for var in ["ProgramFiles", "ProgramW6432", "LOCALAPPDATA"] {
            if let Some(v) = std::env::var_os(var) {
                let base = PathBuf::from(v);
                let base = if var == "LOCALAPPDATA" {
                    base.join("Programs")
                } else {
                    base
                };
                roots.push(base.join("Blender Foundation"));
            }
        }
        for root in roots {
            if let Ok(rd) = std::fs::read_dir(&root) {
                let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
                dirs.sort();
                dirs.reverse();
                out.extend(dirs.into_iter().map(|d| d.join("blender.exe")));
            }
        }
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(v) = std::env::var_os(var) {
                out.push(
                    PathBuf::from(v)
                        .join("Steam")
                        .join("steamapps")
                        .join("common")
                        .join("Blender")
                        .join("blender.exe"),
                );
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        out.push(PathBuf::from(
            "/Applications/Blender.app/Contents/MacOS/Blender",
        ));
        if let Some(home) = std::env::var_os("HOME") {
            out.push(PathBuf::from(home).join("Applications/Blender.app/Contents/MacOS/Blender"));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        out.push(PathBuf::from("/usr/bin/blender"));
        out.push(PathBuf::from("/usr/local/bin/blender"));
    }
    out.dedup();
    out
}

/// Read "Blender 4.2.3 LTS" from `blender --version`.
pub fn version_from_output(out: &str) -> Option<(u32, u32, u32)> {
    out.lines()
        .find_map(|l| l.trim().strip_prefix("Blender ").and_then(parse_version))
}

fn check(path: &Path) -> Result<FoundTool, String> {
    let Some(out) = run_for_version(path, &["--version"], Duration::from_secs(60)) else {
        return Err("Blender is installed but did not start.".into());
    };
    let Some(v) = version_from_output(&out) else {
        return Err("Blender is installed but did not say which version it is.".into());
    };
    if v < MIN_VERSION {
        return Err(format!(
            "Blender {}.{} is installed; jobs need Blender {}.{} or later.",
            v.0, v.1, MIN_VERSION.0, MIN_VERSION.1
        ));
    }
    Ok(FoundTool {
        name: "blender".into(),
        version: format!("{}.{}.{}", v.0, v.1, v.2),
        path: path.to_path_buf(),
        blake3: None,
        stamp: file_stamp(path),
    })
}

impl JobType for BlenderRender {
    fn id(&self) -> &'static str {
        ID
    }
    fn name(&self) -> &'static str {
        "Blender render"
    }
    fn params(&self) -> &'static [ParamSpec] {
        PARAMS
    }
    fn validate(&self, p: &Params<'_>) -> Result<(), ParamError> {
        let (s, e) = frames(p);
        if s > e {
            return Err(ParamError::Invalid(
                "The first frame must not come after the last frame.".into(),
            ));
        }
        if e - s + 1 > MAX_FRAMES {
            return Err(ParamError::Invalid(format!(
                "One job can render at most {MAX_FRAMES} frames."
            )));
        }
        let f = p.input_path("blend_file").unwrap_or("");
        if !f.to_ascii_lowercase().ends_with(".blend") {
            return Err(ParamError::Invalid(
                "The scene file must be a .blend file.".into(),
            ));
        }
        Ok(())
    }
    fn requirements(&self, p: &Params<'_>) -> Requirements {
        let mut r = Requirements {
            cpu_cores: 2,
            ram_bytes: 4 << 30,
            tools: vec!["blender".into()],
            ..Default::default()
        };
        match p.choice("device").unwrap_or("CPU") {
            // SPEC 4.4: a CUDA job is never offered to a Mac, a Metal job never to Windows.
            "CUDA" => {
                r.gpu_backend = Some(GpuBackend::Cuda);
                r.vram_bytes = 2 << 30;
            }
            "METAL" => {
                r.gpu_backend = Some(GpuBackend::Metal);
                r.os = Some("macos".into());
                r.vram_bytes = 2 << 30;
            }
            _ => {}
        }
        r
    }
    fn find_tool(&self, locations: &ToolLocations) -> ToolStatus {
        let mut last_err = None;
        for p in known_locations(locations) {
            if !p.is_file() {
                continue;
            }
            match check(&p) {
                Ok(t) => return ToolStatus::Ready(t),
                Err(e) => last_err = Some(e),
            }
        }
        ToolStatus::Unavailable(
            last_err.unwrap_or_else(|| "Blender is not installed on this computer.".into()),
        )
    }
    fn invocation(&self, ctx: &InvocationContext<'_>) -> Result<Invocation, JobTypeError> {
        Ok(Invocation {
            args: build_args(ctx)?,
            env: blender_env(&ctx.folder.home()),
        })
    }
    fn sandbox(&self) -> SandboxNeeds {
        SandboxNeeds {
            max_processes: 8,
            ..SandboxNeeds::default()
        }
    }
    fn default_limits(&self) -> DefaultLimits {
        DefaultLimits {
            time: Duration::from_secs(12 * 3600),
            memory_bytes: 8 << 30,
            disk_bytes: 50 << 30,
        }
    }
    fn parse_line(&self, line: &str, p: &Params<'_>, state: &mut LineState) -> Option<ToolLine> {
        let (s, e) = frames(p);
        let total = (e - s + 1).max(1) as u64;
        let t = message_part(line);
        if t.contains("Found no Cycles device of the specified type") {
            let device = p.choice("device").unwrap_or("CPU");
            return Some(ToolLine::Fatal(format!(
                "Blender found no {device} graphics device on this computer, so the job was stopped instead of running on the processor."
            )));
        }
        if t.starts_with("Saved: ") {
            state.counter += 1;
            let done = state.counter.min(total);
            return Some(ToolLine::Progress {
                permille: (done * 1000 / total) as u16,
                note: format!("Rendered frame {done} of {total}"),
            });
        }
        if let Some(rest) = t.strip_prefix("Fra:") {
            let frame: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            let done = state.counter.min(total);
            return Some(ToolLine::Progress {
                permille: (done * 1000 / total) as u16,
                note: format!("Rendering frame {frame}"),
            });
        }
        None
    }
    fn failure_message(&self, exit_code: Option<i32>) -> String {
        match exit_code {
            Some(c) => {
                format!("Blender stopped with an error (exit code {c}). The log lines say why.")
            }
            None => "Blender stopped unexpectedly.".into(),
        }
    }
    /// Split into contiguous frame ranges, at most `max_parts`.
    fn split(&self, p: &Params<'_>, _inputs: &[String], max_parts: u32) -> Option<Vec<Vec<Param>>> {
        let (s, e) = frames(p);
        let total = e - s + 1;
        if total <= 0 || max_parts == 0 {
            return None;
        }
        let parts = i64::from(max_parts).min(total);
        let per = total / parts;
        let extra = total % parts;
        let mut out = Vec::new();
        let mut start = s;
        for i in 0..parts {
            let len = per + i64::from(i < extra);
            let end = start + len - 1;
            let mut params: Vec<Param> = p
                .raw()
                .iter()
                .filter(|x| x.name != "frame_start" && x.name != "frame_end")
                .cloned()
                .collect();
            params.push(Param {
                name: "frame_start".into(),
                value: ParamValue::Int(start),
            });
            params.push(Param {
                name: "frame_end".into(),
                value: ParamValue::Int(end),
            });
            out.push(params);
            start = end + 1;
        }
        Some(out)
    }
    /// Merge: every part's frames into one folder (frame names never clash).
    fn merge(&self, parts: &[PathBuf], into: &Path) -> Result<(), JobTypeError> {
        std::fs::create_dir_all(into).map_err(|e| {
            JobTypeError::Output(format!("The merged result folder could not be made ({e})."))
        })?;
        for part in parts {
            let rd = std::fs::read_dir(part)
                .map_err(|_| JobTypeError::Output("A part of the render has no result.".into()))?;
            for entry in rd.flatten() {
                let src = entry.path();
                let Ok(m) = std::fs::symlink_metadata(&src) else {
                    continue;
                };
                if !m.is_file() {
                    continue;
                }
                let dst = into.join(entry.file_name());
                if dst.exists() {
                    return Err(JobTypeError::Output(format!(
                        "Two parts of the render made the same frame \"{}\".",
                        entry.file_name().to_string_lossy()
                    )));
                }
                std::fs::copy(&src, &dst).map_err(|e| {
                    JobTypeError::Output(format!("A rendered frame could not be copied ({e})."))
                })?;
            }
        }
        Ok(())
    }
}

/// The message of a Blender output line. Blender 4.x prints "Saved: ..." as is;
/// Blender 5 prefixes a time and a category: "00:01.015  render  | Saved: ...".
fn message_part(line: &str) -> &str {
    let t = line.trim_start();
    if t.starts_with(|c: char| c.is_ascii_digit())
        && let Some((head, rest)) = t.split_once("| ")
        && head.split_whitespace().count() <= 2
    {
        return rest.trim_start();
    }
    t
}

fn build_args(ctx: &InvocationContext<'_>) -> Result<Vec<OsString>, JobTypeError> {
    let p = &ctx.params;
    let blend = ctx.input(p.input_path("blend_file").unwrap_or(""))?;
    let (s, e) = frames(p);
    let device = p.choice("device").unwrap_or("CPU");
    let format = p.choice("format").unwrap_or("PNG");
    let mut output = ctx.folder.outputs().into_os_string();
    output.push(std::path::MAIN_SEPARATOR_STR);
    output.push("frame_#######");
    Ok(vec![
        "--background".into(),
        "--factory-startup".into(),
        "--disable-autoexec".into(),
        "-noaudio".into(),
        blend.into(),
        "--render-output".into(),
        output,
        "--render-format".into(),
        format.into(),
        "--threads".into(),
        ctx.cpu_threads.max(1).to_string().into(),
        "--frame-start".into(),
        s.to_string().into(),
        "--frame-end".into(),
        e.to_string().into(),
        "--render-anim".into(),
        "--".into(),
        "--cycles-device".into(),
        device.into(),
    ])
}

fn blender_env(home: &Path) -> Vec<(String, OsString)> {
    let b = home.join("blender");
    vec![
        ("BLENDER_USER_RESOURCES".into(), b.clone().into()),
        ("BLENDER_USER_CONFIG".into(), b.join("config").into()),
        ("BLENDER_USER_SCRIPTS".into(), b.join("scripts").into()),
        ("BLENDER_USER_DATAFILES".into(), b.join("datafiles").into()),
        ("CUDA_CACHE_PATH".into(), home.join("cuda-cache").into()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::folder::JobFolder;
    use link_proto::JobId;

    fn p(name: &str, v: ParamValue) -> Param {
        Param {
            name: name.into(),
            value: v,
        }
    }

    fn params(device: &str) -> Vec<Param> {
        vec![
            p(
                "blend_file",
                ParamValue::InputPath("scene; rm -rf ~.blend".into()),
            ),
            p("frame_start", ParamValue::Int(1)),
            p("frame_end", ParamValue::Int(10)),
            p("device", ParamValue::Text(device.into())),
        ]
    }

    #[test]
    fn arguments_come_from_typed_fields_only() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.evani/tmp/link-jobs");
        std::fs::create_dir_all(&base).unwrap();
        let t = tempfile::Builder::new()
            .prefix("blender-")
            .tempdir_in(base)
            .unwrap();
        let folder = JobFolder::new(t.path(), JobId([9; 16]));
        folder.create().unwrap();
        std::fs::write(folder.inputs().join("scene; rm -rf ~.blend"), b"BLENDER").unwrap();
        let list = params("CUDA");
        let ps = Params::check(PARAMS, &list).unwrap();
        BlenderRender.validate(&ps).unwrap();
        let tool = FoundTool {
            name: "blender".into(),
            version: "4.2.0".into(),
            path: "blender".into(),
            blake3: None,
            stamp: None,
        };
        let ctx = InvocationContext {
            params: ps,
            tool: &tool,
            folder: &folder,
            cpu_threads: 6,
        };
        let inv = BlenderRender.invocation(&ctx).unwrap();
        let args: Vec<String> = inv
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            &args[..4],
            &[
                "--background",
                "--factory-startup",
                "--disable-autoexec",
                "-noaudio"
            ]
        );
        // The file name with shell characters is one argument, as it is.
        assert!(args[4].ends_with("scene; rm -rf ~.blend"));
        let dash = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(&args[dash + 1..], &["--cycles-device", "CUDA"]);
        assert!(args.contains(&"--threads".to_string()) && args.contains(&"6".to_string()));
        // Python auto-run off comes before the file is loaded.
        let y = args.iter().position(|a| a == "--disable-autoexec").unwrap();
        assert!(y < 4);
        assert!(
            inv.env
                .iter()
                .all(|(k, _)| k.starts_with("BLENDER_") || k == "CUDA_CACHE_PATH")
        );
    }

    #[test]
    fn requirements_follow_the_device() {
        let l = params("CUDA");
        let r = BlenderRender.requirements(&Params::check(PARAMS, &l).unwrap());
        assert_eq!(r.gpu_backend, Some(GpuBackend::Cuda));
        assert_eq!(r.os, None);
        let l = params("METAL");
        let r = BlenderRender.requirements(&Params::check(PARAMS, &l).unwrap());
        assert_eq!(r.gpu_backend, Some(GpuBackend::Metal));
        assert_eq!(r.os.as_deref(), Some("macos"));
        let l = params("CPU");
        let r = BlenderRender.requirements(&Params::check(PARAMS, &l).unwrap());
        assert_eq!(r.gpu_backend, None);
        assert_eq!(r.tools, vec!["blender".to_string()]);
    }

    #[test]
    fn bad_ranges_and_files_are_refused() {
        let mut l = params("CPU");
        l[1] = p("frame_start", ParamValue::Int(20));
        let e = BlenderRender
            .validate(&Params::check(PARAMS, &l).unwrap())
            .unwrap_err();
        assert!(e.to_string().contains("first frame"));
        let mut l = params("CPU");
        l[0] = p("blend_file", ParamValue::InputPath("x.py".into()));
        assert!(
            BlenderRender
                .validate(&Params::check(PARAMS, &l).unwrap())
                .is_err()
        );
        let mut l = params("CPU");
        l[3] = p("device", ParamValue::Text("OPENCL".into()));
        assert!(Params::check(PARAMS, &l).is_err());
    }

    #[test]
    fn frame_ranges_split_evenly_and_completely() {
        let l = params("CPU");
        let ps = Params::check(PARAMS, &l).unwrap();
        let parts = BlenderRender.split(&ps, &[], 3).unwrap();
        let ranges: Vec<(i64, i64)> = parts
            .iter()
            .map(|pp| {
                let v = Params::check(PARAMS, pp).unwrap();
                frames(&v)
            })
            .collect();
        assert_eq!(ranges, vec![(1, 4), (5, 7), (8, 10)]);
    }

    #[test]
    fn progress_is_read_from_saved_lines() {
        let l = params("CPU");
        let ps = Params::check(PARAMS, &l).unwrap();
        let mut st = LineState::default();
        let t = BlenderRender.parse_line("Saved: '/x/frame_0000001.png'", &ps, &mut st);
        assert_eq!(
            t,
            Some(ToolLine::Progress {
                permille: 100,
                note: "Rendered frame 1 of 10".into()
            })
        );
        assert!(matches!(
            BlenderRender.parse_line("Fra:2 Mem:10M | Rendering 3 / 64 samples", &ps, &mut st),
            Some(ToolLine::Progress { permille: 100, .. })
        ));
        assert_eq!(
            BlenderRender.parse_line("Read blend: x", &ps, &mut st),
            None
        );
        // Blender 5's format: a time and a category before the message.
        assert_eq!(
            BlenderRender.parse_line(
                "00:01.015  render           | Saved: '/x/frame_0000002.png'",
                &ps,
                &mut st
            ),
            Some(ToolLine::Progress {
                permille: 200,
                note: "Rendered frame 2 of 10".into()
            })
        );
        assert_eq!(
            BlenderRender.parse_line(
                "00:00.968  render           | Fra: 3 | Mem: 1M | Sample 0/1",
                &ps,
                &mut st
            ),
            Some(ToolLine::Progress {
                permille: 200,
                note: "Rendering frame 3".into()
            })
        );
        assert_eq!(
            BlenderRender.parse_line("00:00.953  render  | Engine: Cycles", &ps, &mut st),
            None
        );
        // A missing device stops the job instead of a quiet fall-back to the processor.
        let cuda = params("CUDA");
        let cp = Params::check(PARAMS, &cuda).unwrap();
        assert!(matches!(
            BlenderRender.parse_line("00:00.625  reports  | ERROR Found no Cycles device of the specified type", &cp, &mut st),
            Some(ToolLine::Fatal(m)) if m.contains("no CUDA graphics device")
        ));
    }

    #[test]
    fn version_is_read() {
        assert_eq!(
            version_from_output("Blender 4.2.3 LTS\n\tbuild date: x"),
            Some((4, 2, 3))
        );
        assert_eq!(version_from_output("nothing"), None);
    }
}
