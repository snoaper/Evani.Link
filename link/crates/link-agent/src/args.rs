//! The agent's command line (BUILD-PLAN M3 "main.rs").

use std::{ffi::OsString, path::PathBuf, time::Duration};

/// What `evani-link-agent --help` prints.
pub const USAGE: &str = "\
Evani.Link background agent

Usage: evani-link-agent [options]

Options:
  --config-dir <folder>    Use this settings folder instead of this user's own
                           (also EVANI_LINK_CONFIG_DIR). Logs, cache and jobs go inside it.
  --autostart              Started at sign-in by the start-up entry.
  --foreground             Also write the log to this console.
  --simulate-sleep <secs>  Test hook: act as if the computer slept for <secs> seconds
                           (1 to 3600) shortly after start. The computer stays awake.
  --version                Print the version.
  --help                   Print this help.
";

/// The parsed command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentArgs {
    pub config_dir: Option<PathBuf>,
    pub autostart: bool,
    pub foreground: bool,
    pub simulate_sleep: Option<Duration>,
    pub help: bool,
    pub version: bool,
}

/// A command-line mistake, as a plain sentence.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArgsError {
    #[error("The option {0} needs a value after it.")]
    MissingValue(String),
    #[error("--simulate-sleep needs a whole number of seconds from 1 to 3600.")]
    BadSeconds,
    #[error("The agent doesn't know the option {0}. Use --help to see the options.")]
    Unknown(String),
    #[error("The option {0} was given twice.")]
    Twice(String),
}

/// Parses the arguments after the program name. Accepts `--opt value` and
/// `--opt=value`.
pub fn parse<I, S>(args: I) -> Result<AgentArgs, ArgsError>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut out = AgentArgs::default();
    let mut it = args.into_iter().map(Into::into);
    while let Some(raw) = it.next() {
        let text = raw.to_string_lossy().into_owned();
        let (name, inline) = match text.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(OsString::from(v))),
            _ => (text.clone(), None),
        };
        let mut value = |name: &str| -> Result<OsString, ArgsError> {
            inline
                .clone()
                .or_else(|| it.next())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| ArgsError::MissingValue(name.to_string()))
        };
        match name.as_str() {
            "--config-dir" => {
                if out.config_dir.is_some() {
                    return Err(ArgsError::Twice(name));
                }
                out.config_dir = Some(PathBuf::from(value("--config-dir")?));
            }
            "--simulate-sleep" => {
                if out.simulate_sleep.is_some() {
                    return Err(ArgsError::Twice(name));
                }
                let v = value("--simulate-sleep")?;
                let secs: u64 = v
                    .to_str()
                    .and_then(|s| s.trim().parse().ok())
                    .ok_or(ArgsError::BadSeconds)?;
                if !(1..=3600).contains(&secs) {
                    return Err(ArgsError::BadSeconds);
                }
                out.simulate_sleep = Some(Duration::from_secs(secs));
            }
            "--autostart" if inline.is_none() => out.autostart = true,
            "--foreground" if inline.is_none() => out.foreground = true,
            "--version" | "-V" if inline.is_none() => out.version = true,
            "--help" | "-h" if inline.is_none() => out.help = true,
            _ => return Err(ArgsError::Unknown(text)),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_flag_parses() {
        let a = parse([
            "--config-dir",
            "C:\\a b",
            "--autostart",
            "--foreground",
            "--simulate-sleep=5",
        ])
        .unwrap();
        assert_eq!(a.config_dir, Some(PathBuf::from("C:\\a b")));
        assert!(a.autostart && a.foreground && !a.help && !a.version);
        assert_eq!(a.simulate_sleep, Some(Duration::from_secs(5)));
        assert_eq!(parse(Vec::<String>::new()).unwrap(), AgentArgs::default());
        assert!(parse(["--help"]).unwrap().help);
        assert!(parse(["--version"]).unwrap().version);
    }

    #[test]
    fn mistakes_are_plain_sentences() {
        assert_eq!(
            parse(["--config-dir"]).unwrap_err().to_string(),
            "The option --config-dir needs a value after it."
        );
        assert_eq!(
            parse(["--simulate-sleep", "0"]).unwrap_err(),
            ArgsError::BadSeconds
        );
        assert_eq!(
            parse(["--simulate-sleep", "x"]).unwrap_err(),
            ArgsError::BadSeconds
        );
        assert_eq!(
            parse(["--simulate-sleep", "99999"]).unwrap_err(),
            ArgsError::BadSeconds
        );
        assert_eq!(
            parse(["--purge"]).unwrap_err().to_string(),
            "The agent doesn't know the option --purge. Use --help to see the options."
        );
        assert!(matches!(
            parse(["--autostart=yes"]).unwrap_err(),
            ArgsError::Unknown(_)
        ));
        assert!(matches!(
            parse(["--config-dir", "a", "--config-dir=b"]).unwrap_err(),
            ArgsError::Twice(_)
        ));
    }
}
