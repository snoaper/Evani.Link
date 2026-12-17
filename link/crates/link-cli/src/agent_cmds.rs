//! The agent commands of `evani-link` (BUILD-PLAN M4 "CLI", M3 `agent ...`, M2
//! `stats connections`). They talk to the background agent through the local
//! control API (`link-api`); every error is the API's plain sentence.

use std::{
    io::{BufRead, Write},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

use link_api::{
    Client, ClientError, Event, JobParam, JoinRequest, LogQuery, NewJob, OpenRequest,
    PairingSession, PairingState, ParamValue, SettingsPatch,
};

/// The help for the agent commands.
pub const HELP: &str = "\
AGENT COMMANDS (talk to the Evani.Link agent running on this computer)
  evani-link status                     This computer: name, links, open to jobs, Premium.
  evani-link peers                      Your paired computers and how each is linked.
  evani-link remove <computer>          Unpair a computer (name, fingerprint or ID).
  evani-link remove --all               Remove all pairings (also the way out when the list
                                         of paired computers can't be read or trusted).
  evani-link pair [--yes]               Add my other computer: shows a code (and a ticket),
                                         then asks \"Pair with ...?\". --yes answers Yes.
  evani-link join <code> [--ticket T] [--yes]
                                         Join my other computer with its code. The ticket is
                                         only needed when the two are on different networks.
  evani-link open on|off                Open or close this computer to jobs from your others.
  evani-link pause on|off               Pause Evani.Link, or carry on.
  evani-link jobs                       Jobs I sent, and jobs I run for my other computers.
  evani-link send-job <type> [--on <computer>] [--input <folder>] [--param name=value]...
                         [--title <text>] [--wait]
                                         Send a job, e.g. selftest.hash --input D:\\data --wait.
                                         Values: 12, 1.5, true, text, or int:/float:/bool:/
                                         text:/path: in front to say the kind.
  evani-link cancel <job id>            Cancel a job (either side).
  evani-link retry <job id>             Send a declined, cancelled or failed job again.
  evani-link settings [--set key=value]...
                                         Show or change settings (direct_only, introductions,
                                         never_use_signalling, own_relay_url, retention_days,
                                         cache_cap_bytes, speed_limit_bytes_per_sec,
                                         keep_awake_for_jobs, ask_before_peer_update).
  evani-link stats [connections]        The connection log summed up: attempts, share direct,
                                         median time to a direct path.
  evani-link log [--since N]            The local record: links, jobs, updates.
  evani-link paste-from <computer> [--into <folder>]
  evani-link paste-from --newest [--into <folder>]
                                         Paste what another computer copied (Share keyboard and
                                         mouse, Premium): onto this clipboard, or saved into the
                                         folder. --newest takes the latest copy of any of them.
  evani-link quit                       Stop the agent cleanly.
  evani-link agent install|uninstall [--purge]|status|start|stop
                                         Start at sign-in on or off; start or stop it now.

  --config-dir <folder> before the command uses another settings folder (tests).
";

/// Runs one agent command. `args[0]` is the command.
pub fn main(config_dir: Option<PathBuf>, args: Vec<String>) -> ExitCode {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("Evani.Link couldn't start: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run(config_dir, args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Usage(m)) => {
            eprintln!("{m}");
            ExitCode::from(2)
        }
        Err(Failure::Plain(m)) => {
            eprintln!("{m}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug)]
enum Failure {
    Usage(String),
    Plain(String),
}

impl From<ClientError> for Failure {
    fn from(e: ClientError) -> Self {
        Failure::Plain(e.to_string())
    }
}

type R<T = ()> = Result<T, Failure>;

fn usage(m: impl Into<String>) -> Failure {
    Failure::Usage(m.into())
}

/// Takes `--name value` out of `args`.
fn take_opt(args: &mut Vec<String>, name: &str) -> R<Option<String>> {
    let Some(i) = args.iter().position(|a| a == name) else {
        return Ok(None);
    };
    if i + 1 >= args.len() {
        return Err(usage(format!("{name} needs a value.")));
    }
    let v = args.remove(i + 1);
    args.remove(i);
    Ok(Some(v))
}

/// Takes every `--name value` out of `args`.
fn take_all(args: &mut Vec<String>, name: &str) -> R<Vec<String>> {
    let mut out = Vec::new();
    while let Some(v) = take_opt(args, name)? {
        out.push(v);
    }
    Ok(out)
}

/// Takes a `--flag` out of `args`.
fn take_flag(args: &mut Vec<String>, name: &str) -> bool {
    match args.iter().position(|a| a == name) {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    }
}

fn no_more(args: &[String]) -> R {
    match args.first() {
        Some(a) => Err(usage(format!(
            "\"{a}\" isn't understood here. Run `evani-link help` to see the commands."
        ))),
        None => Ok(()),
    }
}

fn on_off(v: Option<&str>, what: &str) -> R<bool> {
    match v.map(str::to_ascii_lowercase).as_deref() {
        Some("on" | "yes" | "true") => Ok(true),
        Some("off" | "no" | "false") => Ok(false),
        _ => Err(usage(format!(
            "Say on or off, for example: evani-link {what} on"
        ))),
    }
}

/// A `--param name=value` value with its kind.
fn param(s: &str) -> R<JobParam> {
    let (name, raw) = s
        .split_once('=')
        .ok_or_else(|| usage(format!("--param needs name=value, not {s:?}.")))?;
    let value = if let Some(v) = raw.strip_prefix("int:") {
        ParamValue::Int(
            v.parse()
                .map_err(|_| usage(format!("{v:?} isn't a whole number.")))?,
        )
    } else if let Some(v) = raw.strip_prefix("float:") {
        ParamValue::Float(
            v.parse()
                .map_err(|_| usage(format!("{v:?} isn't a number.")))?,
        )
    } else if let Some(v) = raw.strip_prefix("bool:") {
        ParamValue::Bool(on_off(Some(v), "send-job ... --param")?)
    } else if let Some(v) = raw.strip_prefix("text:") {
        ParamValue::Text(v.into())
    } else if let Some(v) = raw.strip_prefix("path:") {
        ParamValue::InputPath(v.into())
    } else if let Ok(i) = raw.parse::<i64>() {
        ParamValue::Int(i)
    } else if let Ok(f) = raw.parse::<f64>() {
        ParamValue::Float(f)
    } else if raw == "true" || raw == "false" {
        ParamValue::Bool(raw == "true")
    } else {
        ParamValue::Text(raw.into())
    };
    Ok(JobParam {
        name: name.trim().into(),
        value,
    })
}

/// A settings patch from `key=value` pairs.
fn settings_patch(sets: &[String]) -> R<SettingsPatch> {
    let mut obj = serde_json::Map::new();
    for s in sets {
        let (k, v) = s
            .split_once('=')
            .ok_or_else(|| usage(format!("--set needs key=value, not {s:?}.")))?;
        let (k, v) = (k.trim(), v.trim());
        let value = match k {
            "introductions" => match v.to_ascii_lowercase().as_str() {
                "built_in" | "builtin" | "default" | "n0" => {
                    serde_json::json!({ "choice": "built_in" })
                }
                _ => {
                    let servers: Vec<&str> = v.split(',').map(str::trim).collect();
                    serde_json::json!({ "choice": "own", "servers": servers })
                }
            },
            "own_relay_url" => serde_json::Value::String(v.into()),
            "speed_limit_bytes_per_sec" if v == "off" || v == "none" => serde_json::json!(0),
            _ => {
                if let Ok(b) = on_off(Some(v), "settings --set") {
                    serde_json::Value::Bool(b)
                } else if let Ok(n) = v.parse::<u64>() {
                    serde_json::json!(n)
                } else {
                    serde_json::Value::String(v.into())
                }
            }
        };
        obj.insert(k.to_string(), value);
    }
    serde_json::from_value(serde_json::Value::Object(obj))
        .map_err(|e| usage(format!("That setting can't be changed that way: {e}")))
}

fn client(config_dir: Option<&std::path::Path>) -> R<Client> {
    Ok(Client::new(link_api::settings_dir(config_dir)?)?)
}

/// Finds a paired computer by name, fingerprint or ID.
async fn peer_id(c: &Client, who: &str) -> R<link_api::DeviceId> {
    let peers = c.peers().await?;
    let w = who.trim().to_lowercase();
    let found: Vec<_> = peers
        .iter()
        .filter(|p| {
            p.id.as_str() == w
                || p.name.to_lowercase() == w
                || p.fingerprint.to_lowercase().replace('-', "") == w.replace('-', "")
        })
        .collect();
    match found.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => Err(Failure::Plain(format!(
            "There is no paired computer called {who:?}. Run `evani-link peers` to see them."
        ))),
        _ => Err(Failure::Plain(format!(
            "More than one paired computer is called {who:?}. Use its fingerprint instead."
        ))),
    }
}

/// Asks the person a yes-or-no question on the terminal.
async fn ask_yes(question: String) -> bool {
    tokio::task::spawn_blocking(move || {
        print!("{question} [y/N] ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    })
    .await
    .unwrap_or(false)
}

/// Follows one pairing to its end, answering "Pair with ...?" on the way.
async fn follow_pairing(c: &Client, first: PairingSession, yes: bool) -> R {
    let mut events = c.events().await?;
    let id = first.id.clone();
    // The session may have moved on before the events stream opened.
    let mut current = c.pairing(&id).await?;
    let mut asked = false;
    let mut last_text = String::new();
    loop {
        if current.text != last_text {
            println!("{}", current.text);
            last_text = current.text.clone();
        }
        if current.state == PairingState::ConfirmNeeded && !asked {
            asked = true;
            let fp = current
                .peer
                .as_ref()
                .map(|p| format!(" (fingerprint {})", p.fingerprint))
                .unwrap_or_default();
            let q = current
                .question
                .clone()
                .unwrap_or_else(|| "Pair with your other computer?".into());
            let ok = yes || ask_yes(format!("{}{fp}", q.trim_end_matches('?')) + "?").await;
            if ok {
                current = c.pairing_confirm(&id).await?;
            } else {
                current = c.pairing_cancel(&id).await?;
            }
            continue;
        }
        if current.state.is_end() {
            return if current.state == PairingState::Paired {
                Ok(())
            } else {
                Err(Failure::Plain(String::new()))
            };
        }
        match events.next().await {
            Some(Ok(Event::Pairing { pairing })) if pairing.id == id => current = *pairing,
            Some(Ok(Event::Lagged { .. })) => current = c.pairing(&id).await?,
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(e.into()),
            None => current = c.pairing(&id).await?,
        }
    }
}

/// Follows one job until it ends, printing each change.
async fn follow_job(c: &Client, id: &link_api::JobId) -> R {
    let mut events = c.events().await?;
    let mut job = c.job(id).await?;
    let mut last = String::new();
    loop {
        let line = job.to_string();
        if line != last {
            println!("{line}");
            last = line;
        }
        if job.state.is_end() {
            return if job.state == link_api::JobState::Done {
                Ok(())
            } else {
                Err(Failure::Plain(String::new()))
            };
        }
        match events.next().await {
            Some(Ok(Event::Job { job: j })) if j.id == *id => job = *j,
            Some(Ok(Event::Lagged { .. })) | None => job = c.job(id).await?,
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(e.into()),
        }
    }
}

async fn run(config_dir: Option<PathBuf>, mut args: Vec<String>) -> R {
    let cmd = args.remove(0);
    let dir = config_dir.as_deref();
    match cmd.as_str() {
        "status" => {
            no_more(&args)?;
            println!("{}", client(dir)?.status().await?);
        }
        "peers" => {
            no_more(&args)?;
            let peers = client(dir)?.peers().await?;
            if peers.is_empty() {
                println!(
                    "No paired computers yet. Run `evani-link pair` here, then `evani-link join \
                     <code>` on your other computer."
                );
            }
            for p in peers {
                println!("{p}");
            }
        }
        "remove" if args.first().map(String::as_str) == Some("--all") => {
            no_more(&args[1..])?;
            let c = client(dir)?;
            println!("{}", c.remove_all_peers().await?.text);
        }
        "remove" => {
            let who = args
                .first()
                .cloned()
                .ok_or_else(|| usage("Say which computer: evani-link remove <name>"))?;
            no_more(&args[1..])?;
            let c = client(dir)?;
            let id = peer_id(&c, &who).await?;
            println!("{}", c.remove_peer(&id).await?.text);
        }
        "pair" => {
            let yes = take_flag(&mut args, "--yes");
            no_more(&args)?;
            let c = client(dir)?;
            let s = c.pairing_offer().await?;
            if let Some(code) = &s.code {
                println!("Code: {code}");
            }
            if let Some(t) = &s.ticket {
                println!("Ticket (only needed on another network): {t}");
            }
            follow_pairing(&c, s, yes).await?;
        }
        "join" => {
            let yes = take_flag(&mut args, "--yes");
            let ticket = take_opt(&mut args, "--ticket")?;
            if args.is_empty() {
                return Err(usage(
                    "Type the code shown on your other computer: evani-link join 4-amber-kite",
                ));
            }
            let code = args.remove(0);
            no_more(&args)?;
            let c = client(dir)?;
            let s = c.pairing_join(&JoinRequest { code, ticket }).await?;
            follow_pairing(&c, s, yes).await?;
        }
        "open" => {
            let on = on_off(args.first().map(String::as_str), "open")?;
            no_more(&args[1..])?;
            let s = client(dir)?
                .set_open(&OpenRequest {
                    open: on,
                    conditions: None,
                })
                .await?;
            println!("{}", s.text);
        }
        "pause" => {
            let on = on_off(args.first().map(String::as_str), "pause")?;
            no_more(&args[1..])?;
            let s = client(dir)?.set_paused(on).await?;
            println!("{}", s.text);
        }
        "jobs" => {
            no_more(&args)?;
            let l = client(dir)?.jobs().await?;
            println!("Jobs I sent:");
            if l.sent.is_empty() {
                println!("  none");
            }
            for j in &l.sent {
                println!("  {j}");
            }
            println!("Jobs I am running for my other computers:");
            if l.running_for_others.is_empty() {
                println!("  none");
            }
            for j in &l.running_for_others {
                println!("  {j}");
            }
        }
        "send-job" => {
            let on = take_opt(&mut args, "--on")?;
            let inputs = take_all(&mut args, "--input")?;
            let params = take_all(&mut args, "--param")?
                .iter()
                .map(|p| param(p))
                .collect::<R<Vec<_>>>()?;
            let title = take_opt(&mut args, "--title")?;
            let wait = take_flag(&mut args, "--wait");
            let direct_only = take_flag(&mut args, "--direct-only");
            if args.is_empty() {
                return Err(usage(
                    "Say which kind of job: evani-link send-job selftest.hash --input <folder>",
                ));
            }
            let job_type = args.remove(0);
            no_more(&args)?;
            let c = client(dir)?;
            let run_on = match on {
                Some(w) => Some(peer_id(&c, &w).await?),
                None => None,
            };
            let inputs = inputs
                .into_iter()
                .map(|i| {
                    std::fs::canonicalize(&i)
                        .map(|p| {
                            p.display()
                                .to_string()
                                .trim_start_matches(r"\\?\")
                                .to_string()
                        })
                        .map_err(|_| Failure::Plain(format!("The input {i} can't be found.")))
                })
                .collect::<R<Vec<_>>>()?;
            let job = c
                .send_job(&NewJob {
                    job_type,
                    title,
                    params,
                    inputs,
                    run_on,
                    direct_only,
                    time_limit_secs: None,
                    expected_secs: None,
                    expected_result_bytes: None,
                })
                .await?;
            println!("{job}");
            if wait {
                follow_job(&c, &job.id).await?;
            }
        }
        "cancel" | "retry" => {
            let id = args
                .first()
                .ok_or_else(|| usage(format!("Say which job: evani-link {cmd} <job id>")))?;
            let id = link_api::JobId::parse(id).map_err(|e| usage(e.message))?;
            no_more(&args[1..])?;
            let c = client(dir)?;
            let j = if cmd == "cancel" {
                c.cancel_job(&id).await?
            } else {
                c.retry_job(&id).await?
            };
            println!("{j}");
        }
        "settings" => {
            let sets = take_all(&mut args, "--set")?;
            no_more(&args)?;
            let c = client(dir)?;
            let s = if sets.is_empty() {
                c.settings().await?
            } else {
                c.update_settings(&settings_patch(&sets)?).await?
            };
            println!("{s}");
        }
        "stats" => {
            if !matches!(args.first().map(String::as_str), None | Some("connections")) {
                return Err(usage("evani-link stats connections"));
            }
            let s = client(dir)?.connection_stats().await?;
            println!("{}", s.text);
            if s.attempts > 0 {
                println!(
                    "  direct, same network: {}\n  direct, internet: {}\n  direct, this \
                     computer: {}\n  through your relay: {}\n  no direct path: {}\n  port \
                     mapping worked: {}\n  IPv6 available: {}\n  introductions server used: {}",
                    s.direct_same_network,
                    s.direct_internet,
                    s.direct_this_computer,
                    s.relayed_own,
                    s.no_direct_path,
                    s.port_mapping_worked,
                    s.ipv6_available,
                    s.introductions_used
                );
                for (why, n) in &s.no_direct_reasons {
                    println!("  no direct path because {}: {n}", why.replace('_', " "));
                }
            }
        }
        "log" => {
            let since = take_opt(&mut args, "--since")?
                .map(|s| {
                    s.parse::<u64>()
                        .map_err(|_| usage("--since needs a number."))
                })
                .transpose()?;
            no_more(&args)?;
            let page = client(dir)?.log(LogQuery { since, limit: None }).await?;
            for e in &page.entries {
                println!("{e}");
            }
            if page.entries.is_empty() {
                println!("Nothing recorded yet.");
            }
        }
        "quit" => {
            no_more(&args)?;
            println!("{}", client(dir)?.quit().await?.text);
        }
        "agent" => agent(dir, args)?,
        "paste-from" => {
            // From Explorer's right-click menu (`--window`): the console window
            // stays open on a problem until Enter, so the sentence can be read.
            let window = take_flag(&mut args, "--window");
            let r = paste_from(dir, args).await;
            if window {
                match &r {
                    Ok(()) => std::thread::sleep(Duration::from_secs(2)),
                    Err(Failure::Usage(m) | Failure::Plain(m)) => {
                        eprintln!("{m}");
                        eprintln!("\nPress Enter to close this window.");
                        let mut line = String::new();
                        let _ = std::io::stdin().lock().read_line(&mut line);
                        return Err(Failure::Plain(String::new()));
                    }
                }
            }
            r?;
        }
        other => {
            return Err(usage(format!(
                "\"{other}\" is not an Evani.Link command. Run `evani-link help` to see them."
            )));
        }
    }
    Ok(())
}

/// `evani-link paste-from <computer> | --newest [--into <folder>]`: another
/// computer's latest copy onto this clipboard, or saved into a folder.
async fn paste_from(dir: Option<&std::path::Path>, mut args: Vec<String>) -> R {
    let newest = take_flag(&mut args, "--newest");
    // Explorer passes a drive as "C:\" + quote, which arrives as `C:"`.
    let into = take_opt(&mut args, "--into")?.map(|d| {
        let d = d.trim_end_matches('"').to_string();
        if d.len() == 2 && d.ends_with(':') {
            format!("{d}\\")
        } else {
            d
        }
    });
    let who = if newest { None } else { args.first().cloned() };
    if !newest && who.is_none() {
        return Err(usage(
            "Say which computer: evani-link paste-from <computer> [--into <folder>], or --newest.",
        ));
    }
    no_more(if newest { &args[..] } else { &args[1..] })?;
    // Files can take a while to come over.
    let c = client(dir)?.with_timeout(Duration::from_secs(3600));
    let id = match who {
        Some(w) => peer_id(&c, &w).await?,
        None => {
            let clip = c.clipboard().await?;
            clip.peers
                .first()
                .map(|o| o.peer.id.clone())
                .ok_or_else(|| {
                    Failure::Plain(
                        "Nothing copied on your other computers has reached this one yet. Turn on \
                     \"Share what I copy\" there and allow this computer."
                            .into(),
                    )
                })?
        }
    };
    if into.is_some() {
        println!("Fetching…");
    }
    let r = c.paste_from(&id, into).await?;
    println!("{}", r.text);
    Ok(())
}

/// `evani-link agent install | uninstall [--purge] | status | start | stop` (M3).
fn agent(dir: Option<&std::path::Path>, mut args: Vec<String>) -> R {
    use link_agent::{
        AgentDirs,
        autostart::{self, AutostartEntry, UninstallOptions},
    };
    let sub = if args.is_empty() {
        "status".to_string()
    } else {
        args.remove(0)
    };
    let purge = take_flag(&mut args, "--purge");
    no_more(&args)?;
    let plain = |e: &dyn std::fmt::Display| Failure::Plain(e.to_string());
    let dirs = AgentDirs::resolve(dir).map_err(|e| plain(&e))?;
    let exe = autostart::default_agent_exe().map_err(|e| plain(&e))?;
    let mut entry = AutostartEntry::product(exe.clone());
    if dirs.custom {
        entry = entry.with_config_dir(&dirs.settings);
    }
    match sub.as_str() {
        "install" => println!("{}", autostart::install(&entry).map_err(|e| plain(&e))?),
        "uninstall" => {
            let r = autostart::uninstall(
                &entry,
                &dirs,
                UninstallOptions {
                    purge,
                    ..Default::default()
                },
            )
            .map_err(|e| plain(&e))?;
            // Another copy (Evani.App's) still uses these settings: keep its key too.
            if purge
                && r.other_copy.is_none()
                && let Err(e) = link_agent::product::forget_secrets(&dirs.settings)
            {
                eprintln!("The key store entry couldn't be removed: {e}");
            }
            println!("{r}");
        }
        "status" => println!(
            "{}",
            autostart::status(&entry, &dirs).map_err(|e| plain(&e))?
        ),
        "start" => {
            if matches!(
                autostart::run_state(&dirs),
                autostart::RunState::Running { .. }
            ) {
                println!("Evani.Link is already running.");
                if let Some(c) = autostart::other_copy_running(&dirs, &exe) {
                    println!("{}", c.plain_sentence());
                }
                return Ok(());
            }
            if !exe.is_file() {
                return Err(Failure::Plain(format!(
                    "The agent program isn't next to this one ({}).",
                    exe.display()
                )));
            }
            let mut cmd = std::process::Command::new(&exe);
            if dirs.custom {
                cmd.arg("--config-dir").arg(&dirs.settings);
            }
            cmd.stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                // DETACHED_PROCESS | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
                cmd.creation_flags(0x0000_0008 | 0x0800_0000 | 0x0000_0200);
            }
            let child = cmd
                .spawn()
                .map_err(|e| Failure::Plain(format!("The agent couldn't start: {e}")))?;
            // Wait (up to 15 s) for its API to answer.
            let end = std::time::Instant::now() + Duration::from_secs(15);
            while std::time::Instant::now() < end {
                if matches!(
                    autostart::run_state(&dirs),
                    autostart::RunState::Running { .. }
                ) {
                    println!("Evani.Link started (process {}).", child.id());
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            return Err(Failure::Plain(
                "The agent was started but doesn't answer yet. Look at its log file.".into(),
            ));
        }
        "stop" => {
            // Never stop somebody else's copy (Evani.App's) through this program.
            if let Some(c) = autostart::other_copy_running(&dirs, &exe) {
                return Err(Failure::Plain(format!(
                    "Nothing was stopped. {}",
                    c.plain_sentence()
                )));
            }
            let o =
                autostart::stop_and_wait(&dirs, Duration::from_secs(20)).map_err(|e| plain(&e))?;
            println!(
                "{}",
                match o {
                    autostart::StopOutcome::WasNotRunning => "Evani.Link wasn't running.",
                    autostart::StopOutcome::DidNotStop => {
                        "Evani.Link didn't stop within 20 seconds. Try again, or restart the computer."
                    }
                    _ => "Evani.Link stopped.",
                }
            );
        }
        other => {
            return Err(usage(format!(
                "\"agent {other}\" isn't a command. Use install, uninstall, status, start or stop."
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_keep_their_kinds_and_shell_characters() {
        assert_eq!(param("n=5").unwrap().value, ParamValue::Int(5));
        assert_eq!(param("x=1.5").unwrap().value, ParamValue::Float(1.5));
        assert_eq!(param("b=true").unwrap().value, ParamValue::Bool(true));
        assert_eq!(
            param("n=text:5").unwrap().value,
            ParamValue::Text("5".into())
        );
        assert_eq!(
            param("t=a; rm -rf / && echo $HOME | `x`").unwrap().value,
            ParamValue::Text("a; rm -rf / && echo $HOME | `x`".into())
        );
        assert_eq!(
            param("f=path:in/a.blend").unwrap().value,
            ParamValue::InputPath("in/a.blend".into())
        );
        assert!(param("novalue").is_err());
    }

    #[test]
    fn settings_from_key_value_pairs() {
        let p = settings_patch(&[
            "direct_only=off".into(),
            "retention_days=3".into(),
            "introductions=https://hints.example.org".into(),
            "speed_limit_bytes_per_sec=off".into(),
        ])
        .ok()
        .unwrap();
        assert_eq!(p.direct_only, Some(false));
        assert_eq!(p.retention_days, Some(3));
        assert_eq!(p.speed_limit_bytes_per_sec, Some(0));
        let i = p.introductions.unwrap();
        assert_eq!(i.choice, link_api::IntroductionsChoice::Own);
        assert_eq!(i.servers, vec!["https://hints.example.org".to_string()]);
        assert!(settings_patch(&["nonsense=1".into()]).is_err());
    }

    #[test]
    fn options_are_taken_out_of_the_arguments() {
        let mut a: Vec<String> = ["x", "--on", "Omen", "--wait", "y"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            take_opt(&mut a, "--on").ok().flatten().as_deref(),
            Some("Omen")
        );
        assert!(take_flag(&mut a, "--wait"));
        assert_eq!(a, vec!["x".to_string(), "y".to_string()]);
    }
}
