//! The masking behind "Copy diagnostics" (BUILD-PLAN M4 check 10, M10 check 8;
//! plan 1.1 robustness 9).
//!
//! The agent builds the text from facts that never hold a secret on purpose, then
//! runs it through [`scrub`] as a second guard: every registered secret, anything
//! that looks like an IP address, a long hex or base32 run (keys, tokens,
//! tickets) or a pairing code is replaced. Short fingerprints (`3F9A-12BC-77D0`),
//! versions and dates pass.

/// The facts behind the text. Built by the agent (and the fake for M10).
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub version: String,
    /// Commit and build date (`Status::build`).
    pub build: String,
    pub os: String,
    pub os_version: String,
    pub arch: String,
    /// This computer's short fingerprint.
    pub fingerprint: String,
    pub firewall: String,
    /// Counted events with no content (for example how often Windows dropped the
    /// keyboard and mouse watch), one plain line each.
    pub counted: Vec<String>,
    /// One line per paired computer: name, short fingerprint, link and path words.
    pub peers: Vec<String>,
    /// The settings that matter, one per line.
    pub settings: Vec<String>,
    /// The last connection-log lines, oldest first (at most 200 are kept).
    pub connection_log: Vec<String>,
}

/// The most connection-log lines in the text.
pub const LOG_LINES: usize = 200;

/// The sentence the window shows after copying.
pub const CONTAINS: &str = "Copied: the Evani.Link version and build, the operating system, the \
                            firewall state, how each paired computer is connected, the settings \
                            that matter and the last 200 connection attempts. Keys, codes, tokens \
                            and addresses are left out.";

/// The diagnostics text, masked.
pub fn render(f: &Facts, secrets: &[String], now_unix: u64) -> crate::types::Diagnostics {
    use std::fmt::Write as _;
    let mut t = String::new();
    let _ = writeln!(t, "Evani.Link diagnostics");
    let _ = writeln!(t, "Version: {}", f.version);
    if !f.build.is_empty() {
        let _ = writeln!(t, "Build: {}", f.build);
    }
    let _ = writeln!(
        t,
        "Operating system: {} {} ({})",
        f.os, f.os_version, f.arch
    );
    let _ = writeln!(t, "This computer: {}", f.fingerprint);
    let _ = writeln!(t, "Firewall: {}", f.firewall);
    for c in &f.counted {
        let _ = writeln!(t, "{c}");
    }
    let _ = writeln!(t, "\nPaired computers ({}):", f.peers.len());
    for p in &f.peers {
        let _ = writeln!(t, "- {p}");
    }
    let _ = writeln!(t, "\nSettings:");
    for s in &f.settings {
        let _ = writeln!(t, "- {s}");
    }
    let start = f.connection_log.len().saturating_sub(LOG_LINES);
    let _ = writeln!(
        t,
        "\nConnection log (last {} of {}):",
        f.connection_log.len() - start,
        f.connection_log.len()
    );
    for l in &f.connection_log[start..] {
        let _ = writeln!(t, "{l}");
    }
    crate::types::Diagnostics {
        text: scrub(&t, secrets),
        contains: CONTAINS.into(),
        generated_unix: now_unix,
    }
}

/// What a masked part becomes.
pub const HIDDEN: &str = "[hidden]";
pub const ADDRESS: &str = "[address]";

/// Masks `text`. `secrets`: exact strings that must never appear (the API token,
/// a ticket, a pairing code, ...). Empty strings are ignored.
pub fn scrub(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    let mut list: Vec<&String> = secrets.iter().filter(|s| s.len() >= 4).collect();
    list.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for s in list {
        out = out.replace(s.as_str(), HIDDEN);
    }
    let out = mask_tokens(&out);
    mask_codes(&out)
}

/// Replaces word-like tokens that are addresses or long key material.
fn mask_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if !word.is_empty() {
            out.push_str(&classify(word));
            word.clear();
        }
    };
    for c in text.chars() {
        // Address and key characters stay together; everything else splits.
        if c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '[' | ']' | '%' | '/' | '+' | '=') {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

fn classify(word: &str) -> String {
    // Keep a sentence's full stop or colon outside the check.
    let trimmed = word.trim_end_matches(['.', ':']);
    let tail = &word[trimmed.len()..];
    if is_ip_like(trimmed) {
        return format!("{ADDRESS}{tail}");
    }
    if is_key_like(trimmed) {
        return format!("{HIDDEN}{tail}");
    }
    word.to_string()
}

fn is_ipv4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u16>().is_ok_and(|n| n <= 255))
}

/// IPv4 (with or without a port), IPv6 (bracketed or not, with or without a
/// port), or a URL holding one.
fn is_ip_like(w: &str) -> bool {
    let w = w
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let host = w.split('/').next().unwrap_or(w);
    // [v6]:port
    if let Some(rest) = host.strip_prefix('[') {
        let inner = rest.split(']').next().unwrap_or("");
        return inner.parse::<std::net::Ipv6Addr>().is_ok() || inner.contains("::");
    }
    // v4 or v4:port
    let v4 = host.rsplit_once(':');
    if is_ipv4(host) || v4.is_some_and(|(h, p)| is_ipv4(h) && p.parse::<u16>().is_ok()) {
        return true;
    }
    // bare v6 (two or more colons, hex groups), with an optional %zone
    let bare = host.split('%').next().unwrap_or(host);
    bare.matches(':').count() >= 2
        && bare
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        && bare.parse::<std::net::Ipv6Addr>().is_ok()
}

/// 24 or more hex characters, or 32 or more letters and digits with both
/// (device keys, tokens, ticket bodies).
fn is_key_like(w: &str) -> bool {
    let core: String = w.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if core.len() >= 24 && core.chars().all(|c| c.is_ascii_hexdigit()) && core.len() == w.len() {
        return true;
    }
    let has_digit = core.chars().any(|c| c.is_ascii_digit());
    let has_alpha = core.chars().any(|c| c.is_ascii_alphabetic());
    core.len() >= 32 && has_digit && has_alpha || w.starts_with("evlink")
}

/// Pairing codes look like `62-kettle-fox` (number, word, word).
fn mask_codes(text: &str) -> String {
    // Split on any white space (a code at the end of a line counts too) and keep
    // the white space as it was.
    let mut out = String::with_capacity(text.len());
    let mut piece = String::new();
    let flush = |piece: &mut String, out: &mut String| {
        let core = piece.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        if is_pairing_code(core) {
            out.push_str(&piece.replace(core, HIDDEN));
        } else {
            out.push_str(piece);
        }
        piece.clear();
    };
    for c in text.chars() {
        if c.is_whitespace() {
            flush(&mut piece, &mut out);
            out.push(c);
        } else {
            piece.push(c);
        }
    }
    flush(&mut piece, &mut out);
    out
}

fn is_pairing_code(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 3
        && parts[0].len() <= 3
        && parts[0].chars().all(|c| c.is_ascii_digit())
        && !parts[0].is_empty()
        && parts[1..]
            .iter()
            .all(|p| p.len() >= 2 && p.chars().all(|c| c.is_ascii_lowercase()))
}

/// For tests: which of `needles` (or IP-looking text) still appear in `text`.
pub fn leaks<'a>(text: &str, needles: &'a [String]) -> Vec<&'a str> {
    needles
        .iter()
        .filter(|n| !n.is_empty() && text.contains(n.as_str()))
        .map(String::as_str)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_tokens_keys_codes_and_addresses_are_masked() {
        let token = "9f2c".repeat(16); // 64 hex: an API token
        let key = "b3c4f1a2e9d8c7b6a5f4e3d2c1b0a9f8e7d6c5b4a3f2e1d0c9b8a7f6e5d4c3b2"; // device key
        let ticket = "evlink1:ofzq4ewmjv2xg3dpoj2gk3tbnbqwy2lvorzxi@relay:https://x/";
        let secret = "s3cr3t-Pass phrase".to_string();
        let text = format!(
            "token {token}\nkey {key}\nticket {ticket}\ncode 62-kettle-fox.\n\
             peer 192.168.1.33:41641 and [2a00:1450:4009:81f::200e]:5000 and fe80::1%12\n\
             secret {secret}\nVersion 0.2.4, Windows 10.0.26300, fingerprint 3F9A-12BC-77D0, \
             at 2026-11-16 10:00:00.\n"
        );
        let out = scrub(&text, std::slice::from_ref(&secret));
        for bad in [
            token.as_str(),
            key,
            "ofzq4ewmjv2xg3dpoj2gk3tbnbqwy2lvorzxi",
            "62-kettle-fox",
            "192.168.1.33",
            "2a00:1450",
            "fe80::1",
            "s3cr3t",
        ] {
            assert!(!out.contains(bad), "{bad} still in:\n{out}");
        }
        for good in [
            "Version 0.2.4",
            "Windows 10.0.26300",
            "3F9A-12BC-77D0",
            "2026-11-16 10:00:00.",
        ] {
            assert!(out.contains(good), "{good} lost:\n{out}");
        }
    }

    #[test]
    fn plain_sentences_pass_unchanged() {
        let s = "Omen 16: Direct, same network. Signalling: not used. 3 attempts.";
        assert_eq!(scrub(s, &[]), s);
    }
}
