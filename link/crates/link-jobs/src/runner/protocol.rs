//! The job host's line protocol (BUILD-PLAN M7, `evani-link-jobhost`).
//!
//! The job host prints one message per line on standard output, each starting with
//! `#evani `. Any other line, from the job host or from another tool, is a log line
//! (unless the job type reads it itself, e.g. Blender's "Saved:" lines).
//!
//! ```text
//! #evani progress <0..=1000> [note]     how far the job is, in thousandths
//! #evani log <text>                     a log line
//! #evani summary <text>                 one sentence about the result
//! #evani pid <pid> <role>               a process the job started (diagnostics)
//! #evani version <version>              the job host's version (tool check)
//! ```
//!
//! Text never spans lines: the writers replace line breaks with spaces.

/// Start of every protocol line.
pub const PREFIX: &str = "#evani ";

/// One parsed protocol line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostLine<'a> {
    Progress { permille: u16, note: &'a str },
    Log(&'a str),
    Summary(&'a str),
    Pid { pid: u32, role: &'a str },
    Version(&'a str),
}

/// Parse a line. `None` when it is not a well-formed protocol line.
pub fn parse(line: &str) -> Option<HostLine<'_>> {
    let rest = line.strip_prefix(PREFIX)?;
    let (word, tail) = match rest.split_once(' ') {
        Some((w, t)) => (w, t),
        None => (rest, ""),
    };
    match word {
        "progress" => {
            let (num, note) = match tail.split_once(' ') {
                Some((n, note)) => (n, note),
                None => (tail, ""),
            };
            let permille: u32 = num.parse().ok()?;
            Some(HostLine::Progress {
                permille: permille.min(1000) as u16,
                note,
            })
        }
        "log" => Some(HostLine::Log(tail)),
        "summary" => Some(HostLine::Summary(tail)),
        "pid" => {
            let (num, role) = match tail.split_once(' ') {
                Some((n, r)) => (n, r),
                None => (tail, ""),
            };
            Some(HostLine::Pid {
                pid: num.parse().ok()?,
                role,
            })
        }
        "version" => Some(HostLine::Version(tail.trim())),
        _ => None,
    }
}

fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect()
}

/// `#evani progress ...`
pub fn progress(permille: u16, note: &str) -> String {
    format!("{PREFIX}progress {} {}", permille.min(1000), one_line(note))
}
/// `#evani log ...`
pub fn log(text: &str) -> String {
    format!("{PREFIX}log {}", one_line(text))
}
/// `#evani summary ...`
pub fn summary(text: &str) -> String {
    format!("{PREFIX}summary {}", one_line(text))
}
/// `#evani pid ...`
pub fn pid(pid: u32, role: &str) -> String {
    format!("{PREFIX}pid {pid} {}", one_line(role))
}
/// `#evani version ...`
pub fn version(v: &str) -> String {
    format!("{PREFIX}version {}", one_line(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_lines_parse_back() {
        assert_eq!(
            parse(&progress(250, "file 2\nof 8")),
            Some(HostLine::Progress {
                permille: 250,
                note: "file 2 of 8"
            })
        );
        assert_eq!(
            parse(&progress(5000, "")).map(|l| match l {
                HostLine::Progress { permille, .. } => permille,
                _ => 0,
            }),
            Some(1000)
        );
        assert_eq!(parse(&log("a\r\nb")), Some(HostLine::Log("a  b")));
        assert_eq!(parse(&summary("done")), Some(HostLine::Summary("done")));
        assert_eq!(
            parse(&pid(42, "grandchild")),
            Some(HostLine::Pid {
                pid: 42,
                role: "grandchild"
            })
        );
        assert_eq!(parse(&version("0.2.0")), Some(HostLine::Version("0.2.0")));
    }

    #[test]
    fn other_lines_are_not_protocol() {
        for l in [
            "",
            "hello",
            "#evani",
            "#evani nonsense 1",
            "#evani progress x",
            "#evani pid -1 x",
            " #evani log x",
        ] {
            assert_eq!(parse(l), None, "{l:?}");
        }
    }
}
