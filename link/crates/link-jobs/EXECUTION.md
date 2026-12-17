# link-jobs: the execution side (BUILD-PLAN M7)

What runs a job on the worker once the dispatch side has accepted it and the inputs
have arrived: job types (the allow-list), the job host, the runner and the sandbox.
The dispatch side (reports, conditions, checks, offers, state, journal, engine) is
described in `link/docs/milestones/M7.md`.

## Files

| File | What it is |
|---|---|
| `src/jobtype.rs` | `JobType` trait, typed parameter specs and checks (`ParamSpec`, `Params`), tool discovery (`FoundTool`, `ToolStatus`, `ToolLocations`), the `Registry` (allow-list + tool status, `check_offer`, `resolve`, capability-report helpers), `Refusal` (SPEC 4.4 reason + plain sentence). |
| `src/types/mod.rs` | `builtin()`: the allow-list compiled into the release; job-host discovery and version check. |
| `src/types/selftest.rs` | `selftest.hash`, `selftest.sleep`, `selftest.gpu-info` (run by the job host). `selftest.hash` is splittable (M8). |
| `src/types/blender.rs` | `blender.render` (D7 default): known install locations, version check (3.6+), arguments from typed fields, progress from Blender's lines, frame-range split and merge (M8). |
| `src/types/testonly.rs` | Feature `test-job-types` only: `test.write-file`, `test.memory-hog`, `test.overrun`, `test.stall`, `test.grandchild`, `test.echo-args`, `test.fill-disk`. |
| `src/bin/jobhost.rs` | `evani-link-jobhost`: typed sub-commands `version`, `hash`, `sleep`, `gpu-info`; test behaviours only with the feature (refused with exit 64 otherwise). |
| `src/runner/mod.rs` | `Runner`, `RunnerConfig`, `RunRequest`, `RunLimits`, `RunningJob`, `RunControl`, `RunEvent`, `RunOutcome`, the supervisor (limits, time accounting, events), `process_alive`. |
| `src/runner/folder.rs` | `JobFolder`: `in/ work/ out/ tmp/ home/`, Low-integrity labels, disk use, output collection (links refused), deletion with retries. |
| `src/runner/env.rs` | The cleaned environment (allow-list; `TEMP`, `TMP`, `APPDATA`, `LOCALAPPDATA`, `HOME`, `USERPROFILE`, `TMPDIR` into the job folder). |
| `src/runner/protocol.rs` | The job host's line protocol (`#evani progress|log|summary|pid|version`). |
| `src/runner/gpu.rs` | Graphics memory watch through NVML on Windows (device memory, baseline plus limit, free-memory reserve). |
| `src/runner/win.rs` | Windows sandbox: Job Object, restricted Low-integrity token, suspended start, handle list, completion port, command-line quoting. |
| `src/runner/unix.rs` | macOS sandbox (`sandbox-exec`, `setsid`, footprints via `proc_pid_rusage`); a plainer fallback on other Unix systems. |
| `src/runner/macos_profile.rs` | The fixed `sandbox-exec` profile; paths only as `-D` parameters. |
| `src/runner/adapter.rs` | `RunnerExecutor`: the runner behind the dispatch side's `engine::Executor`. |
| `tests/exec_sandbox.rs`, `tests/exec_types.rs`, `tests/exec_util/` | Integration tests (below). |

## How a job runs

1. The dispatch side calls `Registry::check_offer(job_type, params)` while checking an
   offer (unknown type or missing tool → `missing_capability`; parameters that break
   the type's rules → `policy`). Through the engine this is `RunnerExecutor::check`.
2. When the inputs are verified, `Runner::start(&JobStart)` (or `Runner::run(RunRequest)`,
   which the adapter uses with the engine's own folders) resolves the type and its
   tool (re-found if the file changed), checks the parameters, prepares the folder,
   lets the type build its argument list from typed fields, builds the cleaned
   environment and starts the tool in the sandbox.
3. A supervisor thread per job reads the tool's output (lines capped at 8 KiB, log
   lines rate-limited to 200 per second, the last 40 kept for `JobFailed.last_log`),
   checks the limits every 100 ms, and ends with exactly one `RunEvent::Finished`.

## Sandbox

**Windows** (`win.rs`): a Job Object with `KILL_ON_JOB_CLOSE`, `DIE_ON_UNHANDLED_EXCEPTION`,
a job-wide memory limit, an active-process limit, below-normal priority, a hard CPU
rate cap from the open-to-jobs share, UI restrictions (no clipboard, desktop, global
atoms, system parameters, display settings, logging off), no breakaway, and an I/O
completion port for its messages (memory limit, process limit, no process left).
The token is `CreateRestrictedToken(DISABLE_MAX_PRIVILEGE)` (Administrators disabled
if the agent was elevated) with `TokenIntegrityLevel` = S-1-16-4096 (Low). The
process starts with `CreateProcessAsUserW(CREATE_SUSPENDED | CREATE_NO_WINDOW |
CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT)` and an explicit
`PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (NUL in, two pipes out), is assigned to the Job
Object, then resumed. The writable folders (`work/ out/ tmp/ home/`) carry the
label `S:(ML;OICI;NW;;;LW)`; `in/` and everything else stay Medium, so the job can
read its inputs and write only its own folders. The command line is quoted for the
Microsoft C runtime rules; no shell is involved.

**macOS** (`unix.rs`, `macos_profile.rs`): `/usr/bin/sandbox-exec -p <fixed profile>
-D JOB_ROOT=… -D JOB_IN=… -D JOB_WORK=… -D JOB_OUT=… -D JOB_TMP=… -D JOB_HOME=… -D
TOOL_ROOT=… <tool> <args>`. Writes only in the four writable folders; no reads of
`/Users`, `/Volumes`, other programs' temporary folders or keychains except the job's
folders and the tool's bundle; programs only from the tool's bundle and the system;
no network; signals only within the sandbox. `setsid` gives the job its own session
and process group; cancel sends `SIGKILL` to the group and to every descendant found
with `proc_listchildpids`. Memory: the sum of `ri_phys_footprint` over the job's
processes (unified memory, so graphics memory counts), checked every tick against
memory + graphics memory limits.

**Both**: time limit counted only while the job may run (a gap between two ticks
longer than 5 s counts as 5 s, so sleep does not count; pause stops the count); an
optional stall limit; disk use of the job folder measured every second; graphics
memory through NVML (Windows); the main program's exit ends the job and anything it
left behind is killed; cancel kills the tree and deletes the folder; the result's
files are collected without following links (links, junctions and extra hard links
are refused).

| Over the limit | `FailReason` | Message |
|---|---|---|
| Memory | `insufficient_resources` | "The job used more memory than its limit of N MB and was stopped." |
| Disk (the job's own limit: inputs, expected result and declared space, plus 256 MB and 5% headroom) | `insufficient_resources` | "This job needed more working space than it was given (about N GB) and was stopped. The setting “Disk space for jobs” is not the cause." |
| Disk (the owner's "Disk space for jobs, at most" setting was smaller and set the limit) | `insufficient_resources` | "This computer's setting “Disk space for jobs, at most” (N GB) is too small for this job, so it was stopped. Raise the setting to run it here." |
| Graphics memory | `insufficient_resources` | "The job used more graphics memory than its limit of N MB and was stopped." |
| Time | `timeout` | "The job ran longer than its time limit of 2 seconds and was stopped." |
| Stall | `timeout` | "The job stopped making progress and was ended." |
| Processes | `sandbox` | "The job tried to run more than N programs at once and was stopped." |

## Acceptance checks owned here

All runs on this PC (Windows 11, RTX 4060 Ti, Blender 5.2.2 installed per user), 15
November 2026, while other build workers loaded the machine heavily.

**How they were run.** The dispatch side's `src/dispatch/actor.rs` did not compile at
the time (it keys a `BTreeMap` by `link_proto::Side`, which has no `Ord`), so the
execution side was built on its own: a throwaway crate in `.evani/tmp/ljx/` that
includes `src/jobtype.rs`, `src/runner/`, `src/types/`, `src/bin/jobhost.rs` and
`tests/exec_*.rs` by path, plus a copy of the engine's `Executor` types. Same
toolchain (1.99.1), same lints, same dependency versions (the workspace `Cargo.lock`).
Commands (in that folder, through `run-low.mjs`):

```
cargo +1.99.1 clippy --all-targets -- -D warnings                         pass
cargo +1.99.1 clippy --features test-job-types --all-targets -- -D warnings  pass
cargo +1.99.1 test --features test-job-types -- --include-ignored         53 passed, 0 failed
cargo +1.99.1 test                                                        46 passed, 1 ignored (slow), 0 failed
mac-typecheck (same compiler setup as link/scripts/mac-typecheck.ps1):
  clippy --target aarch64-apple-darwin --target x86_64-apple-darwin, with and
  without test-job-types, -D warnings                                      pass
```

Once the dispatch side compiles, the real commands are
`cargo test -p link-jobs --features test-job-types -- --include-ignored` and
`scripts/mac-typecheck.ps1 -Package link-jobs`.

| Check (BUILD-PLAN M7) | Test | Result |
|---|---|---|
| 6a. A job that writes outside its folder is denied | `exec_sandbox::sandbox_denies_writing_outside_the_job_folder` | Writing to a folder beside the job folder: "Access is denied" inside the job, exit 3, no file created. Writing into its own `in/`: denied too. Control: writing into its `work/` succeeds. |
| 6b. Over its memory limit → `insufficient_resources` | `exec_sandbox::sandbox_stops_a_job_over_its_memory_limit_with_insufficient_resources` | Limit 64 MB; the job's allocation failed after 48 MB (Job Object limit); the Job Object's memory-limit message arrived (seen 0.53 s after start in a probe) and the job ended `insufficient_resources`: "The job used more memory than its limit of 64 MB and was stopped." |
| 6c. Overruns its time → `timeout` | `exec_sandbox::sandbox_stops_a_job_over_its_time_limit_with_timeout` | Limit 2 s: stopped 2.06 s after its start in an isolated probe; 1.9 to 13 s measured from before `start` in parallel runs on the loaded PC (start-up of a freshly built program included). "The job ran longer than its time limit of 2 seconds and was stopped." |
| 6d. Child starts a grandchild; cancel leaves no process alive (by PID) | `exec_sandbox::cancel_leaves_no_process_of_a_job_tree_alive` | Root, child and grandchild reported their PIDs (e.g. 51340, 54392, 42488); all three were alive and in the runner's own process list; after cancel `process_alive` is false for each and the job folder is gone. |
| 7a. Unknown job type → `missing_capability` | `exec_types::unknown_job_type_is_declined_with_missing_capability`, `jobtype::tests::unknown_type_is_missing_capability`, executor check in `exec_types::the_runner_works_behind_the_engines_executor_interface` | `Registry::check_offer` and `Runner::start` both refuse with `missing_capability` and a sentence. |
| 7b. Shell characters arrive unchanged in the child's argument list | `exec_types::shell_characters_arrive_unchanged_in_the_childs_argument_list`; `runner::win::tests::hostile_arguments_round_trip_through_the_command_line`, `any_text_round_trips` (proptest against `CommandLineToArgvW`) | 34 arguments (`; \| & \` $( ) " ' % ^ < >`, newline, CR LF, tab, spaces, empty, `--`, trailing backslashes, `%PATH%`, `!VAR!`, `$(whoami)`, `&& del`, `\| shutdown`, `> nul 2>&1`, Japanese, accents, bidi marks, emoji, no-break spaces) read back from inside the job host exactly; nothing split or joined (raw count 4 + 34). |
| 9. Mac type-check of `link-jobs` | scratch crate, see above | Pass for both Apple targets, with and without the test feature (execution side). The whole package waits for the dispatch side's fix. |

Further evidence:

| What | Test | Result |
|---|---|---|
| Disk use watched | `exec_sandbox::disk_use_over_the_limit_is_stopped_with_insufficient_resources` | Limit 8 MB, job writes 64 MB: `insufficient_resources`, "…more working space than it was given (about 8 MB)…". `disk_stop_names_the_setting_when_the_setting_set_the_limit` checks the setting's wording; `inputs_exactly_at_the_old_limit_plus_a_result_finish` the headroom. |
| Stall | `exec_sandbox::a_job_that_stops_printing_is_ended_as_stalled` | Silent for 2 s of run time: `timeout`, "The job stopped making progress and was ended." |
| Paused time does not count | `exec_sandbox::paused_time_does_not_count_against_the_time_limit`; `runner::tests::paused_time_and_sleep_gaps_do_not_count` | Limit 6 s, paused 7 s: 91 ms counted during the pause, not ended while paused, timed out after 18.7 s of wall time. Unit test: an hour-long gap between ticks (sleep) counts 5 s at most. |
| Cancel while paused | `exec_sandbox::a_paused_job_can_be_cancelled` | Ends, process gone, folder deleted. |
| GPU memory watch | `exec_types::graphics_memory_is_read_through_nvml_when_present`, gpu-info run with a 1 GB graphics limit | NVML reads the RTX 4060 Ti (1562 of 7949 MB in use); the watch starts and reports fine. |
| `selftest.gpu-info` inside the sandbox | `exec_types::selftest_gpu_info_reports_what_the_backend_sees` | `{"backend":"CUDA","cuda":"13.5","driver":"621.24","devices":[{"name":"NVIDIA GeForce RTX 4060 Ti","vram_bytes":8585740288,…}]}` from a Low integrity process. |
| `selftest.hash` | `exec_types::selftest_hash_returns_each_files_blake3`, `selftest_hash_of_named_files_only` | Digests equal `blake3::hash` of each input (3 MB file and a file named `sub dir/ünï; &.txt`). |
| `selftest.sleep` | `exec_types::selftest_sleep_reports_progress_and_a_summary` | Progress rises to 1000, summary "Waited 2 seconds." |
| D7 Blender type, sandboxed | `exec_types::blender_renders_frames_inside_the_sandbox` (slow, ignored in quick runs) | Blender 5.2.2 found at `%LOCALAPPDATA%\Programs\Blender Foundation\…`, version checked; 2 frames rendered inside the Low integrity sandbox on CPU (1.7 s) and on CUDA (1.9 s), progress read from Blender 5's lines. A missing device ("Found no Cycles device of the specified type") stops the job instead of rendering on the processor. |
| Blender arguments from typed fields | `types::blender::tests::*` | `--background --factory-startup --disable-autoexec -noaudio <file> … -- --cycles-device CUDA`; a file named `scene; rm -rf ~.blend` stays one argument; requirements CUDA → `GpuBackend::Cuda`, METAL → Metal + macOS. |
| Engine interface | `exec_types::the_runner_works_behind_the_engines_executor_interface` | `RunnerExecutor`: offer check, start in the engine's `inputs/ work/ result/`, progress forwarded, `ExecCommand::Cancel` → `ExecOutcome::Cancelled`, job folder deleted. |
| Release allow-list | `types::tests::release_types_are_exactly_the_built_in_ones`, `exec_types::the_job_host_refuses_test_behaviours_without_the_feature` | Without the feature: exactly `blender.render`, `selftest.gpu-info`, `selftest.hash`, `selftest.sleep`; the job host refuses every test behaviour with exit 64. |
| Clean environment | `runner::env::tests::*` | Tokens, API keys, user name and user paths never reach the job; `TEMP`, `APPDATA`, `LOCALAPPDATA`, `HOME` point into the job folder. |
| Links in results | `runner::folder::tests::a_junction_in_the_result_is_refused` | A junction in `out/` is refused at collection. |

**Found on the way.** Folders directly under `C:\` (such as this repository) grant users
"modify" only, and Windows needs more to set an integrity label, so the runner first
gives the folder's owner full control of each writable job folder, then labels it.
The real jobs folder (`%LOCALAPPDATA%\Evani.Link\…`) needs no such step but gets it too.

## Left for others

- **Lead integration**: see the integration notes in the structured result (agent wiring,
  `test:quick` running `cargo test -p link-jobs --features test-job-types`).
- **[Omen]** (M7 check 10): `blender.render` with `device = CUDA` on the RTX 5080, sandboxed
  (Low integrity + Job Object). If Blender or CUDA fails under Low integrity, try
  `SandboxNeeds { minimal_privileges: false }` for the type first (BUILD-PLAN 8.2).
- **[Mac]** (M7 check 11, T2): the `sandbox-exec` profile, `setsid` cancel, footprint memory
  watch, `gpu-info` through Metal, and Blender with `METAL` have only been type-checked.
  If Metal fails inside the profile, allow reads of the per-user cache folder
  (`/private/var/folders/...`) for that type.
- Windows has no network block for jobs in 1.0 (AppContainer is evaluated after 1.0,
  BUILD-PLAN M7); macOS denies network.
