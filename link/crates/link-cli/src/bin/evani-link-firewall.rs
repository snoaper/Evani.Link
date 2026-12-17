//! `evani-link-firewall`: adds or removes Evani.Link's Windows firewall rules
//! (BUILD-PLAN M12a "Firewall in one step"). The installer starts it with
//! administrator rights (one Windows Yes); the window's "Fix firewall" starts it
//! again. The rules' shape lives in `link_core::firewall` so the agent's check
//! and this helper always agree.
//!
//! ```text
//! evani-link-firewall add    [--agent <path>] [--public] [--public-local] [--local-subnet | --any-address] [--dry-run]
//! evani-link-firewall remove [--agent <path>] [--dry-run]
//! evani-link-firewall show   [--agent <path>]
//! ```
//!
//! `--agent` defaults to `evani-link-agent.exe` next to this program. `--dry-run`
//! prints exactly the command it would run and changes nothing; `add` prints
//! "Nothing to do" when the rule for this agent is already there, and never adds
//! a second one. `--local-subnet` and `--any-address` replace the main rule with that
//! remote scope (the firewall-scope test of M12a check 9; "any address" is the
//! shipped one). Exit code 0 on success, 1 on failure, 2 for a wrong command.
//!
//! `--public-local` adds a second rule for networks Windows calls Public: the Public
//! profile only, and only the local subnet may reach the program (never "any
//! address"). It runs only when the owner clicks Fix firewall because the check said
//! "blocked on this network"; plain `add` never widens anything to Public by itself.
//! `remove` takes both rules away. `show` prints the check's plain sentence and the
//! network profiles behind it.

use std::path::PathBuf;

#[cfg(windows)]
use link_core::firewall;
use link_core::firewall::RULE_INBOUND_UDP;
#[cfg(windows)]
use link_core::firewall::RULE_PUBLIC_LOCAL;

fn usage() -> ! {
    eprintln!(
        "Usage: evani-link-firewall add|remove|show [--agent <path>] [--public] [--public-local] [--local-subnet | --any-address] [--dry-run]"
    );
    std::process::exit(2)
}

struct Args {
    what: String,
    agent: PathBuf,
    public: bool,
    /// Add the Public-network rule limited to the local subnet.
    public_local: bool,
    dry_run: bool,
    /// `Some(true)`: local subnet only; `Some(false)`: any address. Both replace.
    scope: Option<bool>,
}

fn parse() -> Args {
    let mut it = std::env::args().skip(1);
    let what = it.next().unwrap_or_else(|| usage());
    let mut agent = None;
    let (mut public, mut public_local, mut dry_run, mut scope) = (false, false, false, None);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--agent" => agent = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--public" => public = true,
            "--public-local" => public_local = true,
            "--dry-run" => dry_run = true,
            "--local-subnet" => scope = Some(true),
            "--any-address" => scope = Some(false),
            _ => usage(),
        }
    }
    let agent = agent.unwrap_or_else(|| {
        std::env::current_exe()
            .map(|p| p.with_file_name("evani-link-agent.exe"))
            .unwrap_or_else(|_| PathBuf::from("evani-link-agent.exe"))
    });
    // The rule names the path exactly as Windows reports the running program.
    let agent = agent
        .to_string_lossy()
        .trim_matches('"')
        .trim_start_matches(r"\\?\")
        .into();
    Args {
        what,
        agent,
        public,
        public_local,
        dry_run,
        scope,
    }
}

#[cfg(windows)]
fn netsh(args: &[String]) -> Result<(i32, String), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let line = firewall::netsh_line(args);
    let raw = line.strip_prefix("netsh ").unwrap_or(&line);
    let out = std::process::Command::new("netsh")
        .raw_arg(raw)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't run netsh: {e}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok((out.status.code().unwrap_or(1), text))
}

#[cfg(windows)]
fn args_of(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

/// Whether Windows has a rule called `name` (exit code 0; no text to read).
#[cfg(windows)]
fn rule_exists(name: &str) -> Result<bool, String> {
    let name = format!("name={name}");
    let (code, _) = netsh(&args_of(&[
        "advfirewall",
        "firewall",
        "show",
        "rule",
        &name,
    ]))?;
    Ok(code == 0)
}

#[cfg(windows)]
fn delete_by_name(name: &str) -> Result<(), String> {
    let name = format!("name={name}");
    netsh(&args_of(&[
        "advfirewall",
        "firewall",
        "delete",
        "rule",
        &name,
        "dir=in",
    ]))
    .map(|_| ())
}

#[cfg(windows)]
fn main() {
    let a = parse();
    // The check the agent runs: asks PowerShell (netsh as the fallback), joins
    // wrapped lines and compares paths normalised, so it is never fooled by how
    // `netsh` lays the program path out.
    let report = firewall::check_report_for(&a.agent);
    let name = format!("name={RULE_INBOUND_UDP}");
    match a.what.as_str() {
        "show" => {
            match report.status.line() {
                Some(line) => println!("{line}"),
                None => println!("Firewall: not checked ({}).", why(&report)),
            }
            println!(
                "Network profile(s) now: {}. Profile(s) the rules for {} cover: {}.",
                report.active.words(),
                a.agent.display(),
                report.covered.words()
            );
        }
        "add" if a.public_local => {
            let add = firewall::add_public_local_rule_args(&a.agent);
            // Already covered on a Public network: nothing to add.
            if report.covered.contains(firewall::Profile::Public)
                && matches!(
                    report.status,
                    firewall::Status::Ready | firewall::Status::AllowedByHand
                )
            {
                println!(
                    "Nothing to do: Evani.Link is already allowed on Public networks for {}.",
                    a.agent.display()
                );
                return;
            }
            let replace = rule_exists(RULE_PUBLIC_LOCAL).unwrap_or(false);
            if a.dry_run {
                if replace {
                    println!("Would first remove the Public rule that is there:");
                    println!(
                        "  {}",
                        firewall::netsh_line(&firewall::delete_public_local_rule_args(&a.agent))
                    );
                }
                println!("Would add this one rule (Public networks only, local subnet only):");
                println!("  {}", firewall::netsh_line(&add));
                println!("(Dry run: nothing was changed.)");
                return;
            }
            if replace && let Err(e) = delete_by_name(RULE_PUBLIC_LOCAL) {
                fail(&e);
            }
            match netsh(&add) {
                Ok((0, _)) => println!(
                    "Added the rule \"{RULE_PUBLIC_LOCAL}\" for {}: Public networks, computers on your local network only.",
                    a.agent.display()
                ),
                Ok((_, text)) => fail(&format!("Windows didn't add the rule: {}", text.trim())),
                Err(e) => fail(&e),
            }
        }
        "add" => {
            let add = firewall::add_rule_args_scoped(&a.agent, a.public, a.scope == Some(true));
            // A rule that names this program is there when the check found one, for
            // whatever profiles (the profile question is `--public-local`'s).
            let names_program = matches!(
                report.status,
                firewall::Status::Ready
                    | firewall::Status::AllowedByHand
                    | firewall::Status::BlockedOnNetwork { .. }
            );
            if a.scope.is_none() && names_program {
                if let firewall::Status::BlockedOnNetwork { active, covered } = &report.status {
                    println!(
                        "The rule for {} is there, but your network is set to {} and the rule covers only {}. Run \"add --public-local\" (Fix firewall) to allow it on this network, local computers only.",
                        a.agent.display(),
                        active.words(),
                        covered.words()
                    );
                } else {
                    println!(
                        "Nothing to do: the rule for {} is already there.",
                        a.agent.display()
                    );
                }
                return;
            }
            // A rule of our name (another copy, or another scope) is replaced, never doubled.
            let have = rule_exists(RULE_INBOUND_UDP).unwrap_or(false);
            let replace = have
                .then(|| args_of(&["advfirewall", "firewall", "delete", "rule", &name, "dir=in"]));
            if a.dry_run {
                if let Some(r) = &replace {
                    println!("Would first remove the rule that is there:");
                    println!("  {}", firewall::netsh_line(r));
                }
                println!("Would add this one rule:");
                println!("  {}", firewall::netsh_line(&add));
                println!("(Dry run: nothing was changed.)");
                return;
            }
            if let Some(r) = &replace
                && let Err(e) = netsh(r)
            {
                fail(&e);
            }
            match netsh(&add) {
                Ok((0, _)) => println!(
                    "Added the rule \"{RULE_INBOUND_UDP}\" for {}.",
                    a.agent.display()
                ),
                Ok((_, text)) => fail(&format!("Windows didn't add the rule: {}", text.trim())),
                Err(e) => fail(&e),
            }
        }
        "remove" => {
            for (rule_name, del) in [
                (RULE_INBOUND_UDP, firewall::delete_rule_args(&a.agent)),
                (
                    RULE_PUBLIC_LOCAL,
                    firewall::delete_public_local_rule_args(&a.agent),
                ),
            ] {
                if a.dry_run {
                    println!("Would remove this rule, if it is there:");
                    println!("  {}", firewall::netsh_line(&del));
                    continue;
                }
                match netsh(&del) {
                    Ok((0, _)) => println!("Removed the rule \"{rule_name}\"."),
                    // netsh says "No rules match" with exit code 1: nothing to remove.
                    Ok((_, text)) if text.to_lowercase().contains("no rules match") => {
                        println!("Nothing to do: there was no rule \"{rule_name}\" to remove.")
                    }
                    Ok((_, text)) => fail(&format!(
                        "Windows didn't remove the rule: {}. It's harmless; you can remove \"{rule_name}\" in Windows Defender Firewall's advanced settings.",
                        text.trim()
                    )),
                    Err(e) => fail(&e),
                }
            }
            if a.dry_run {
                println!("(Dry run: nothing was changed.)");
            }
        }
        _ => usage(),
    }
}

#[cfg(windows)]
fn why(r: &firewall::Report) -> String {
    match &r.status {
        firewall::Status::NotChecked(w) => w.clone(),
        _ => String::new(),
    }
}

#[cfg(windows)]
fn fail(sentence: &str) -> ! {
    eprintln!("{sentence}");
    std::process::exit(1)
}

#[cfg(not(windows))]
fn main() {
    let a = parse();
    if a.what == "add" || a.what == "remove" || a.what == "show" {
        println!(
            "Nothing to do on this system: it asks by itself when Evani.Link first needs the network (agent: {}, rule \"{RULE_INBOUND_UDP}\" is for Windows; public: {}, public-local: {}, scope: {:?}, dry run: {}).",
            a.agent.display(),
            a.public,
            a.public_local,
            a.scope,
            a.dry_run
        );
    } else {
        usage();
    }
}
