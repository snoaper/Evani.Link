//! What the Windows firewall rules say about this program, and whether they cover
//! the network the computer is on now. Pure logic over text, so it is tested on
//! captured Windows output on any system (`firewall.rs` runs the real queries).
//!
//! Two sources feed one [`Rule`] list:
//! - **PowerShell** (`Get-NetFirewallRule`, `Get-NetFirewallApplicationFilter`,
//!   `Get-NetConnectionProfile`), asked for JSON: structured, not translated into
//!   the Windows display language ([`parse_powershell`]). The preferred source.
//! - **`netsh advfirewall firewall show rule ... verbose`**, the fallback when
//!   PowerShell can't run ([`parse_netsh_rules`]). `netsh` wraps long values (the
//!   `Program:` path is often longer than its column) onto indented continuation
//!   lines, so the parser joins them, and paths are compared case-insensitively
//!   after [`normalise_path`].
//!
//! [`evaluate`] then decides the [`Status`]: a rule that names this program is not
//! enough, it has to cover the network profile (Public, Private or Domain) Windows
//! has the active network on, or Windows still drops every incoming packet.

use serde::Deserialize;

use crate::firewall::{RULE_INBOUND_UDP, RULE_PUBLIC_LOCAL, Status};

/// One of Windows' three firewall profiles, a bit each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Domain = 1,
    Private = 2,
    Public = 4,
}

impl Profile {
    pub const ALL: [Profile; 3] = [Profile::Private, Profile::Public, Profile::Domain];

    pub fn name(self) -> &'static str {
        match self {
            Profile::Domain => "Domain",
            Profile::Private => "Private",
            Profile::Public => "Public",
        }
    }
}

/// A set of profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProfileSet(u8);

impl ProfileSet {
    pub const NONE: ProfileSet = ProfileSet(0);
    pub const EVERY: ProfileSet = ProfileSet(7);

    pub fn of(p: Profile) -> Self {
        ProfileSet(p as u8)
    }
    /// From Windows' flag value (Domain 1, Private 2, Public 4). `Any` (0) and
    /// anything with none of the three bits mean every profile.
    pub fn from_windows_flags(v: i64) -> Self {
        let bits = (v & 7) as u8;
        if bits == 0 {
            ProfileSet::EVERY
        } else {
            ProfileSet(bits)
        }
    }
    pub fn contains(self, p: Profile) -> bool {
        self.0 & p as u8 != 0
    }
    pub fn insert(&mut self, p: Profile) {
        self.0 |= p as u8;
    }
    pub fn union(self, o: ProfileSet) -> Self {
        ProfileSet(self.0 | o.0)
    }
    pub fn minus(self, o: ProfileSet) -> Self {
        ProfileSet(self.0 & !o.0)
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    /// The members, Private first (the usual home network), then Public, then Domain.
    pub fn members(self) -> Vec<Profile> {
        Profile::ALL
            .into_iter()
            .filter(|p| self.contains(*p))
            .collect()
    }
    /// Names such as `["Private", "Public"]`.
    pub fn names(self) -> Vec<String> {
        self.members()
            .iter()
            .map(|p| p.name().to_string())
            .collect()
    }
    /// "Private", "Private and Public", "Private, Public and Domain".
    pub fn words(self) -> String {
        let n = self.names();
        match n.as_slice() {
            [] => "no network".to_string(),
            [a] => a.clone(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        }
    }
}

/// The transport a rule covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proto {
    Any,
    Udp,
    Other,
}

impl Proto {
    fn parse(s: &str) -> Proto {
        match s.trim().to_ascii_lowercase().as_str() {
            "udp" | "17" => Proto::Udp,
            "" | "any" | "*" | "256" => Proto::Any,
            _ => Proto::Other,
        }
    }
    fn covers_udp(self) -> bool {
        matches!(self, Proto::Any | Proto::Udp)
    }
}

/// Which remote addresses a rule lets in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remote {
    Any,
    LocalSubnet,
    Other,
}

impl Remote {
    fn parse<'a>(parts: impl IntoIterator<Item = &'a str>) -> Remote {
        let parts: Vec<String> = parts
            .into_iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty() || parts.iter().any(|p| p == "any" || p == "*") {
            Remote::Any
        } else if parts.iter().all(|p| p == "localsubnet") {
            Remote::LocalSubnet
        } else {
            Remote::Other
        }
    }
}

/// One firewall rule, reduced to what the check needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub name: String,
    pub enabled: bool,
    pub inbound: bool,
    pub allow: bool,
    pub profiles: ProfileSet,
    pub program: Option<String>,
    pub protocol: Proto,
    pub remote: Remote,
}

impl Rule {
    fn is_ours(&self) -> bool {
        let n = self.name.trim();
        n.eq_ignore_ascii_case(RULE_INBOUND_UDP) || n.eq_ignore_ascii_case(RULE_PUBLIC_LOCAL)
    }
}

/// One network Windows has a profile for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub alias: String,
    pub profile: Profile,
    /// Connected (Windows says anything but "Disconnected" for IPv4 or IPv6).
    pub connected: bool,
}

/// The networks that count when asking "is this computer's network covered?".
/// Windows' own internal virtual networks (WSL, Hyper-V's Default Switch, loopback)
/// are Public by default and carry no link between the owner's computers.
pub fn active_profiles(networks: &[Network]) -> ProfileSet {
    let mut set = ProfileSet::NONE;
    for n in networks
        .iter()
        .filter(|n| n.connected && !is_internal(&n.alias))
    {
        set.insert(n.profile);
    }
    set
}

fn is_internal(alias: &str) -> bool {
    let a = alias.trim().to_ascii_lowercase();
    a.starts_with("vethernet (wsl")
        || a.starts_with("vethernet (default switch")
        || a.contains("loopback")
}

/// A program path made comparable: lower case, no `\\?\` prefix or quotes, `/`
/// as `\`, repeated `\` as one, and no white space at all. `netsh` wraps a long
/// `Program:` value at its column width, and the break can fall on a space or
/// leave one at the end of a line, so spaces can't be trusted; two paths that differ
/// only by white space are, for this check, the same program.
pub fn normalise_path(p: &str) -> String {
    let mut s: String = p
        .trim()
        .trim_matches('"')
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if c == '/' { '\\' } else { c })
        .flat_map(|c| c.to_lowercase())
        .collect();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }
    let unc = s.starts_with(r"\\");
    let mut out = String::with_capacity(s.len());
    let mut last_slash = false;
    for c in s.chars() {
        if c == '\\' {
            if last_slash {
                continue;
            }
            last_slash = true;
        } else {
            last_slash = false;
        }
        out.push(c);
    }
    if unc {
        out.insert(0, '\\');
    }
    out
}

pub fn same_path(a: &str, b: &str) -> bool {
    !a.trim().is_empty() && normalise_path(a) == normalise_path(b)
}

// ---------------------------------------------------------------------------
// PowerShell (JSON)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct PsReport {
    #[serde(default, deserialize_with = "one_or_many")]
    profiles: Vec<PsProfile>,
    #[serde(default, deserialize_with = "one_or_many")]
    rules: Vec<PsRule>,
}

#[derive(Deserialize)]
struct PsProfile {
    #[serde(default)]
    alias: String,
    category: i64,
    #[serde(default)]
    v4: i64,
    #[serde(default)]
    v6: i64,
}

#[derive(Deserialize)]
struct PsRule {
    name: String,
    #[serde(default)]
    enabled: i64,
    #[serde(default)]
    direction: i64,
    #[serde(default)]
    action: i64,
    #[serde(default)]
    profile: i64,
    #[serde(default)]
    program: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default, deserialize_with = "one_or_many")]
    remote: Vec<String>,
}

/// PowerShell's `ConvertTo-Json` writes a one-item array as the bare item, and an
/// empty one as `null`.
fn one_or_many<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum V<T> {
        Many(Vec<T>),
        One(T),
        Nothing(()),
    }
    Ok(match V::<T>::deserialize(d)? {
        V::Many(v) => v,
        V::One(x) => vec![x],
        V::Nothing(()) => Vec::new(),
    })
}

/// Reads the JSON the PowerShell query prints (`firewall::POWERSHELL_QUERY`):
/// the networks Windows has profiles for and the rules that matter.
pub fn parse_powershell(json: &str) -> Result<(Vec<Network>, Vec<Rule>), String> {
    let json = json.trim_start_matches('\u{feff}').trim();
    let r: PsReport =
        serde_json::from_str(json).map_err(|e| format!("cannot read PowerShell's answer: {e}"))?;
    let networks = r
        .profiles
        .into_iter()
        .map(|p| Network {
            alias: p.alias,
            // NetworkCategory: 0 Public, 1 Private, 2 DomainAuthenticated.
            profile: match p.category {
                1 => Profile::Private,
                2 => Profile::Domain,
                _ => Profile::Public,
            },
            // NetworkConnectivityLevel: 0 is Disconnected.
            connected: p.v4 > 0 || p.v6 > 0,
        })
        .collect();
    let rules = r
        .rules
        .into_iter()
        .map(|r| Rule {
            name: r.name,
            enabled: r.enabled == 1,
            inbound: r.direction == 1,
            allow: r.action == 2,
            profiles: ProfileSet::from_windows_flags(r.profile),
            program: r
                .program
                .filter(|p| !p.trim().is_empty() && !p.eq_ignore_ascii_case("any")),
            protocol: Proto::parse(r.protocol.as_deref().unwrap_or("")),
            remote: Remote::parse(r.remote.iter().map(String::as_str)),
        })
        .collect();
    Ok((networks, rules))
}

// ---------------------------------------------------------------------------
// netsh (text)
// ---------------------------------------------------------------------------

/// Reads `netsh advfirewall firewall show rule name=... verbose` output (English
/// field names). Wrapped values are joined; a rule whose fields can't be read keeps
/// the safe defaults (enabled, inbound, allow, every profile) so an unknown layout
/// never raises a false alarm.
pub fn parse_netsh_rules(text: &str) -> Vec<Rule> {
    // (key, value) pairs per rule; the line before a dashed line is the rule's name.
    let mut blocks: Vec<Vec<(String, String)>> = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    for (i, raw) in lines.iter().enumerate() {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let starts_with_space = line.starts_with([' ', '\t']);
        let next_is_dashes = lines
            .get(i + 1)
            .is_some_and(|n| n.trim().len() >= 10 && n.trim().chars().all(|c| c == '-'));
        if !starts_with_space && next_is_dashes {
            // "Rule Name:   value": a new rule.
            let (k, v) = split_field(line);
            blocks.push(vec![(k, v)]);
            continue;
        }
        let Some(block) = blocks.last_mut() else {
            continue;
        };
        if line.trim().chars().all(|c| c == '-') {
            continue;
        }
        if starts_with_space {
            // Continuation of the previous value: netsh wrapped it.
            if let Some(last) = block.last_mut() {
                last.1.push_str(line.trim());
            }
        } else if line.contains(':') {
            block.push(split_field(line));
        }
        // "Ok." and other lines are ignored.
    }
    blocks.iter().map(|b| rule_from_fields(b)).collect()
}

fn split_field(line: &str) -> (String, String) {
    match line.split_once(':') {
        Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim().to_string()),
        None => (line.trim().to_ascii_lowercase(), String::new()),
    }
}

fn rule_from_fields(fields: &[(String, String)]) -> Rule {
    let get = |k: &str| {
        fields
            .iter()
            .find(|(fk, _)| fk == k)
            .map(|(_, v)| v.as_str())
    };
    let mut profiles = ProfileSet::EVERY;
    if let Some(p) = get("profiles") {
        let mut set = ProfileSet::NONE;
        for part in p.split(',') {
            match part.trim().to_ascii_lowercase().as_str() {
                "domain" => set.insert(Profile::Domain),
                "private" => set.insert(Profile::Private),
                "public" => set.insert(Profile::Public),
                _ => {}
            }
        }
        if p.trim().eq_ignore_ascii_case("any") || set.is_empty() {
            set = ProfileSet::EVERY;
        }
        profiles = set;
    }
    Rule {
        name: get("rule name").unwrap_or_default().to_string(),
        enabled: !get("enabled").is_some_and(|v| v.eq_ignore_ascii_case("no")),
        inbound: !get("direction").is_some_and(|v| v.eq_ignore_ascii_case("out")),
        allow: !get("action").is_some_and(|v| v.to_ascii_lowercase().starts_with("block")),
        profiles,
        program: get("program")
            .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case("any"))
            .map(str::to_string),
        protocol: Proto::parse(get("protocol").unwrap_or("")),
        remote: Remote::parse(get("remoteip").unwrap_or("").split(',')),
    }
}

/// The profiles named in `netsh advfirewall show currentprofile` ("Public Profile
/// Settings:" and so on; English only, so it is the fallback to PowerShell's answer).
pub fn parse_netsh_current_profiles(text: &str) -> ProfileSet {
    let mut set = ProfileSet::NONE;
    for line in text.lines() {
        let l = line.trim().to_ascii_lowercase();
        if let Some(head) = l.strip_suffix("profile settings:") {
            match head.trim() {
                "domain" => set.insert(Profile::Domain),
                "private" => set.insert(Profile::Private),
                "public" => set.insert(Profile::Public),
                _ => {}
            }
        }
    }
    set
}

// ---------------------------------------------------------------------------
// The verdict
// ---------------------------------------------------------------------------

/// What the check found, with the facts behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub status: Status,
    /// The profiles of the networks this computer is on now (empty when unknown).
    pub active: ProfileSet,
    /// The profiles the enabled rules that name this program cover.
    pub covered: ProfileSet,
}

/// What the rules say for the program at `exe` on the networks in `active`
/// (`ProfileSet::NONE` when the active profile is unknown: only the program is
/// checked then, as before).
pub fn evaluate(exe: &str, active: ProfileSet, rules: &[Rule]) -> Status {
    evaluate_report(exe, active, rules).status
}

/// [`evaluate`] with the profiles behind the answer.
pub fn evaluate_report(exe: &str, active: ProfileSet, rules: &[Rule]) -> Report {
    let matching: Vec<&Rule> = rules
        .iter()
        .filter(|r| {
            r.enabled
                && r.inbound
                && r.allow
                && r.protocol.covers_udp()
                && r.program.as_deref().is_some_and(|p| same_path(p, exe))
        })
        .collect();
    let covered = matching
        .iter()
        .fold(ProfileSet::NONE, |s, r| s.union(r.profiles));
    let status = if matching.is_empty() {
        let other_copy = rules.iter().any(|r| {
            r.name.trim().eq_ignore_ascii_case(RULE_INBOUND_UDP)
                && r.program.as_deref().is_some_and(|p| !same_path(p, exe))
        });
        if other_copy {
            Status::OtherCopy
        } else {
            Status::Missing
        }
    } else if !active.minus(covered).is_empty() {
        Status::BlockedOnNetwork { active, covered }
    } else if matching.iter().any(|r| r.is_ours()) {
        Status::Ready
    } else {
        Status::AllowedByHand
    };
    Report {
        status,
        active,
        covered,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str =
        r"C:\Users\ExampleUser\AppData\Roaming\Evani.App\evani-link\bin\evani-link-agent.exe";

    fn rule(name: &str, profiles: ProfileSet, program: &str) -> Rule {
        Rule {
            name: name.into(),
            enabled: true,
            inbound: true,
            allow: true,
            profiles,
            program: Some(program.into()),
            protocol: Proto::Udp,
            remote: Remote::Any,
        }
    }

    fn private_domain() -> ProfileSet {
        ProfileSet::of(Profile::Private).union(ProfileSet::of(Profile::Domain))
    }

    /// `netsh` as Windows prints it when the console is narrow: the 83-character
    /// `Program:` path continues on the next line, indented under the value column.
    fn wrapped_netsh(profiles: &str, program: &str) -> String {
        let (first, rest) = program.split_at(42);
        format!(
            "\r\nRule Name:                            Evani.Link agent (incoming)\r\n\
             ----------------------------------------------------------------------\r\n\
             Enabled:                              Yes\r\n\
             Direction:                            In\r\n\
             Profiles:                             {profiles}\r\n\
             Grouping:                             \r\n\
             LocalIP:                              Any\r\n\
             RemoteIP:                             Any\r\n\
             Protocol:                             UDP\r\n\
             LocalPort:                            Any\r\n\
             RemotePort:                           Any\r\n\
             Edge traversal:                       No\r\n\
             Program:                              {first}\r\n\
             {pad}{rest}\r\n\
             InterfaceTypes:                       Any\r\n\
             Security:                             NotRequired\r\n\
             Rule source:                          Local Setting\r\n\
             Action:                               Allow\r\n\
             Ok.\r\n\r\n",
            pad = " ".repeat(38)
        )
    }

    /// The path of the owner's built-in agent: exactly 83 characters.
    #[test]
    fn the_sample_path_is_83_characters() {
        assert_eq!(EXE.len(), 83);
    }

    #[test]
    fn a_wrapped_83_character_path_is_joined_and_matches() {
        let text = wrapped_netsh("Domain,Private", EXE);
        // The raw text really does hold the path in two pieces.
        assert!(!text.to_lowercase().contains(&EXE.to_lowercase()));
        let rules = parse_netsh_rules(&text);
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].name, "Evani.Link agent (incoming)");
        assert_eq!(rules[0].program.as_deref(), Some(EXE));
        assert_eq!(rules[0].profiles, private_domain());
        // Not "other copy": the rule names exactly this program (the owner's bug a).
        assert_eq!(evaluate(EXE, ProfileSet::NONE, &rules), Status::Ready);
        // Case and slash style don't matter, nor a `\\?\` prefix.
        let other = EXE.to_uppercase().replace('\\', "/");
        assert_eq!(evaluate(&other, ProfileSet::NONE, &rules), Status::Ready);
        let prefixed = format!(r"\\?\{EXE}");
        assert_eq!(evaluate(&prefixed, ProfileSet::NONE, &rules), Status::Ready);
    }

    #[test]
    fn a_wrap_that_lands_on_a_space_still_matches() {
        let exe = r"C:\Program Files\Evani.Link\evani-link-agent.exe";
        for cut in [10, 15, 16, 17, 25] {
            let (a, b) = exe.split_at(cut);
            let text = format!(
                "Rule Name:                            Evani.Link agent (incoming)\n\
                 ----------------------------------------------------------------------\n\
                 Enabled:                              Yes\n\
                 Direction:                            In\n\
                 Profiles:                             Domain,Private,Public\n\
                 Protocol:                             UDP\n\
                 Program:                              {a}\n                                      {b}\n\
                 Action:                               Allow\n"
            );
            let rules = parse_netsh_rules(&text);
            assert_eq!(
                evaluate(exe, ProfileSet::NONE, &rules),
                Status::Ready,
                "cut {cut}"
            );
        }
    }

    #[test]
    fn another_copys_rule_is_other_copy_and_no_rule_is_missing() {
        let text = wrapped_netsh("Domain,Private", EXE);
        let rules = parse_netsh_rules(&text);
        let elsewhere = r"C:\Program Files\Evani.Link\evani-link-agent.exe";
        assert_eq!(
            evaluate(elsewhere, ProfileSet::NONE, &rules),
            Status::OtherCopy
        );
        assert_eq!(evaluate(EXE, ProfileSet::NONE, &[]), Status::Missing);
        // A disabled rule is no rule.
        let mut r = rules.clone();
        r[0].enabled = false;
        assert_eq!(evaluate(EXE, ProfileSet::NONE, &r), Status::Missing);
        // Another program's allow-all-networks rule does not help this one.
        let theirs = vec![rule(
            "evani-link",
            ProfileSet::EVERY,
            r"C:\other\evani-link.exe",
        )];
        assert_eq!(evaluate(EXE, ProfileSet::NONE, &theirs), Status::Missing);
    }

    #[test]
    fn a_rule_by_hand_counts_as_allowed_by_hand() {
        let r = vec![rule("evani-link-agent.exe", ProfileSet::EVERY, EXE)];
        assert_eq!(
            evaluate(EXE, ProfileSet::of(Profile::Public), &r),
            Status::AllowedByHand
        );
    }

    /// The owner's outage: the rule covers Private and Domain, the network is Public.
    #[test]
    fn a_private_only_rule_is_blocked_on_a_public_network() {
        let rules = parse_netsh_rules(&wrapped_netsh("Domain,Private", EXE));
        let public = ProfileSet::of(Profile::Public);
        match evaluate(EXE, public, &rules) {
            Status::BlockedOnNetwork { active, covered } => {
                assert_eq!(active, public);
                assert_eq!(covered, private_domain());
            }
            s => panic!("{s:?}"),
        }
        // On a Private network the same rule is fine.
        assert_eq!(
            evaluate(EXE, ProfileSet::of(Profile::Private), &rules),
            Status::Ready
        );
    }

    #[test]
    fn a_public_only_rule_is_blocked_on_a_private_network_and_fine_on_public() {
        let rules = vec![rule(
            RULE_PUBLIC_LOCAL,
            ProfileSet::of(Profile::Public),
            EXE,
        )];
        assert!(matches!(
            evaluate(EXE, ProfileSet::of(Profile::Private), &rules),
            Status::BlockedOnNetwork { .. }
        ));
        assert_eq!(
            evaluate(EXE, ProfileSet::of(Profile::Public), &rules),
            Status::Ready
        );
    }

    /// Two rules together cover what neither covers alone (our Private+Domain rule
    /// plus the Public rule limited to the local subnet).
    #[test]
    fn two_rules_together_cover_both_networks() {
        let rules = vec![
            rule(RULE_INBOUND_UDP, private_domain(), EXE),
            rule(RULE_PUBLIC_LOCAL, ProfileSet::of(Profile::Public), EXE),
        ];
        let both = ProfileSet::of(Profile::Public).union(ProfileSet::of(Profile::Private));
        assert_eq!(evaluate(EXE, both, &rules), Status::Ready);
    }

    #[test]
    fn a_tcp_only_rule_does_not_cover_the_udp_the_link_uses() {
        let mut r = rule("evani-link", ProfileSet::EVERY, EXE);
        r.protocol = Proto::Other;
        assert_eq!(evaluate(EXE, ProfileSet::NONE, &[r]), Status::Missing);
    }

    /// Captured from the owner's PC (Get-NetConnectionProfile + the rules for the
    /// built-in agent, 18 Nov 2026), paths shortened only in the spike entries.
    const PS_OWNER: &str = r#"{"profiles":[{"alias":"Ethernet","category":0,"v4":4,"v6":3}],"rules":[{"name":"evani-link","enabled":2,"direction":1,"action":2,"profile":1,"program":"C:\\Workspace\\Evani.Link\\spike\\connection-test\\dist\\omen-test\\evani-link.exe","protocol":"UDP","remote":["Any"]},{"name":"Evani.Link agent (incoming)","enabled":1,"direction":1,"action":2,"profile":3,"program":"C:\\Users\\ExampleUser\\AppData\\Roaming\\Evani.App\\evani-link\\bin\\evani-link-agent.exe","protocol":"UDP","remote":["Any"]},{"name":"evani-link","enabled":1,"direction":1,"action":2,"profile":6,"program":"C:\\Workspace\\Evani.Link\\spike\\connection-test\\dist\\omen-test\\evani-link.exe","protocol":"UDP","remote":["Any"]}]}"#;

    #[test]
    fn the_owners_powershell_answer_is_blocked_on_public() {
        let (nets, rules) = parse_powershell(PS_OWNER).unwrap();
        assert_eq!(nets.len(), 1);
        assert_eq!(nets[0].profile, Profile::Public);
        let active = active_profiles(&nets);
        assert_eq!(active, ProfileSet::of(Profile::Public));
        let ours = rules
            .iter()
            .find(|r| r.name.starts_with("Evani.Link agent"))
            .unwrap();
        assert_eq!(ours.profiles, private_domain());
        assert_eq!(
            evaluate(EXE, active, &rules),
            Status::BlockedOnNetwork {
                active,
                covered: private_domain()
            }
        );
    }

    /// The same PC after the Public rule (local subnet only) is added.
    #[test]
    fn with_the_public_local_rule_added_the_same_pc_is_ready() {
        let json = format!(
            "{}{}",
            PS_OWNER.strip_suffix("]}").unwrap(),
            r#",{"name":"Evani.Link agent (incoming, Public network, local subnet only)","enabled":1,"direction":1,"action":2,"profile":4,"program":"C:\\Users\\ExampleUser\\AppData\\Roaming\\Evani.App\\evani-link\\bin\\evani-link-agent.exe","protocol":"UDP","remote":"LocalSubnet"}]}"#,
        );
        let (nets, rules) = parse_powershell(&json).unwrap();
        let added = rules.iter().find(|r| r.name == RULE_PUBLIC_LOCAL).unwrap();
        assert_eq!(added.remote, Remote::LocalSubnet);
        assert_eq!(evaluate(EXE, active_profiles(&nets), &rules), Status::Ready);
    }

    #[test]
    fn powershell_json_single_items_and_empty_lists_are_read() {
        // ConvertTo-Json writes one-item arrays bare and empty ones as null.
        let json = r#"{"profiles":{"alias":"Wi-Fi","category":1,"v4":3,"v6":0},"rules":null}"#;
        let (nets, rules) = parse_powershell(json).unwrap();
        assert_eq!(nets.len(), 1);
        assert_eq!(active_profiles(&nets), ProfileSet::of(Profile::Private));
        assert!(rules.is_empty());
        let bom = format!("\u{feff}{json}");
        assert!(parse_powershell(&bom).is_ok());
        assert!(parse_powershell("not json").is_err());
    }

    #[test]
    fn domain_category_disconnected_and_virtual_networks() {
        let json = r#"{"profiles":[
            {"alias":"Ethernet","category":2,"v4":4,"v6":0},
            {"alias":"Wi-Fi","category":1,"v4":0,"v6":0},
            {"alias":"vEthernet (WSL (Hyper-V firewall))","category":0,"v4":3,"v6":0}
        ],"rules":[]}"#;
        let (nets, _) = parse_powershell(json).unwrap();
        // Only the connected, non-internal network counts: Domain.
        assert_eq!(active_profiles(&nets), ProfileSet::of(Profile::Domain));
    }

    #[test]
    fn profile_flags_and_words() {
        assert_eq!(ProfileSet::from_windows_flags(0), ProfileSet::EVERY);
        assert_eq!(
            ProfileSet::from_windows_flags(6).names(),
            ["Private", "Public"]
        );
        assert_eq!(private_domain().words(), "Private and Domain");
        assert_eq!(ProfileSet::EVERY.words(), "Private, Public and Domain");
        assert_eq!(ProfileSet::of(Profile::Public).words(), "Public");
    }

    #[test]
    fn netsh_current_profile_is_read() {
        let t = "\r\nPublic Profile Settings: \r\n------------------\r\nState                                 ON\r\n";
        assert_eq!(
            parse_netsh_current_profiles(t),
            ProfileSet::of(Profile::Public)
        );
        let two = "Domain Profile Settings:\r\n---\r\nPrivate Profile Settings:\r\n---\r\n";
        assert_eq!(parse_netsh_current_profiles(two), private_domain());
    }

    #[test]
    fn several_netsh_rules_in_one_answer_are_split() {
        let one = wrapped_netsh("Domain,Private", EXE);
        let two = wrapped_netsh("Public", EXE).replace(
            "Evani.Link agent (incoming)",
            "Evani.Link agent (incoming, Public network, local subnet only)",
        );
        let rules = parse_netsh_rules(&format!("{one}{two}"));
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[1].profiles, ProfileSet::of(Profile::Public));
        let both = ProfileSet::of(Profile::Public).union(ProfileSet::of(Profile::Private));
        assert_eq!(evaluate(EXE, both, &rules), Status::Ready);
    }

    #[test]
    fn an_unreadable_netsh_layout_never_raises_a_false_alarm() {
        // Translated field names: no profile can be read, so every profile counts.
        let t = format!(
            "Regelname:                            Evani.Link agent (incoming)\n----------------------------------------------------------------------\nProgramm:                             {EXE}\nProtokoll:                            UDP\n"
        );
        let rules = parse_netsh_rules(&t);
        assert_eq!(rules.len(), 1);
        // Name/program keys are not English, so nothing matches: not a block, just not found.
        assert!(!matches!(
            evaluate(EXE, ProfileSet::of(Profile::Public), &rules),
            Status::BlockedOnNetwork { .. }
        ));
    }

    #[test]
    fn normalise_path_handles_the_odd_cases() {
        assert_eq!(normalise_path(r#""C:\A  b\\C.exe""#), r"c:\ab\c.exe");
        assert_eq!(normalise_path(r"\\?\C:\A\b.exe"), r"c:\a\b.exe");
        assert_eq!(
            normalise_path(r"\\server\share\x.exe"),
            r"\\server\share\x.exe"
        );
        assert!(!same_path("", ""));
    }
}
