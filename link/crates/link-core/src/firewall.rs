//! Is this program allowed through the computer's firewall? (SPEC 9.1, 9.2)
//!
//! The agent only *checks*; it never changes firewall rules itself. The rule is
//! added once by the firewall helper `evani-link-firewall` (BUILD-PLAN M12a),
//! which the installer starts with administrator rights (one Windows Yes) and
//! the window's "Fix firewall" starts again. The helper's rule, built by
//! [`add_rule_args`], is the main one: inbound UDP for the agent's program path,
//! Private and Domain networks, any remote address, named for its role
//! ([`RULE_INBOUND_UDP`]). When the owner clicks Fix firewall on a network Windows
//! calls Public, the helper adds a second rule ([`add_public_local_rule_args`]):
//! Public only, local subnet only ([`RULE_PUBLIC_LOCAL`]). On macOS the system asks
//! by itself.
//!
//! On Windows the check asks PowerShell for the rules that name this program and
//! for the network profile Windows has the active network on (structured JSON,
//! no administrator rights, no window), and falls back to `netsh advfirewall
//! firewall show rule` when PowerShell can't run. A rule is only "ready" when it
//! also covers the active network's profile (Public, Private or Domain): Windows
//! marks a home network Public more often than people expect, and a rule for
//! Private and Domain only does nothing there ([`Status::BlockedOnNetwork`]). The
//! check also accepts the rule Windows itself makes when someone clicks Allow on
//! its own prompt (named after the program), and the connection test's old rule.
//! The pure part (parsing, joining `netsh`'s wrapped lines, comparing paths and
//! profiles) is in [`crate::firewall_rules`].

use std::path::Path;

pub use crate::firewall_rules::{Profile, ProfileSet, Report};

/// The one inbound rule, named for its role (BUILD-PLAN M12a, robustness 5).
pub const RULE_INBOUND_UDP: &str = "Evani.Link agent (incoming)";
/// The second rule, added only when the owner clicks Fix firewall on a network
/// Windows calls Public: the same program, the Public profile only, and only the
/// local subnet may reach it.
pub const RULE_PUBLIC_LOCAL: &str =
    "Evani.Link agent (incoming, Public network, local subnet only)";
/// The rule the connection test's setup helper made (accepted like a rule made by hand).
pub const SPIKE_RULE: &str = "Evani.Link inbound UDP";
/// The name Windows gives a rule made from its own "Allow access" prompt.
pub const PROMPT_RULE: &str = "evani-link";
/// The helper program, installed next to the agent.
pub const HELPER: &str = "evani-link-firewall";

/// `netsh` arguments that add the rule for `agent` (Private and Domain; with
/// `public`, Public networks too). Remote address: any, because direct paths
/// across the internet depend on hole punching and the peer's address isn't
/// known in advance.
pub fn add_rule_args(agent: &Path, public: bool) -> Vec<String> {
    add_rule_args_scoped(agent, public, false)
}

/// The same, with the remote address narrowed to the local subnet when
/// `local_only` (only for the firewall-scope test of BUILD-PLAN M12a check 9; the
/// shipped rule stays "any address").
pub fn add_rule_args_scoped(agent: &Path, public: bool, local_only: bool) -> Vec<String> {
    let profile = if public {
        "private,domain,public"
    } else {
        "private,domain"
    };
    vec![
        "advfirewall".into(),
        "firewall".into(),
        "add".into(),
        "rule".into(),
        format!("name={RULE_INBOUND_UDP}"),
        "dir=in".into(),
        "action=allow".into(),
        "protocol=UDP".into(),
        format!("program={}", agent.display()),
        format!("profile={profile}"),
        format!("remoteip={}", if local_only { "localsubnet" } else { "any" }),
        "enable=yes".into(),
        "description=Lets your other computers reach Evani.Link directly (incoming UDP for the agent only).".into(),
    ]
}

/// `netsh` arguments for the Public-network rule: the Public profile only, and
/// only the local subnet may reach the program (never "any address"). Run only
/// when the user clicked Fix firewall; it is a second rule next to
/// [`add_rule_args`]'s, so the first stays exactly as it was.
pub fn add_public_local_rule_args(agent: &Path) -> Vec<String> {
    vec![
        "advfirewall".into(),
        "firewall".into(),
        "add".into(),
        "rule".into(),
        format!("name={RULE_PUBLIC_LOCAL}"),
        "dir=in".into(),
        "action=allow".into(),
        "protocol=UDP".into(),
        format!("program={}", agent.display()),
        "profile=public".into(),
        "remoteip=localsubnet".into(),
        "enable=yes".into(),
        "description=Lets your other computers on the same local network reach Evani.Link when Windows calls this network Public (incoming UDP for the agent only, local subnet only).".into(),
    ]
}

/// `netsh` arguments that remove exactly that rule, by name and program path.
pub fn delete_rule_args(agent: &Path) -> Vec<String> {
    delete_named_rule_args(RULE_INBOUND_UDP, agent)
}

/// The same for the Public-network rule.
pub fn delete_public_local_rule_args(agent: &Path) -> Vec<String> {
    delete_named_rule_args(RULE_PUBLIC_LOCAL, agent)
}

fn delete_named_rule_args(name: &str, agent: &Path) -> Vec<String> {
    vec![
        "advfirewall".into(),
        "firewall".into(),
        "delete".into(),
        "rule".into(),
        format!("name={name}"),
        "dir=in".into(),
        format!("program={}", agent.display()),
    ]
}

/// One `netsh` argument list as a command line a person can read and run
/// (values with spaces in quotes, as `netsh` expects them).
pub fn netsh_line(args: &[String]) -> String {
    let mut out = String::from("netsh");
    for a in args {
        out.push(' ');
        match a.split_once('=') {
            Some((k, v)) if v.contains(' ') => out.push_str(&format!("{k}=\"{v}\"")),
            _ => out.push_str(a),
        }
    }
    out
}

/// What the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// The setup helper's rule allows this copy of the program.
    Ready,
    /// A rule from Windows' own prompt (or set by hand) names this copy.
    AllowedByHand,
    /// The setup helper's rule exists, but for another copy of the program.
    OtherCopy,
    /// A rule names this copy, but none covers the network Windows has the
    /// computer on now (for example a Private and Domain rule on a Public
    /// network): Windows drops every incoming packet there.
    BlockedOnNetwork {
        /// The profiles of the networks the computer is on now.
        active: ProfileSet,
        /// The profiles the rules for this program cover.
        covered: ProfileSet,
    },
    /// No rule for this program.
    Missing,
    /// Not checked (not Windows, or the check itself failed).
    NotChecked(String),
}

impl Status {
    pub fn tag(&self) -> &'static str {
        match self {
            Status::Ready => "ready",
            Status::AllowedByHand => "allowed_by_hand",
            Status::OtherCopy => "other_copy",
            Status::BlockedOnNetwork { .. } => "blocked_on_network",
            Status::Missing => "missing",
            Status::NotChecked(_) => "not_checked",
        }
    }

    /// One plain line for the window, or `None` when there is nothing to say.
    pub fn line(&self) -> Option<String> {
        let fix = "Choose Fix firewall in Evani.Link (one Yes click)";
        match self {
            Status::Ready => {
                Some("Firewall: Evani.Link is allowed through the Windows firewall.".into())
            }
            Status::AllowedByHand => Some(
                "Firewall: Evani.Link is allowed through the Windows firewall (allowed by hand)."
                    .into(),
            ),
            Status::OtherCopy => Some(format!(
                "Firewall: the Windows firewall allows a different copy of Evani.Link, not this one. {fix} so your other computers can reach this one."
            )),
            Status::BlockedOnNetwork { active, covered } => {
                Some(blocked_on_network_line(*active, *covered, fix))
            }
            Status::Missing => Some(format!(
                "Firewall: Evani.Link isn't set up in the Windows firewall on this computer yet, so your other computers may not reach it. {fix}."
            )),
            Status::NotChecked(_) => None,
        }
    }
}

/// The plain sentence for [`Status::BlockedOnNetwork`], for example "Firewall: your
/// network is set to Public, but Evani.Link's firewall rule covers only Private and
/// Domain, so Windows blocks your other computers from reaching this one on this
/// network. ..."
pub fn blocked_on_network_line(active: ProfileSet, covered: ProfileSet, fix: &str) -> String {
    let uncovered = active.minus(covered);
    let network = if active.members().len() > 1 {
        format!(
            "your networks are set to {} (not covered: {})",
            active.words(),
            uncovered.words()
        )
    } else {
        format!("your network is set to {}", active.words())
    };
    format!(
        "Firewall: {network}, but Evani.Link's firewall rule covers only {}, so Windows blocks your other computers from reaching this one on this network. {fix} to allow it on this network (only computers on your local network will be let in).",
        covered.words()
    )
}

/// Checks the firewall for the running program.
pub fn check() -> Status {
    check_report().status
}

/// [`check`] with the network profiles behind the answer (for the status and
/// diagnostics).
pub fn check_report() -> Report {
    match std::env::current_exe() {
        Ok(exe) => check_report_for(&exe),
        Err(e) => not_checked(format!("cannot tell where this program is: {e}")),
    }
}

fn not_checked(why: String) -> Report {
    Report {
        status: Status::NotChecked(why),
        active: ProfileSet::NONE,
        covered: ProfileSet::NONE,
    }
}

/// Checks the firewall for the program at `exe`.
pub fn check_for(exe: &Path) -> Status {
    check_report_for(exe).status
}

/// [`check_for`] with the network profiles behind the answer.
#[cfg(windows)]
pub fn check_report_for(exe: &Path) -> Report {
    let exe = exe.to_string_lossy().to_string();
    let exe = exe.strip_prefix(r"\\?\").unwrap_or(&exe).to_string();
    let (networks, rules) = match powershell_query(&exe) {
        Ok(found) => found,
        Err(ps_err) => match netsh_query() {
            Ok(found) => found,
            Err(e) => return not_checked(format!("{e} (PowerShell: {ps_err})")),
        },
    };
    let active = crate::firewall_rules::active_profiles(&networks);
    crate::firewall_rules::evaluate_report(&exe, active, &rules)
}

#[cfg(not(windows))]
pub fn check_report_for(_exe: &Path) -> Report {
    not_checked("only checked on Windows".into())
}

/// The profiles of the networks this computer is on now, `NONE` when they can't be
/// read. The firewall helper uses it to decide whether to add the Public rule.
#[cfg(windows)]
pub fn active_profiles_now() -> ProfileSet {
    match powershell_query("") {
        Ok((networks, _)) => crate::firewall_rules::active_profiles(&networks),
        Err(_) => netsh_query()
            .map(|(n, _)| crate::firewall_rules::active_profiles(&n))
            .unwrap_or(ProfileSet::NONE),
    }
}

/// The rule names the check always looks up (ours, Windows' own prompt's, the
/// connection test's), besides every rule that names the program.
#[cfg(windows)]
const KNOWN_RULE_NAMES: [&str; 4] = [RULE_INBOUND_UDP, RULE_PUBLIC_LOCAL, PROMPT_RULE, SPIKE_RULE];

#[cfg(windows)]
type Found = (
    Vec<crate::firewall_rules::Network>,
    Vec<crate::firewall_rules::Rule>,
);

/// Asks PowerShell for the active networks and the rules (JSON; see
/// [`crate::firewall_rules::parse_powershell`]). Takes several seconds, so the agent
/// runs it off its main loop.
#[cfg(windows)]
fn powershell_query(exe: &str) -> Result<Found, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        POWERSHELL_QUERY,
    ])
    .env("EVANI_LINK_FW_EXE", exe)
    .env("EVANI_LINK_FW_NAMES", KNOWN_RULE_NAMES.join("|"))
    .creation_flags(CREATE_NO_WINDOW)
    .stdin(std::process::Stdio::null());
    let (code, text) = run_with_timeout(cmd, std::time::Duration::from_secs(60))?;
    if code != 0 {
        return Err(format!("PowerShell ended with {code}"));
    }
    crate::firewall_rules::parse_powershell(&text)
}

/// The PowerShell the check runs. It only reads. `$env:EVANI_LINK_FW_EXE` is the
/// program, `$env:EVANI_LINK_FW_NAMES` the rule names (`|` between) to fetch as well.
/// Numbers, not words, so Windows' display language doesn't matter.
#[cfg(windows)]
const POWERSHELL_QUERY: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$exe = $env:EVANI_LINK_FW_EXE
$names = @($env:EVANI_LINK_FW_NAMES -split '\|')
$profiles = @(Get-NetConnectionProfile | ForEach-Object {
  [pscustomobject]@{ alias = [string]$_.InterfaceAlias; category = [int]$_.NetworkCategory; v4 = [int]$_.IPv4Connectivity; v6 = [int]$_.IPv6Connectivity } })
$found = @{}
foreach ($n in $names) {
  Get-NetFirewallRule -DisplayName $n -ErrorAction SilentlyContinue | ForEach-Object { $found[$_.Name] = $_ }
}
if ($exe) {
  Get-NetFirewallApplicationFilter -Program $exe -ErrorAction SilentlyContinue | ForEach-Object {
    $r = $_ | Get-NetFirewallRule -ErrorAction SilentlyContinue
    if ($r) { $found[$r.Name] = $r }
  }
}
$rules = @($found.Values | ForEach-Object {
  $app = $_ | Get-NetFirewallApplicationFilter
  $port = $_ | Get-NetFirewallPortFilter
  $addr = $_ | Get-NetFirewallAddressFilter
  [pscustomobject]@{
    name = [string]$_.DisplayName; enabled = [int]$_.Enabled; direction = [int]$_.Direction; action = [int]$_.Action
    profile = [int]$_.Profile; program = [string]$app.Program; protocol = [string]$port.Protocol
    remote = @($addr.RemoteAddress | ForEach-Object { [string]$_ }) } })
[pscustomobject]@{ profiles = $profiles; rules = $rules } | ConvertTo-Json -Compress -Depth 5
"#;

/// The fallback when PowerShell can't run: `netsh`, one rule name at a time, plus
/// `show currentprofile` for the active profile (English only; when it can't be
/// read the profile counts as unknown and only the program is checked).
#[cfg(windows)]
fn netsh_query() -> Result<Found, String> {
    let mut rules = Vec::new();
    for name in KNOWN_RULE_NAMES {
        if let Some(text) = netsh_rule(name)? {
            rules.extend(crate::firewall_rules::parse_netsh_rules(&text));
        }
    }
    let active = netsh_output(&["advfirewall", "show", "currentprofile"], None)
        .map(|(_, t)| crate::firewall_rules::parse_netsh_current_profiles(&t))
        .unwrap_or(ProfileSet::NONE);
    // One pseudo-network per active profile: the evaluation needs only the profiles.
    let networks = active
        .members()
        .into_iter()
        .map(|profile| crate::firewall_rules::Network {
            alias: String::new(),
            profile,
            connected: true,
        })
        .collect();
    Ok((networks, rules))
}

/// The rule called `name` as `netsh` shows it, `None` if there is no such rule.
/// `netsh` exits with 1 and "No rules match" when there is none.
#[cfg(windows)]
fn netsh_rule(name: &str) -> Result<Option<String>, String> {
    let (code, text) = netsh_output(
        &["advfirewall", "firewall", "show", "rule"],
        // Exactly name="..." as netsh expects it; the names hold no quotes.
        Some(&format!("name=\"{name}\" dir=in verbose")),
    )?;
    match code {
        0 => Ok(Some(text)),
        1 => Ok(None),
        other => Err(format!("netsh ended with {other}")),
    }
}

#[cfg(windows)]
fn netsh_output(args: &[&str], raw: Option<&str>) -> Result<(i32, String), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("netsh");
    cmd.args(args);
    if let Some(r) = raw {
        cmd.raw_arg(r);
    }
    cmd.creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null());
    run_with_timeout(cmd, std::time::Duration::from_secs(30))
}

/// Runs `cmd`, kills it after `limit`, and returns its exit code and output text.
#[cfg(windows)]
fn run_with_timeout(
    mut cmd: std::process::Command,
    limit: std::time::Duration,
) -> Result<(i32, String), String> {
    use std::io::Read;
    let program = format!("{:?}", cmd.get_program());
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("no output pipe")?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} took longer than {} s", limit.as_secs()));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(e) => return Err(format!("cannot wait for {program}: {e}")),
        }
    };
    let bytes = reader.join().unwrap_or_default();
    Ok((
        status.code().unwrap_or(1),
        String::from_utf8_lossy(&bytes).into_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_status_but_not_checked_has_a_plain_line() {
        let public = ProfileSet::of(Profile::Public);
        let private_domain =
            ProfileSet::of(Profile::Private).union(ProfileSet::of(Profile::Domain));
        for s in [
            Status::Missing,
            Status::OtherCopy,
            Status::BlockedOnNetwork {
                active: public,
                covered: private_domain,
            },
        ] {
            let l = s.line().unwrap();
            assert!(
                l.starts_with("Firewall: ")
                    && l.contains("Fix firewall")
                    && l.contains("one Yes click"),
                "{l}"
            );
        }
        assert!(Status::Ready.line().unwrap().contains("is allowed"));
        assert!(Status::NotChecked("x".into()).line().is_none());
    }

    /// The sentence the owner reads names the network and what the rule covers.
    #[test]
    fn the_blocked_line_says_plainly_which_network_is_not_covered() {
        let public = ProfileSet::of(Profile::Public);
        let private = ProfileSet::of(Profile::Private);
        let l = Status::BlockedOnNetwork {
            active: public,
            covered: private,
        }
        .line()
        .unwrap();
        assert!(
            l.contains("your network is set to Public")
                && l.contains("rule covers only Private")
                && l.contains("blocks your other computers"),
            "{l}"
        );
        // Two active networks, one covered.
        let l = blocked_on_network_line(public.union(private), private, "Fix it");
        assert!(l.contains("not covered: Public"), "{l}");
        assert_eq!(
            Status::BlockedOnNetwork {
                active: public,
                covered: private
            }
            .tag(),
            "blocked_on_network"
        );
    }

    /// BUILD-PLAN M12a check 6: exactly one rule, its shape, and its removal by
    /// name and path.
    #[test]
    fn the_helper_adds_and_removes_exactly_one_rule() {
        let agent = Path::new("C:/Programs/Evani.Link/evani-link-agent.exe");
        let add = netsh_line(&add_rule_args(agent, false));
        let want = [
            "netsh advfirewall firewall add rule",
            "name=\"Evani.Link agent (incoming)\"",
            "dir=in action=allow protocol=UDP",
            "program=C:/Programs/Evani.Link/evani-link-agent.exe",
            "profile=private,domain remoteip=any enable=yes",
            "description=\"Lets your other computers reach Evani.Link directly (incoming UDP for the agent only).\"",
        ]
        .join(" ");
        assert_eq!(add, want);
        assert_eq!(add.matches(" add rule ").count(), 1);
        assert!(add_rule_args(agent, true).contains(&"profile=private,domain,public".to_string()));
        assert!(
            add_rule_args_scoped(agent, false, true).contains(&"remoteip=localsubnet".to_string())
        );
        let del = netsh_line(&delete_rule_args(agent));
        assert_eq!(
            del,
            "netsh advfirewall firewall delete rule name=\"Evani.Link agent (incoming)\" dir=in program=C:/Programs/Evani.Link/evani-link-agent.exe"
        );
    }

    /// The Public rule is limited twice: the Public profile only, local subnet only.
    #[test]
    fn the_public_rule_is_public_only_and_local_subnet_only() {
        let agent = Path::new("C:/Programs/Evani.Link/evani-link-agent.exe");
        let add = add_public_local_rule_args(agent);
        assert!(add.contains(&"profile=public".to_string()));
        assert!(add.contains(&"remoteip=localsubnet".to_string()));
        assert!(!add.iter().any(|a| a.contains("remoteip=any")));
        assert!(add.contains(&format!("name={RULE_PUBLIC_LOCAL}")));
        assert_ne!(
            RULE_PUBLIC_LOCAL, RULE_INBOUND_UDP,
            "a second rule, not a replacement"
        );
        let line = netsh_line(&add);
        assert_eq!(line.matches(" add rule ").count(), 1, "{line}");
        let del = netsh_line(&delete_public_local_rule_args(agent));
        assert!(
            del.contains(&format!("name=\"{RULE_PUBLIC_LOCAL}\"")),
            "{del}"
        );
        // Deleting it never matches the main rule's name.
        assert!(!del.contains("name=\"Evani.Link agent (incoming)\""));
    }

    #[cfg(windows)]
    #[test]
    fn a_program_nobody_allowed_is_missing() {
        // Reads the firewall only; changes nothing.
        let s = check_for(Path::new(r"C:\no\such\folder\evani-link-never-allowed.exe"));
        assert!(
            matches!(
                s,
                Status::Missing | Status::OtherCopy | Status::NotChecked(_)
            ),
            "{s:?}"
        );
    }
}
