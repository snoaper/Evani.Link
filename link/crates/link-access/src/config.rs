//! Configuration of `evani-link-access`: command-line options, each with an
//! environment-variable twin for the container (`link/hints/deploy.md`).
//!
//! Options win over environment variables. Every mistake is reported as one plain
//! sentence and the program stops before it listens.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use crate::{
    allow_file::{AllowFile, AllowFileError},
    rule::{AccountService, Rule},
};

/// Where the service listens unless told otherwise. Loopback only: on the server the
/// relay runs on the same machine (host networking, `link/hints/deploy.md`).
pub const DEFAULT_LISTEN: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3341);
/// How long an account-service answer is remembered unless told otherwise.
pub const DEFAULT_CACHE_SECONDS: u64 = 60;
/// Longest allowed cache time: an hour, so a lapsed Premium is noticed within it.
pub const MAX_CACHE_SECONDS: u64 = 3600;
/// Shortest shared token accepted.
pub const MIN_TOKEN_LEN: usize = 16;

/// Environment variable names (the container passes settings this way).
pub mod env {
    pub const LISTEN: &str = "EVANI_LINK_ACCESS_LISTEN";
    pub const MODE: &str = "EVANI_LINK_ACCESS_MODE";
    pub const ALLOW_FILE: &str = "EVANI_LINK_ACCESS_ALLOW_FILE";
    pub const ACCOUNT_URL: &str = "EVANI_LINK_ACCESS_ACCOUNT_URL";
    /// The shared token itself. The relay sends the same value, which it reads from
    /// `IROH_RELAY_HTTP_BEARER_TOKEN` (iroh-relay 1.4.1 `src/main.rs`).
    pub const TOKEN: &str = "EVANI_LINK_ACCESS_TOKEN";
    pub const TOKEN_FILE: &str = "EVANI_LINK_ACCESS_TOKEN_FILE";
    pub const CACHE_SECONDS: &str = "EVANI_LINK_ACCESS_CACHE_SECONDS";
    /// Log filter, `tracing` syntax. Default `info`.
    pub const LOG: &str = "EVANI_LINK_ACCESS_LOG";
}

/// The help text for `--help`.
pub const HELP: &str = "\
evani-link-access: tells Evani.Link's introductions server (iroh-relay) which
computers may use it. The relay asks with an HTTP POST to /relay-access carrying the
computer's device key; the answer is \"true\" (let in) or \"false\" (turned away).

Usage:
  evani-link-access --mode <MODE> [options]
  evani-link-access --check-allow-file <PATH>
  evani-link-access --help | --version

Modes:
  everyone          Test mode: every computer is let in. Loopback only.
  allow-file        Only device keys listed in the allow file are let in.
  account-service   Ask the Evani account service (not built yet: everyone is
                    turned away until it is, BUILD-PLAN D8).

Options (environment variable in brackets):
  --listen <ADDR>              Address to listen on. Default 127.0.0.1:3341.
                               [EVANI_LINK_ACCESS_LISTEN]
  --mode <MODE>                See above. [EVANI_LINK_ACCESS_MODE]
  --allow-file <PATH>          The allow file, one device key per line.
                               [EVANI_LINK_ACCESS_ALLOW_FILE]
  --account-service-url <URL>  The account service's check address.
                               [EVANI_LINK_ACCESS_ACCOUNT_URL]
  --token-file <PATH>          File holding the shared token the relay must send
                               (Authorization: Bearer). [EVANI_LINK_ACCESS_TOKEN_FILE,
                               or the token itself in EVANI_LINK_ACCESS_TOKEN]
  --cache-seconds <N>          How long account-service answers are remembered,
                               0 to 3600. Default 60. [EVANI_LINK_ACCESS_CACHE_SECONDS]
  --check-allow-file <PATH>    Check an allow file, print how many keys it holds, stop.

Logs go to standard error. Set EVANI_LINK_ACCESS_LOG=debug to see each decision with
a shortened key; device keys are never logged at the default level.
";

/// What to do, after reading the command line.
#[derive(Debug)]
pub enum Command {
    /// Serve with this configuration.
    Run(Config),
    /// Check an allow file and stop.
    CheckAllowFile(PathBuf),
    /// Print the help text.
    Help,
    /// Print the version.
    Version,
}

/// Which rule, with its settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModeConfig {
    Everyone,
    AllowFile(PathBuf),
    AccountService(String),
}

/// The service's settings.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub listen: SocketAddr,
    pub mode: ModeConfig,
    /// Shared token the relay must present. `None`: no token is asked for (only
    /// allowed on a loopback address).
    pub token: Option<String>,
    pub cache_ttl: Duration,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("listen", &self.listen)
            .field("mode", &self.mode)
            .field("token", &self.token.as_ref().map(|_| "<set>"))
            .field("cache_ttl", &self.cache_ttl)
            .finish()
    }
}

/// A configuration mistake, as one plain sentence.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("Unknown option {0}. Run evani-link-access --help to see the options.")]
    UnknownOption(String),
    #[error("{0} needs a value.")]
    MissingValue(String),
    #[error("Choose a mode with --mode: everyone (tests only), allow-file or account-service.")]
    NoMode,
    #[error("\"{0}\" is not a mode. Use everyone (tests only), allow-file or account-service.")]
    BadMode(String),
    #[error("\"{0}\" is not an address to listen on. Write it like 127.0.0.1:3341.")]
    BadListen(String),
    #[error("The allow-file mode needs the allow file: add --allow-file <PATH>.")]
    NoAllowFile,
    #[error(
        "The account-service mode needs the account service's address: add --account-service-url <URL>."
    )]
    NoAccountUrl,
    #[error("\"{0}\" is not a web address. It must start with http:// or https://.")]
    BadAccountUrl(String),
    #[error("Test mode (everyone) only listens on this computer: use 127.0.0.1 or ::1, not {0}.")]
    EveryoneNotLoopback(IpAddr),
    #[error(
        "Listening on {0}, which other computers can reach, needs a shared token (--token-file), so only the relay can ask."
    )]
    PublicWithoutToken(IpAddr),
    #[error("The token file {path} could not be read: {source}.")]
    TokenFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "The shared token must be at least 16 characters, with no spaces or control characters."
    )]
    WeakToken,
    #[error("The cache time must be a whole number of seconds from 0 to 3600, not \"{0}\".")]
    BadCache(String),
    #[error("{0}")]
    AllowFile(#[from] AllowFileError),
}

#[derive(Default)]
struct Raw {
    listen: Option<String>,
    mode: Option<String>,
    allow_file: Option<String>,
    account_url: Option<String>,
    token_file: Option<String>,
    cache: Option<String>,
}

/// Reads the command line (`args` without the program name) and the environment
/// (`lookup` reads a variable; pass `|k| std::env::var(k).ok()`).
pub fn parse_args<I, E>(args: I, lookup: E) -> Result<Command, ConfigError>
where
    I: IntoIterator<Item = String>,
    E: Fn(&str) -> Option<String>,
{
    let mut raw = Raw::default();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        // Accept both "--opt value" and "--opt=value".
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &str| -> Result<String, ConfigError> {
            match inline.clone().or_else(|| it.next()) {
                Some(v) if !v.is_empty() => Ok(v),
                _ => Err(ConfigError::MissingValue(name.to_string())),
            }
        };
        match name.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "--check-allow-file" => {
                return Ok(Command::CheckAllowFile(PathBuf::from(value(&name)?)));
            }
            "--listen" => raw.listen = Some(value(&name)?),
            "--mode" => raw.mode = Some(value(&name)?),
            "--allow-file" => raw.allow_file = Some(value(&name)?),
            "--account-service-url" => raw.account_url = Some(value(&name)?),
            "--token-file" => raw.token_file = Some(value(&name)?),
            "--cache-seconds" => raw.cache = Some(value(&name)?),
            other => return Err(ConfigError::UnknownOption(other.to_string())),
        }
    }
    let pick =
        |flag: Option<String>, var: &str| flag.or_else(|| lookup(var).filter(|v| !v.is_empty()));

    let listen_text = pick(raw.listen, env::LISTEN);
    let listen = match listen_text {
        None => DEFAULT_LISTEN,
        Some(t) => t
            .trim()
            .parse::<SocketAddr>()
            .map_err(|_| ConfigError::BadListen(t.clone()))?,
    };

    let mode = match pick(raw.mode, env::MODE).as_deref().map(str::trim) {
        None => return Err(ConfigError::NoMode),
        Some("everyone") => ModeConfig::Everyone,
        Some("allow-file") => ModeConfig::AllowFile(PathBuf::from(
            pick(raw.allow_file, env::ALLOW_FILE).ok_or(ConfigError::NoAllowFile)?,
        )),
        Some("account-service") => {
            let url = pick(raw.account_url, env::ACCOUNT_URL).ok_or(ConfigError::NoAccountUrl)?;
            let url = url.trim().to_string();
            let lower = url.to_ascii_lowercase();
            let rest = lower
                .strip_prefix("https://")
                .or_else(|| lower.strip_prefix("http://"));
            if rest.is_none_or(str::is_empty) || url.chars().any(char::is_whitespace) {
                return Err(ConfigError::BadAccountUrl(url));
            }
            ModeConfig::AccountService(url)
        }
        Some(other) => return Err(ConfigError::BadMode(other.to_string())),
    };

    let token = match pick(raw.token_file, env::TOKEN_FILE) {
        Some(path) => {
            let path = PathBuf::from(path);
            let text = std::fs::read_to_string(&path)
                .map_err(|source| ConfigError::TokenFile { path, source })?;
            Some(text.trim().to_string())
        }
        None => lookup(env::TOKEN).map(|t| t.trim().to_string()),
    };
    if let Some(t) = &token
        && (t.len() < MIN_TOKEN_LEN || !t.chars().all(|c| c.is_ascii_graphic()))
    {
        return Err(ConfigError::WeakToken);
    }

    let cache_ttl = match pick(raw.cache, env::CACHE_SECONDS) {
        None => Duration::from_secs(DEFAULT_CACHE_SECONDS),
        Some(t) => match t.trim().parse::<u64>() {
            Ok(n) if n <= MAX_CACHE_SECONDS => Duration::from_secs(n),
            _ => return Err(ConfigError::BadCache(t)),
        },
    };

    let config = Config {
        listen,
        mode,
        token,
        cache_ttl,
    };
    config.validate()?;
    Ok(Command::Run(config))
}

impl Config {
    /// A test-mode configuration on a free loopback port (tests and local runs).
    pub fn everyone_on_loopback() -> Self {
        Config {
            listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            mode: ModeConfig::Everyone,
            token: None,
            cache_ttl: Duration::from_secs(DEFAULT_CACHE_SECONDS),
        }
    }

    /// An allow-file configuration on a free loopback port.
    pub fn allow_file_on_loopback(path: impl Into<PathBuf>) -> Self {
        Config {
            mode: ModeConfig::AllowFile(path.into()),
            ..Self::everyone_on_loopback()
        }
    }

    /// Checks the rules that tie settings together.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let ip = self.listen.ip();
        if self.mode == ModeConfig::Everyone && !ip.is_loopback() {
            return Err(ConfigError::EveryoneNotLoopback(ip));
        }
        if !ip.is_loopback() && self.token.is_none() {
            return Err(ConfigError::PublicWithoutToken(ip));
        }
        if let Some(t) = &self.token
            && (t.len() < MIN_TOKEN_LEN || !t.chars().all(|c| c.is_ascii_graphic()))
        {
            return Err(ConfigError::WeakToken);
        }
        Ok(())
    }

    /// Builds the rule (opens the allow file, sets up the account-service cache).
    pub fn build_rule(&self) -> Result<Rule, ConfigError> {
        Ok(match &self.mode {
            ModeConfig::Everyone => Rule::Everyone,
            ModeConfig::AllowFile(path) => Rule::AllowFile(Arc::new(AllowFile::open(path)?)),
            ModeConfig::AccountService(url) => {
                Rule::AccountService(AccountService::new(url.clone(), self.cache_ttl))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }
    fn no_env(_: &str) -> Option<String> {
        None
    }
    fn run(list: &[&str]) -> Result<Config, ConfigError> {
        match parse_args(args(list), no_env)? {
            Command::Run(c) => Ok(c),
            other => panic!("expected a run command, got {other:?}"),
        }
    }

    #[test]
    fn defaults_and_modes() {
        let c = run(&["--mode", "everyone"]).unwrap();
        assert_eq!(c.listen, DEFAULT_LISTEN);
        assert_eq!(c.mode, ModeConfig::Everyone);
        assert_eq!(c.cache_ttl, Duration::from_secs(60));

        let c = run(&["--mode=allow-file", "--allow-file", "keys.txt"]).unwrap();
        assert_eq!(c.mode, ModeConfig::AllowFile("keys.txt".into()));

        let c = run(&[
            "--mode",
            "account-service",
            "--account-service-url",
            "https://a.example/x",
        ])
        .unwrap();
        assert_eq!(
            c.mode,
            ModeConfig::AccountService("https://a.example/x".into())
        );
    }

    #[test]
    fn environment_fills_in_and_options_win() {
        let env = |k: &str| match k {
            env::MODE => Some("allow-file".to_string()),
            env::ALLOW_FILE => Some("/etc/allow.txt".to_string()),
            env::LISTEN => Some("127.0.0.1:4000".to_string()),
            env::TOKEN => Some("0123456789abcdef0123".to_string()),
            _ => None,
        };
        let Command::Run(c) = parse_args(args(&["--listen", "127.0.0.1:5000"]), env).unwrap()
        else {
            panic!("expected run");
        };
        assert_eq!(c.listen.port(), 5000);
        assert_eq!(c.mode, ModeConfig::AllowFile("/etc/allow.txt".into()));
        assert_eq!(c.token.as_deref(), Some("0123456789abcdef0123"));
        // The token never shows in debug output.
        assert!(!format!("{c:?}").contains("0123456789abcdef0123"));
    }

    #[test]
    fn mistakes_are_plain_sentences() {
        let msg = |list: &[&str]| run(list).unwrap_err().to_string();
        assert_eq!(
            msg(&[]),
            "Choose a mode with --mode: everyone (tests only), allow-file or account-service."
        );
        assert_eq!(
            msg(&["--mode", "open"]),
            "\"open\" is not a mode. Use everyone (tests only), allow-file or account-service."
        );
        assert_eq!(
            msg(&["--mode", "allow-file"]),
            "The allow-file mode needs the allow file: add --allow-file <PATH>."
        );
        assert_eq!(
            msg(&[
                "--mode",
                "account-service",
                "--account-service-url",
                "ftp://x"
            ]),
            "\"ftp://x\" is not a web address. It must start with http:// or https://."
        );
        assert_eq!(msg(&["--listen"]), "--listen needs a value.");
        assert_eq!(
            msg(&["--bogus"]),
            "Unknown option --bogus. Run evani-link-access --help to see the options."
        );
        assert_eq!(
            msg(&["--mode", "everyone", "--listen", "0.0.0.0:3341"]),
            "Test mode (everyone) only listens on this computer: use 127.0.0.1 or ::1, not 0.0.0.0."
        );
        assert!(
            msg(&[
                "--mode",
                "allow-file",
                "--allow-file",
                "a",
                "--listen",
                "0.0.0.0:3341"
            ])
            .contains("needs a shared token")
        );
        assert_eq!(
            msg(&["--mode", "everyone", "--cache-seconds", "99999"]),
            "The cache time must be a whole number of seconds from 0 to 3600, not \"99999\"."
        );
        assert!(msg(&["--mode", "everyone", "--listen", "localhost"]).contains("Write it like"));
    }

    #[test]
    fn token_rules() {
        let dir = tempfile::tempdir().unwrap();
        let weak = dir.path().join("weak");
        std::fs::write(&weak, "short\n").unwrap();
        let err = run(&["--mode", "everyone", "--token-file", weak.to_str().unwrap()]).unwrap_err();
        assert!(matches!(err, ConfigError::WeakToken), "{err}");

        let good = dir.path().join("good");
        std::fs::write(&good, "  0123456789abcdef0123456789abcdef\n").unwrap();
        let c = run(&["--mode", "everyone", "--token-file", good.to_str().unwrap()]).unwrap();
        assert_eq!(c.token.as_deref(), Some("0123456789abcdef0123456789abcdef"));

        let err = run(&["--mode", "everyone", "--token-file", "/no/such/token"]).unwrap_err();
        assert!(err.to_string().starts_with("The token file "), "{err}");
    }

    #[test]
    fn help_version_and_check() {
        assert!(matches!(
            parse_args(args(&["--help"]), no_env).unwrap(),
            Command::Help
        ));
        assert!(matches!(
            parse_args(args(&["-V"]), no_env).unwrap(),
            Command::Version
        ));
        assert!(matches!(
            parse_args(args(&["--check-allow-file", "a.txt"]), no_env).unwrap(),
            Command::CheckAllowFile(p) if p == std::path::Path::new("a.txt")
        ));
    }
}
