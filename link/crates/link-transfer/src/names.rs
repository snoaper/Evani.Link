//! Arrival checks for the paths in a manifest (SPEC 6.4 "Manifest first", SPEC 9.1
//! and 9.2 "Files", SPEC 9.3 "Names both can hold"; BUILD-PLAN M6 "Manifest" and
//! acceptance check 1).
//!
//! A path in a manifest is relative, uses `/` between names, and is in Unicode NFC.
//! The receiver refuses the whole manifest, before any chunk moves, if a path:
//! is absolute or starts with a drive letter; contains `.` or `..` or an empty name;
//! contains a character Windows or macOS cannot hold (`< > : " \ | ? *` and control
//! characters); ends a name in a dot or a space; uses a name Windows keeps for itself
//! (`CON`, `PRN`, `AUX`, `NUL`, `COM0`-`COM9`, `LPT0`-`LPT9`, with any extension);
//! is too long or too deep; is not NFC; appears twice; differs from another path
//! only in capital letters on a receiver that ignores capitals; needs a name to be
//! both a file and a folder; or would make a full path longer than the receiver's
//! system allows.
//!
//! The character and reserved-name rules are the same on every computer, so a name
//! that arrives on a Mac can always go back to Windows (SPEC 9.3).

use std::collections::HashMap;

use link_proto::FileEntry;
use unicode_normalization::is_nfc;

/// Longest single name, in UTF-8 bytes (APFS allows 255 bytes, NTFS 255 UTF-16 units).
pub const MAX_NAME_BYTES: usize = 255;
/// Longest relative path in a manifest, in UTF-8 bytes.
pub const MAX_PATH_BYTES: usize = 1024;
/// Most names (folders and the file) in one path.
pub const MAX_DEPTH: usize = 64;
/// Longest full path on Windows when long paths are off (`MAX_PATH` less the end mark).
pub const WINDOWS_MAX_PATH: usize = 259;

/// Names Windows keeps for devices, whatever the extension (`NUL.txt` too).
const RESERVED: [&str; 28] = [
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "CONIN$",
    "CONOUT$",
    "COM0",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "COM\u{b9}",
    "COM\u{b2}",
    "COM\u{b3}",
    "LPT0",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
];
const RESERVED_MORE: [&str; 4] = ["LPT9", "LPT\u{b9}", "LPT\u{b2}", "LPT\u{b3}"];

/// What the receiving computer can hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameRules {
    /// Names that differ only in capital letters are the same file (Windows, and
    /// macOS by default).
    pub case_insensitive: bool,
    /// Longest full path (destination folder, a separator and the relative path)
    /// the receiver may create, if it is limited: UTF-16 units on Windows, UTF-8
    /// bytes elsewhere. `None`: no limit beyond [`MAX_PATH_BYTES`].
    pub max_full_path: Option<usize>,
}

impl NameRules {
    /// The strictest rules: what any Windows or Mac computer can hold. The sender
    /// checks its own manifest with these, so a problem shows before anything is sent.
    pub fn portable() -> Self {
        NameRules {
            case_insensitive: true,
            max_full_path: None,
        }
    }

    /// The rules of this computer (SPEC 9.1, 9.2).
    pub fn for_this_computer() -> Self {
        NameRules {
            case_insensitive: cfg!(any(windows, target_os = "macos")),
            max_full_path: full_path_limit(),
        }
    }
}

#[cfg(windows)]
fn full_path_limit() -> Option<usize> {
    if long_paths_enabled() {
        None
    } else {
        Some(WINDOWS_MAX_PATH)
    }
}

#[cfg(target_os = "macos")]
fn full_path_limit() -> Option<usize> {
    // PATH_MAX is 1024 bytes including the end mark.
    Some(1023)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn full_path_limit() -> Option<usize> {
    Some(4095)
}

/// Whether Windows has long paths switched on
/// (`HKLM\SYSTEM\CurrentControlSet\Control\FileSystem\LongPathsEnabled` = 1).
#[cfg(windows)]
pub fn long_paths_enabled() -> bool {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut value: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: the value buffer and its size are valid for the whole call, and the
    // value is a DWORD (RRF_RT_REG_DWORD), which fits the 4-byte buffer.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SYSTEM\\CurrentControlSet\\Control\\FileSystem"),
            w!("LongPathsEnabled"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    rc.is_ok() && value == 1
}

/// Length of a path in the units [`NameRules::max_full_path`] counts.
pub fn path_units(s: &str) -> usize {
    if cfg!(windows) {
        s.encode_utf16().count()
    } else {
        s.len()
    }
}

/// Why one path is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameProblem {
    Empty,
    TooLong,
    TooDeep,
    Absolute,
    DotSegment,
    EmptySegment,
    BadCharacter(char),
    /// The reserved stem as it was written (`con` in `con.txt`).
    Reserved(String),
    TrailingDotOrSpace,
    NameTooLong,
    NotNfc,
    Duplicate,
    /// The other path it clashes with.
    CaseClash(String),
    /// The other path that needs one of its names to be both a file and a folder.
    FileAndFolder(String),
    FullPathTooLong,
}

impl NameProblem {
    fn why(&self) -> String {
        match self {
            NameProblem::Empty => "its name is empty".into(),
            NameProblem::TooLong => {
                format!("its path is longer than {MAX_PATH_BYTES} bytes")
            }
            NameProblem::TooDeep => format!("it is more than {MAX_DEPTH} folders deep"),
            NameProblem::Absolute => {
                "it is a full path, and a transfer may only hold paths inside its own folder".into()
            }
            NameProblem::DotSegment => {
                "its path uses \".\" or \"..\", which could reach outside the transfer's folder"
                    .into()
            }
            NameProblem::EmptySegment => "its path has an empty folder name".into(),
            NameProblem::BadCharacter(c) if c.is_control() => {
                "its name has a control character, which Windows and macOS can't hold".into()
            }
            NameProblem::BadCharacter(c) => {
                format!("its name has the character {c}, which Windows can't hold in a name")
            }
            NameProblem::Reserved(stem) => {
                format!("\"{stem}\" is a name Windows keeps for itself")
            }
            NameProblem::TrailingDotOrSpace => {
                "a name in it ends in a dot or a space, which Windows can't hold".into()
            }
            NameProblem::NameTooLong => {
                format!("a name in it is longer than {MAX_NAME_BYTES} bytes")
            }
            NameProblem::NotNfc => {
                "its name is not in the standard Unicode form (NFC), so it could look the same \
                 but differ between Windows and macOS"
                    .into()
            }
            NameProblem::Duplicate => "it is in the transfer twice".into(),
            NameProblem::CaseClash(other) => format!(
                "it differs from {} only in capital letters, and names there ignore capitals",
                show(other)
            ),
            NameProblem::FileAndFolder(other) => format!(
                "it and {} would need the same name to be both a file and a folder",
                show(other)
            ),
            NameProblem::FullPathTooLong => {
                "its full path would be longer than the system there allows. Turn on long paths \
                 in Windows, or use shorter names"
                    .into()
            }
        }
    }
}

/// A refused path, with the plain sentence for the person who sent it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.sentence())]
pub struct NameError {
    /// The refused path, as it was in the manifest.
    pub path: String,
    pub problem: NameProblem,
    /// The name of the computer that can't hold it.
    pub receiver: String,
}

impl NameError {
    /// "Laptop B can't hold the name of the file "x/CON.txt": "CON" is a name Windows
    /// keeps for itself." (from the sentence table, [`crate::error::Reason::template`]).
    pub fn sentence(&self) -> String {
        self.reason().sentence(&crate::error::Words {
            receiver: self.receiver.clone(),
            file: show(&self.path),
            detail: self.problem.why(),
            ..Default::default()
        })
    }

    /// The typed reason (BUILD-PLAN M6, robustness 8): a path or a part of it too
    /// long is `path_too_long`; every other refusal is `invalid_name`.
    pub fn reason(&self) -> crate::error::Reason {
        match self.problem {
            NameProblem::TooLong
            | NameProblem::TooDeep
            | NameProblem::NameTooLong
            | NameProblem::FullPathTooLong => crate::error::Reason::PathTooLong,
            _ => crate::error::Reason::InvalidName,
        }
    }
}

/// A path quoted for a sentence: control characters escaped, very long ones shortened.
fn show(path: &str) -> String {
    let quoted = format!("{path:?}");
    let chars: Vec<char> = quoted.chars().collect();
    if chars.len() <= 120 {
        return quoted;
    }
    let head: String = chars[..70].iter().collect();
    let tail: String = chars[chars.len() - 40..].iter().collect();
    format!("{head}\u{2026}{tail}")
}

/// Checks one relative path on its own (no clash checks).
pub fn check_path(path: &str) -> Result<(), NameProblem> {
    if path.is_empty() {
        return Err(NameProblem::Empty);
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(NameProblem::TooLong);
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return Err(NameProblem::Absolute);
    }
    let b = path.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return Err(NameProblem::Absolute);
    }
    if !is_nfc(path) {
        return Err(NameProblem::NotNfc);
    }
    for (depth, name) in path.split('/').enumerate() {
        if depth >= MAX_DEPTH {
            return Err(NameProblem::TooDeep);
        }
        check_name(name)?;
    }
    Ok(())
}

/// Checks one name (a folder or the file).
fn check_name(name: &str) -> Result<(), NameProblem> {
    if name.is_empty() {
        return Err(NameProblem::EmptySegment);
    }
    if name == "." || name == ".." {
        return Err(NameProblem::DotSegment);
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(NameProblem::NameTooLong);
    }
    if let Some(c) = name
        .chars()
        .find(|&c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*'))
    {
        return Err(NameProblem::BadCharacter(c));
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(NameProblem::TrailingDotOrSpace);
    }
    // Windows ignores the extension and trailing spaces of the stem: "NUL .txt" is NUL.
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let upper = stem.to_uppercase();
    if RESERVED.contains(&upper.as_str()) || RESERVED_MORE.contains(&upper.as_str()) {
        return Err(NameProblem::Reserved(stem.to_string()));
    }
    Ok(())
}

/// Checks every path of a manifest for a receiver with `rules`. `receiver` is the
/// receiving computer's name, for the sentence. `dest_units` is the length of the
/// destination folder in [`path_units`] (0 when unknown).
pub fn check_manifest_names(
    files: &[FileEntry],
    rules: &NameRules,
    receiver: &str,
    dest_units: usize,
) -> Result<(), NameError> {
    let err = |path: &str, problem| NameError {
        path: path.to_string(),
        problem,
        receiver: receiver.to_string(),
    };
    let fold = |s: &str| {
        if rules.case_insensitive {
            s.to_lowercase()
        } else {
            s.to_string()
        }
    };
    // Folded path -> index of the file that has it, and of the first file under a folder.
    let mut files_seen: HashMap<String, usize> = HashMap::with_capacity(files.len());
    let mut folders_seen: HashMap<String, usize> = HashMap::new();
    for (i, f) in files.iter().enumerate() {
        check_path(&f.path).map_err(|p| err(&f.path, p))?;
        if let Some(max) = rules.max_full_path {
            let units = dest_units + 1 + path_units(&f.path);
            if units > max {
                return Err(err(&f.path, NameProblem::FullPathTooLong));
            }
        }
        let key = fold(&f.path);
        if let Some(&j) = files_seen.get(&key) {
            let problem = if files[j].path == f.path {
                NameProblem::Duplicate
            } else {
                NameProblem::CaseClash(files[j].path.clone())
            };
            return Err(err(&f.path, problem));
        }
        if let Some(&j) = folders_seen.get(&key) {
            return Err(err(
                &f.path,
                NameProblem::FileAndFolder(files[j].path.clone()),
            ));
        }
        for (pos, _) in key.match_indices('/') {
            let folder = &key[..pos];
            if let Some(&j) = files_seen.get(folder) {
                return Err(err(
                    &f.path,
                    NameProblem::FileAndFolder(files[j].path.clone()),
                ));
            }
            folders_seen.entry(folder.to_string()).or_insert(i);
        }
        files_seen.insert(key, i);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::path::{Component, Path};
    use unicode_normalization::UnicodeNormalization;

    fn entry(path: &str) -> FileEntry {
        FileEntry {
            path: path.to_string(),
            size: 0,
            mode: 0o644,
            blake3: [0; 32],
            chunks: vec![],
        }
    }

    fn entries(paths: &[&str]) -> Vec<FileEntry> {
        paths.iter().map(|p| entry(p)).collect()
    }

    #[test]
    fn plain_paths_pass() {
        for p in [
            "a.txt",
            "folder/sub/file.bin",
            "résumé.txt",
            "日本語/ファイル.png",
            ".hidden",
            "a..b",
            " leading space.txt",
            "COM10.txt",
            "CONSOLE",
            "nul_device.txt",
            "lpt.txt",
        ] {
            assert_eq!(check_path(p), Ok(()), "{p:?} should pass");
        }
    }

    #[test]
    fn absolute_paths_are_refused() {
        for p in [
            "/etc/passwd",
            "\\\\server\\share",
            "\\x",
            "C:x",
            "c:\\windows",
            "C:/x",
        ] {
            assert_eq!(check_path(p), Err(NameProblem::Absolute), "{p:?}");
        }
    }

    #[test]
    fn dot_segments_are_refused() {
        for p in ["..", "../x", "a/../b", "a/..", ".", "./a", "a/./b"] {
            assert_eq!(check_path(p), Err(NameProblem::DotSegment), "{p:?}");
        }
    }

    #[test]
    fn empty_names_are_refused() {
        assert_eq!(check_path(""), Err(NameProblem::Empty));
        for p in ["a//b", "a/", "a/b/"] {
            assert_eq!(check_path(p), Err(NameProblem::EmptySegment), "{p:?}");
        }
    }

    #[test]
    fn reserved_names_are_refused_with_any_extension_and_case() {
        for p in [
            "CON",
            "con",
            "Con.txt",
            "folder/NUL",
            "nul.tar.gz",
            "AUX.c",
            "prn",
            "COM1",
            "com9.log",
            "COM0",
            "LPT1",
            "lpt9.txt",
            "COM\u{b9}",
            "lpt\u{b2}.x",
            "CONIN$",
            "conout$.txt",
            "NUL .txt",
        ] {
            assert!(
                matches!(check_path(p), Err(NameProblem::Reserved(_))),
                "{p:?} should be refused as reserved, got {:?}",
                check_path(p)
            );
        }
    }

    #[test]
    fn bad_characters_and_trailing_dots_are_refused() {
        for p in [
            "a<b", "a>b", "ab:c", "a\"b", "a\\b", "a|b", "a?b", "a*b", "a\nb", "a\u{0}b", "a\u{7f}",
        ] {
            assert!(
                matches!(check_path(p), Err(NameProblem::BadCharacter(_))),
                "{p:?}"
            );
        }
        for p in ["x.", "x ", "dir./f", "dir /f", "..."] {
            assert_eq!(check_path(p), Err(NameProblem::TrailingDotOrSpace), "{p:?}");
        }
    }

    #[test]
    fn long_names_and_deep_paths_are_refused() {
        let long = "a".repeat(MAX_NAME_BYTES + 1);
        assert_eq!(check_path(&long), Err(NameProblem::NameTooLong));
        assert_eq!(check_path(&"a".repeat(MAX_NAME_BYTES)), Ok(()));
        // 128 two-byte letters fit in 255 bytes; 128 x 2 = 256 does not.
        assert_eq!(check_path(&"é".repeat(128)), Err(NameProblem::NameTooLong));
        let deep = vec!["d"; MAX_DEPTH + 1].join("/");
        assert_eq!(check_path(&deep), Err(NameProblem::TooDeep));
        assert_eq!(check_path(&vec!["d"; MAX_DEPTH].join("/")), Ok(()));
        let too_long = vec!["abcdefghij"; 100].join("/");
        assert_eq!(check_path(&too_long), Err(NameProblem::TooLong));
    }

    #[test]
    fn mixed_unicode_forms_are_refused() {
        let nfd: String = "re\u{301}sume\u{301}.txt".to_string();
        assert_eq!(check_path(&nfd), Err(NameProblem::NotNfc));
        let nfc: String = nfd.nfc().collect();
        assert_eq!(check_path(&nfc), Ok(()));
        // The same name in both forms in one manifest: the NFD one is refused.
        let files = entries(&[&nfc, &nfd]);
        let e = check_manifest_names(&files, &NameRules::portable(), "Laptop B", 0).unwrap_err();
        assert_eq!(e.problem, NameProblem::NotNfc);
        assert!(
            e.sentence().contains("standard Unicode form"),
            "{}",
            e.sentence()
        );
    }

    #[test]
    fn case_clashes_depend_on_the_receiver() {
        let files = entries(&["Readme.md", "README.md"]);
        let insensitive = NameRules {
            case_insensitive: true,
            max_full_path: None,
        };
        let sensitive = NameRules {
            case_insensitive: false,
            max_full_path: None,
        };
        let e = check_manifest_names(&files, &insensitive, "Laptop B", 0).unwrap_err();
        assert_eq!(e.problem, NameProblem::CaseClash("Readme.md".into()));
        assert_eq!(
            e.sentence(),
            "Laptop B can't hold the name of the file \"README.md\": it differs from \"Readme.md\" only in \
             capital letters, and names there ignore capitals."
        );
        assert_eq!(
            check_manifest_names(&files, &sensitive, "Laptop B", 0),
            Ok(())
        );
        // Non-ASCII capitals too.
        let files = entries(&["Ärger.txt", "ärger.txt"]);
        assert!(check_manifest_names(&files, &insensitive, "B", 0).is_err());
    }

    #[test]
    fn duplicates_and_file_folder_clashes_are_refused() {
        let files = entries(&["a/b.txt", "a/b.txt"]);
        let e = check_manifest_names(&files, &NameRules::portable(), "B", 0).unwrap_err();
        assert_eq!(e.problem, NameProblem::Duplicate);

        let files = entries(&["a", "a/b.txt"]);
        let e = check_manifest_names(&files, &NameRules::portable(), "B", 0).unwrap_err();
        assert_eq!(e.problem, NameProblem::FileAndFolder("a".into()));

        let files = entries(&["a/b.txt", "A"]);
        let e = check_manifest_names(&files, &NameRules::portable(), "B", 0).unwrap_err();
        assert_eq!(e.problem, NameProblem::FileAndFolder("a/b.txt".into()));
    }

    #[test]
    fn full_path_limit_counts_the_destination() {
        let rules = NameRules {
            case_insensitive: true,
            max_full_path: Some(WINDOWS_MAX_PATH),
        };
        let name = "f".repeat(100);
        let files = entries(&[&name]);
        assert_eq!(check_manifest_names(&files, &rules, "B", 150), Ok(()));
        let e = check_manifest_names(&files, &rules, "B", 160).unwrap_err();
        assert_eq!(e.problem, NameProblem::FullPathTooLong);
        assert!(e.sentence().contains("long paths"), "{}", e.sentence());
        assert_eq!(e.reason(), crate::error::Reason::PathTooLong);
    }

    #[test]
    fn sentences_name_the_receiver_and_the_file() {
        let files = entries(&["jobs/CON.txt"]);
        let e = check_manifest_names(&files, &NameRules::portable(), "Laptop B", 0).unwrap_err();
        assert_eq!(
            e.to_string(),
            "Laptop B can't hold the name of the file \"jobs/CON.txt\": \"CON\" is a name \
             Windows keeps for itself."
        );
        let files = entries(&["../../etc/passwd"]);
        let e = check_manifest_names(&files, &NameRules::portable(), "Laptop B", 0).unwrap_err();
        assert!(
            e.to_string().contains("outside the transfer's folder"),
            "{e}"
        );
    }

    #[test]
    fn this_computer_ignores_capitals_on_windows_and_mac() {
        let r = NameRules::for_this_computer();
        if cfg!(any(windows, target_os = "macos")) {
            assert!(r.case_insensitive);
        }
    }

    // ---- Property tests (BUILD-PLAN M6 acceptance check 1) ----

    /// A name made of characters every system can hold.
    fn safe_name() -> impl Strategy<Value = String> {
        "[a-zA-Z0-9_\\-]{1,12}(\\.[a-z0-9]{1,4})?|[äöüéæ日本語ç]{1,6}"
            .prop_filter("not reserved", |n| check_name(n).is_ok())
    }

    fn safe_path() -> impl Strategy<Value = String> {
        prop::collection::vec(safe_name(), 1..6).prop_map(|v| v.join("/"))
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// Every accepted path stays inside the destination folder when joined.
        #[test]
        fn accepted_paths_stay_inside(p in safe_path()) {
            prop_assert_eq!(check_path(&p), Ok(()));
            let base = Path::new("base");
            let joined = base.join(&p);
            prop_assert!(joined.starts_with(base));
            prop_assert!(joined.components().all(|c| matches!(c, Component::Normal(_))));
        }

        /// Any path with a ".." name is refused, wherever it is.
        #[test]
        fn dot_dot_anywhere_is_refused(
            before in prop::collection::vec(safe_name(), 0..4),
            after in prop::collection::vec(safe_name(), 0..4),
        ) {
            let mut parts = before.clone();
            parts.push("..".into());
            parts.extend(after);
            let p = parts.join("/");
            prop_assert_eq!(check_path(&p), Err(NameProblem::DotSegment));
        }

        /// A leading slash, backslash or drive letter is always refused.
        #[test]
        fn absolute_is_refused(p in safe_path(), drive in "[a-zA-Z]", kind in 0u8..3) {
            let abs = match kind {
                0 => format!("/{p}"),
                1 => format!("\\{p}"),
                _ => format!("{drive}:{p}"),
            };
            prop_assert_eq!(check_path(&abs), Err(NameProblem::Absolute));
        }

        /// Reserved names with any extension and any capitals are refused.
        #[test]
        fn reserved_any_case(
            idx in 0usize..RESERVED.len(),
            ext in "(\\.[a-z0-9]{1,4}){0,2}",
            flips in prop::collection::vec(any::<bool>(), 8),
        ) {
            let stem: String = RESERVED[idx]
                .chars()
                .zip(flips.iter().cycle())
                .map(|(c, &f)| if f { c.to_ascii_lowercase() } else { c })
                .collect();
            let p = format!("dir/{stem}{ext}");
            prop_assert!(matches!(check_path(&p), Err(NameProblem::Reserved(_))), "{}", p);
        }

        /// Two paths that differ only in capitals clash on a case-insensitive
        /// receiver and pass on a case-sensitive one.
        #[test]
        fn case_variants_clash(p in safe_path()) {
            let upper = p.to_uppercase();
            prop_assume!(upper != p && check_path(&upper).is_ok());
            let files = entries(&[&p, &upper]);
            let insensitive = NameRules { case_insensitive: true, max_full_path: None };
            let sensitive = NameRules { case_insensitive: false, max_full_path: None };
            prop_assert!(matches!(
                check_manifest_names(&files, &insensitive, "B", 0).map_err(|e| e.problem),
                Err(NameProblem::CaseClash(_))
            ));
            prop_assert_eq!(check_manifest_names(&files, &sensitive, "B", 0), Ok(()));
        }

        /// The decomposed (NFD) form of a name with accents is refused; its NFC form passes.
        #[test]
        fn nfd_is_refused(base in "[a-z]{0,5}", accented in "[éèüöåñç]{1,4}") {
            let nfc = format!("{base}{accented}.txt");
            let nfd: String = nfc.nfd().collect();
            prop_assert_eq!(check_path(&nfc), Ok(()));
            prop_assert_eq!(check_path(&nfd), Err(NameProblem::NotNfc));
        }

        /// Arbitrary input never panics, and whatever passes stays inside.
        #[test]
        fn arbitrary_input_is_safe(p in any::<String>()) {
            if check_path(&p).is_ok() {
                let base = Path::new("base");
                let joined = base.join(&p);
                prop_assert!(joined.starts_with(base));
                prop_assert!(joined.components().skip(1).all(|c| matches!(c, Component::Normal(_))));
                prop_assert!(p.split('/').all(|n| n != ".." && n != "."));
            }
        }
    }
}
