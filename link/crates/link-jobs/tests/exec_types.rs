//! BUILD-PLAN M7 acceptance 7 [PC]: an unknown job type is declined with
//! `missing_capability`; parameters full of shell characters arrive in the child's
//! argument list unchanged (checked from inside the child by the job host's echo
//! behaviour). Also the built-in types (`selftest.hash`, `selftest.sleep`,
//! `selftest.gpu-info`, `blender.render`), parameter checks, and the runner behind
//! the dispatch side's `Executor` interface.
//!
//! Run: `cargo test -p link-jobs --features test-job-types --test exec_types`

mod exec_util;

use std::time::Duration;

use exec_util::*;
use link_jobs::jobtype::ToolStatus;
use link_jobs::runner::{RunEvent, RunOutcome, StartError};
use link_proto::{DeclineReason, JobOffer, JobSize, Requirements};

#[test]
fn unknown_job_type_is_declined_with_missing_capability() {
    let reg = registry();
    let e = reg
        .check_offer("evil.remote-shell", &[text("cmd", "rm -rf /")])
        .unwrap_err();
    assert_eq!(e.reason, DeclineReason::MissingCapability);
    assert!(e.message.ends_with('.'), "{}", e.message);

    let t = tmp("types-unknown-");
    let r = runner(t.path());
    let err = r
        .start(&start(job_id(), "evil.remote-shell", vec![]))
        .err()
        .expect("an unknown type must not start");
    assert_eq!(err.decline_reason(), Some(DeclineReason::MissingCapability));
    assert!(matches!(err, StartError::Refused(_)));
}

#[cfg(feature = "test-job-types")]
#[tokio::test(flavor = "multi_thread")]
async fn shell_characters_arrive_unchanged_in_the_childs_argument_list() {
    use link_jobs::types::testonly::{ECHO_ARGS_ID, ECHO_OUTPUT};
    let hostile: Vec<&str> = vec![
        ";",
        "|",
        "&",
        "`",
        "$(",
        ")",
        "\"",
        "'",
        "%",
        "^",
        "<",
        ">",
        "\n",
        "; | & ` $( ) \" ' % ^ < >",
        "a b  c",
        " leading and trailing ",
        "",
        "--",
        "--out",
        "line one\nline two\r\nline three",
        "tab\tseparated",
        "trailing backslash\\",
        "two trailing\\\\",
        "C:\\Program Files\\x\\",
        "a\\\"b",
        "\\\\server\\share",
        "%PATH% %USERPROFILE%",
        "!VAR! ^& calc.exe",
        "$HOME ${HOME} $(whoami) `whoami`",
        "&& del /q *.*",
        "| shutdown /s",
        "> nul 2>&1",
        "日本語 ünïcødé \u{202e}reversed\u{202c} 🚀",
        "\u{00a0}nbsp\u{3000}ideographic",
    ];
    let params = hostile.iter().map(|a| text("arg", a)).collect();
    let t = tmp("types-echo-");
    let r = runner(t.path());
    let job = job_id();
    let out = r.folder(job).outputs().join(ECHO_OUTPUT);
    let (o, _) = finish(
        r.start(&start(job, ECHO_ARGS_ID, params)).unwrap(),
        Duration::from_secs(30),
    )
    .await;
    assert!(matches!(o, RunOutcome::Succeeded(_)), "{o:?}");
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out).unwrap()).unwrap();
    let rest: Vec<String> = serde_json::from_value(v["rest"].clone()).unwrap();
    assert_eq!(rest, hostile, "the child received different arguments");
    let raw: Vec<String> = serde_json::from_value(v["raw"].clone()).unwrap();
    assert_eq!(raw[0], "echo-args");
    assert_eq!(raw.len(), 4 + hostile.len(), "nothing was split or joined");
}

#[cfg(not(feature = "test-job-types"))]
#[test]
fn the_job_host_refuses_test_behaviours_without_the_feature() {
    for cmd in [
        "write-file",
        "alloc",
        "overrun",
        "spawn-tree",
        "echo-args",
        "fill",
    ] {
        let out = std::process::Command::new(jobhost())
            .args([cmd, "--out", "x", "--", "a"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(64), "{cmd} was not refused");
        assert!(String::from_utf8_lossy(&out.stdout).contains("without test behaviours"));
    }
    assert!(registry().ids().iter().all(|id| !id.starts_with("test.")));
}

#[tokio::test(flavor = "multi_thread")]
async fn selftest_hash_returns_each_files_blake3() {
    let t = tmp("types-hash-");
    let r = runner(t.path());
    let job = job_id();
    let folder = r.prepare(job).unwrap();
    let big: Vec<u8> = (0..3_000_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::create_dir_all(folder.inputs().join("sub dir")).unwrap();
    std::fs::write(folder.inputs().join("big.bin"), &big).unwrap();
    std::fs::write(folder.inputs().join("sub dir").join("ünï; &.txt"), b"hello").unwrap();
    let (o, events) = finish(
        r.start(&start(job, "selftest.hash", vec![])).unwrap(),
        Duration::from_secs(60),
    )
    .await;
    let out = match o {
        RunOutcome::Succeeded(out) => out,
        other => panic!("{other:?} {:?}", logs(&events)),
    };
    assert_eq!(out.summary, "Hashed 2 files (3000005 bytes).");
    assert_eq!(out.files.len(), 1);
    assert_eq!(out.files[0].rel_path, "hashes.txt");
    let text = std::fs::read_to_string(&out.files[0].path).unwrap();
    let want = format!(
        "{}  big.bin\n{}  sub dir/ünï; &.txt\n",
        blake3::hash(&big).to_hex(),
        blake3::hash(b"hello").to_hex()
    );
    assert_eq!(text, want);
}

#[tokio::test(flavor = "multi_thread")]
async fn selftest_hash_of_named_files_only() {
    let t = tmp("types-hash-named-");
    let r = runner(t.path());
    let job = job_id();
    let folder = r.prepare(job).unwrap();
    std::fs::write(folder.inputs().join("a"), b"a").unwrap();
    std::fs::write(folder.inputs().join("b"), b"b").unwrap();
    let (o, _) = finish(
        r.start(&start(job, "selftest.hash", vec![input("file", "b")]))
            .unwrap(),
        Duration::from_secs(30),
    )
    .await;
    let RunOutcome::Succeeded(out) = o else {
        panic!("{o:?}")
    };
    let text = std::fs::read_to_string(&out.files[0].path).unwrap();
    assert_eq!(text, format!("{}  b\n", blake3::hash(b"b").to_hex()));
}

#[tokio::test(flavor = "multi_thread")]
async fn selftest_sleep_reports_progress_and_a_summary() {
    let t = tmp("types-sleep-");
    let r = runner(t.path());
    let (o, events) = finish(
        r.start(&start(job_id(), "selftest.sleep", vec![int("secs", 2)]))
            .unwrap(),
        Duration::from_secs(30),
    )
    .await;
    let RunOutcome::Succeeded(out) = o else {
        panic!("{o:?}")
    };
    assert_eq!(out.summary, "Waited 2 seconds.");
    let progress: Vec<u16> = events
        .iter()
        .filter_map(|e| match e {
            RunEvent::Progress { permille, .. } => Some(*permille),
            _ => None,
        })
        .collect();
    assert!(progress.len() >= 2, "{progress:?}");
    assert!(progress.windows(2).all(|w| w[0] <= w[1]), "{progress:?}");
    assert_eq!(progress.last(), Some(&1000));
    assert!(matches!(events.first(), Some(RunEvent::Started { .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn selftest_gpu_info_reports_what_the_backend_sees() {
    let t = tmp("types-gpu-");
    let r = runner(t.path());
    // With a graphics memory limit, so the NVML watch runs alongside (Windows).
    let mut s = start(job_id(), "selftest.gpu-info", vec![]);
    s.vram_limit_bytes = 1 << 30;
    let (o, _) = finish(r.start(&s).unwrap(), Duration::from_secs(60)).await;
    let RunOutcome::Succeeded(out) = o else {
        panic!("{o:?}")
    };
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out.files[0].path).unwrap()).unwrap();
    let backend = v["backend"].as_str().unwrap();
    assert!(["CUDA", "Metal", "none"].contains(&backend), "{v}");
    println!("gpu-info from inside the sandbox: {} / {v}", out.summary);
}

/// BUILD-PLAN M7 "GPU memory watched through the device's free memory" (NVML on
/// Windows; macOS counts graphics memory in the process footprint).
#[test]
fn graphics_memory_is_read_through_nvml_when_present() {
    use link_jobs::runner::gpu::{GpuCheck, GpuWatch, device_memory};
    assert!(GpuWatch::start(0).is_none(), "a zero limit means no watch");
    match device_memory() {
        Some(cards) => {
            assert!(!cards.is_empty());
            let mut w = GpuWatch::start(1 << 30).expect("NVML is here, so the watch starts");
            assert_eq!(w.check(), GpuCheck::Fine);
            for (name, used, total) in cards {
                println!("{name}: {} of {} MB in use", used >> 20, total >> 20);
            }
        }
        None => assert!(GpuWatch::start(1 << 30).is_none()),
    }
}

#[test]
fn blender_type_is_compiled_in_and_reported_plainly() {
    let reg = registry();
    assert!(reg.ids().contains(&"blender.render"));
    let params = vec![
        input("blend_file", "scene.blend"),
        int("frame_start", 1),
        int("frame_end", 2),
        text("device", "CUDA"),
    ];
    match reg.status("blender.render").unwrap() {
        ToolStatus::Unavailable(why) => {
            assert!(why.ends_with('.'), "{why}");
            assert!(
                !reg.available_job_types()
                    .contains(&"blender.render".to_string())
            );
            let e = reg.check_offer("blender.render", &params).unwrap_err();
            assert_eq!(e.reason, DeclineReason::MissingCapability);
            println!("Blender here: {why}");
        }
        ToolStatus::Ready(tool) => {
            assert_eq!(tool.name, "blender");
            let req = reg.check_offer("blender.render", &params).unwrap();
            assert_eq!(req.gpu_backend, Some(link_proto::GpuBackend::Cuda));
            println!("Blender here: {} at {}", tool.version, tool.path.display());
        }
    }
    // The requester can still describe a Blender job without Blender installed.
    let req = reg.offer_requirements("blender.render", &params).unwrap();
    assert_eq!(req.tools, vec!["blender".to_string()]);
}

#[test]
fn self_test_types_are_available_and_reported() {
    let reg = registry();
    reg.refresh_tools();
    let avail = reg.available_job_types();
    for id in ["selftest.hash", "selftest.sleep", "selftest.gpu-info"] {
        assert!(
            avail.contains(&id.to_string()),
            "{id} not available: {avail:?}"
        );
    }
    let tools = reg.tool_report();
    assert!(
        tools
            .iter()
            .any(|t| t.name == "evani-link-jobhost" && t.version == env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn bad_parameters_are_refused_before_anything_runs() {
    let reg = registry();
    for (params, want) in [
        (vec![int("secs", -1)], "between"),
        (vec![int("secs", 1), int("secs", 2)], "more than once"),
        (vec![int("secs", 1), text("shell", "bash")], "doesn't use"),
        (vec![text("secs", "1; rm -rf /")], "should be"),
        (vec![], "missing"),
    ] {
        let e = reg.check_offer("selftest.sleep", &params).unwrap_err();
        assert_eq!(e.reason, DeclineReason::Policy);
        assert!(
            e.message.contains(want),
            "{} should mention {want}",
            e.message
        );
    }
    let e = reg
        .check_offer("selftest.hash", &[input("file", "../../secrets.txt")])
        .unwrap_err();
    assert_eq!(e.reason, DeclineReason::Policy);
}

#[test]
fn a_missing_input_file_stops_the_start_with_a_plain_sentence() {
    let t = tmp("types-missing-");
    let r = runner(t.path());
    let err = r
        .start(&start(
            job_id(),
            "selftest.hash",
            vec![input("file", "never-sent.bin")],
        ))
        .err()
        .expect("must not start");
    assert!(matches!(err, StartError::Input(_)));
    assert_eq!(
        err.to_string(),
        "The input file \"never-sent.bin\" did not arrive."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_start_does_no_harm() {
    let t = tmp("types-repeat-");
    let r = runner(t.path());
    let s = start(job_id(), "selftest.sleep", vec![int("secs", 30)]);
    let j = r.start(&s).unwrap();
    let again = r.start(&s).err().expect("a second start must be refused");
    assert!(matches!(again, StartError::AlreadyRunning));
    assert_eq!(r.running(), vec![s.job]);
    j.control().cancel();
    let (o, _) = finish(j, Duration::from_secs(30)).await;
    assert!(matches!(o, RunOutcome::Cancelled { .. }));
    assert!(r.running().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_runner_works_behind_the_engines_executor_interface() {
    use link_jobs::engine::{ExecCommand, ExecEvent, ExecLimits, ExecOutcome, ExecSpec, Executor};
    use link_jobs::runner::adapter::RunnerExecutor;
    use std::sync::Arc;

    let t = tmp("types-executor-");
    let x = RunnerExecutor::new(Arc::new(runner(t.path())));
    let offer = |job_type: &str| JobOffer {
        job: job_id(),
        seq: 1,
        job_type: job_type.into(),
        title: "t".into(),
        requirements: Requirements::default(),
        size: JobSize::default(),
        expected_secs: 1,
        deadline_unix: None,
        credentials: vec![],
        direct_only: true,
        params: vec![int("secs", 1)],
    };
    assert!(x.check(&offer("selftest.sleep")).is_ok());
    assert!(x.check(&offer("no.such.type")).is_err());
    assert!(!x.resumable("selftest.sleep"));

    let job_dir = t.path().join("work").join("job1");
    for d in ["inputs", "work", "result"] {
        std::fs::create_dir_all(job_dir.join(d)).unwrap();
    }
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let spec = ExecSpec {
        job: job_id(),
        job_type: "selftest.sleep".into(),
        params: vec![int("secs", 60)],
        inputs: job_dir.join("inputs"),
        work: job_dir.join("work"),
        result: job_dir.join("result"),
        limits: ExecLimits {
            time_limit: Duration::from_secs(120),
            memory_bytes: 128 << 20,
            disk_bytes: 64 << 20,
            disk_from_setting: false,
            vram_bytes: 0,
            cpu_percent: 50,
        },
        resume: false,
        commands: cmd_rx,
    };
    let mut events = x.start(spec).await.unwrap();
    // Progress arrives, then cancel from the engine ends the job.
    match tokio::time::timeout(Duration::from_secs(20), events.recv()).await {
        Ok(Some(ExecEvent::Progress { .. })) => {}
        other => panic!("expected progress, got {other:?}"),
    }
    cmd_tx.send(ExecCommand::Cancel).unwrap();
    let outcome = loop {
        match tokio::time::timeout(Duration::from_secs(20), events.recv()).await {
            Ok(Some(ExecEvent::Finished(o))) => break o,
            Ok(Some(_)) => {}
            other => panic!("expected the end, got {other:?}"),
        }
    };
    assert_eq!(outcome, ExecOutcome::Cancelled);
    assert!(!job_dir.exists(), "cancel deletes the job's folder");
}

/// BUILD-PLAN 8.2 risk "Low-integrity sandbox breaks a job tool": the D7 type
/// renders real frames with Blender inside the sandbox (Low integrity, Job Object),
/// on the processor and, when an NVIDIA card is present, with CUDA. Skipped when
/// Blender is not installed. Slow (Blender starts twice per device).
#[ignore = "slow: test:full"]
#[tokio::test(flavor = "multi_thread")]
async fn blender_renders_frames_inside_the_sandbox() {
    let reg = registry();
    let tool = match reg.status("blender.render").unwrap() {
        ToolStatus::Ready(t) => t,
        ToolStatus::Unavailable(why) => {
            println!("skipped: {why}");
            return;
        }
    };
    let mut devices = vec!["CPU"];
    if link_jobs::runner::gpu::device_memory().is_some() {
        devices.push("CUDA");
    }
    let t = tmp("types-blender-");
    let r = runner(t.path());
    for device in devices {
        let job = job_id();
        let folder = r.prepare(job).unwrap();
        // Test fixture, made outside the sandbox: a tiny scene, Cycles, 1 sample.
        let blend = folder.inputs().join("scene.blend");
        let expr = format!(
            "import bpy\ns = bpy.context.scene\ns.render.engine = 'CYCLES'\ns.cycles.samples = 1\n\
             s.render.resolution_x = 64\ns.render.resolution_y = 64\ns.render.resolution_percentage = 100\n\
             bpy.ops.wm.save_as_mainfile(filepath=r'{}')\n",
            blend.display()
        );
        let made = std::process::Command::new(&tool.path)
            .args(["--background", "--factory-startup", "--python-expr", &expr])
            .output()
            .unwrap();
        assert!(
            blend.is_file(),
            "fixture not made: {}",
            String::from_utf8_lossy(&made.stdout)
        );
        let mut s = start(
            job,
            "blender.render",
            vec![
                input("blend_file", "scene.blend"),
                int("frame_start", 1),
                int("frame_end", 2),
                text("device", device),
            ],
        );
        s.time_limit_secs = 600;
        s.memory_limit_bytes = 8 << 30;
        s.disk_limit_bytes = 1 << 30;
        let t0 = std::time::Instant::now();
        let (o, events) = finish(r.start(&s).unwrap(), Duration::from_secs(900)).await;
        let out = match o {
            RunOutcome::Succeeded(out) => out,
            other => panic!("{device}: {other:?}\n{}", logs(&events).join("\n")),
        };
        let names: Vec<&str> = out.files.iter().map(|f| f.rel_path.as_str()).collect();
        assert_eq!(
            names,
            vec!["frame_0000001.png", "frame_0000002.png"],
            "{device}"
        );
        let progress: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                RunEvent::Progress { permille, note } => Some(format!("{permille} {note}")),
                _ => None,
            })
            .collect();
        assert!(
            progress.iter().any(|p| p.starts_with("1000 ")),
            "{device}: progress {progress:?}
log:
{}",
            logs(&events).join(
                "
"
            )
        );
        // Blender says "Found no Cycles device of the specified type" (and the job
        // type stops the job) when the device is missing; success means it was found.
        assert!(
            !logs(&events)
                .iter()
                .any(|l| l.contains("Found no Cycles device"))
        );
        println!(
            "Blender {} rendered 2 frames on {device} inside the sandbox in {:?}",
            tool.version,
            t0.elapsed()
        );
    }
}
