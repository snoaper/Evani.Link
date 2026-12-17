//! BUILD-PLAN M9a acceptance check 3 [PC]: no release secret key is ever inside
//! `link/`. This test walks the whole `link/` tree (sources, docs, scripts and the
//! build output in `target/`) and fails if any file holds a minisign secret key,
//! recognised two ways:
//!
//! 1. the first line is minisign's secret key header, `untrusted comment: ...
//!    secret key` (the `minisign` tool and this repository's tool write
//!    `minisign encrypted secret key`; the `minisign` crate's default is
//!    `rsign encrypted secret key`), but not a signature's
//!    (`signature from ... secret key`);
//! 2. anywhere in the file, a base64 run that decodes to the 158-byte minisign
//!    secret key layout (`Ed`, then a KDF tag, then `B2`), so a key pasted into
//!    a source file or a test fixture is found too.
//!
//! Files are read up to 1 MiB. Inside build output folders (`target/`), which
//! hold tens of thousands of compiler files, only files up to 8 KiB are read (a
//! secret key file is about 350 bytes), and the compiler's own bookkeeping is
//! skipped: the `incremental/` and `.fingerprint/` folders and object, library,
//! dependency and debug files (`.o .d .rlib .rmeta .pdb .exe .dll .lib .exp`).
//! Everything a test or a person writes there (for example `target/tmp/`) is
//! still read. Links are not followed, so the walk never leaves the tree.

use std::path::{Path, PathBuf};

/// Largest file read outside build output.
const MAX_SOURCE_FILE: u64 = 1024 * 1024;
/// Largest file read inside a `target/` folder.
const MAX_BUILD_OUTPUT_FILE: u64 = 8 * 1024;
/// Compiler bookkeeping folders inside `target/`, never written by tests.
const COMPILER_FOLDERS: &[&str] = &["incremental", ".fingerprint"];
/// Compiler output file types inside `target/`.
const COMPILER_FILE_TYPES: &[&str] =
    &["o", "d", "rlib", "rmeta", "pdb", "exe", "dll", "lib", "exp"];
const SECRET_KEY_BYTES: usize = 158;
/// Base64 length of 158 bytes.
const SECRET_KEY_BASE64_LEN: usize = 212;

fn is_base64_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')
}

fn is_secret_key_base64(run: &[u8]) -> bool {
    matches!(
        data_encoding::BASE64.decode(run),
        Ok(bytes) if bytes.len() == SECRET_KEY_BYTES && &bytes[0..2] == b"Ed" && &bytes[4..6] == b"B2"
    )
}

/// Why `content` looks like a minisign secret key, if it does.
fn secret_key_evidence(content: &[u8]) -> Option<&'static str> {
    let head = &content[..content.len().min(512)];
    let first_end = head.iter().position(|&b| b == b'\n').unwrap_or(head.len());
    let first = String::from_utf8_lossy(&head[..first_end])
        .trim_start_matches('\u{feff}')
        .trim()
        .to_ascii_lowercase();
    if first.starts_with("untrusted comment:")
        && first.contains("secret key")
        && !first.contains("signature")
    {
        return Some("its first line is a minisign secret key header");
    }
    let mut run = 0usize;
    for (i, &b) in content.iter().enumerate() {
        if is_base64_byte(b) {
            run += 1;
            continue;
        }
        if run == SECRET_KEY_BASE64_LEN && is_secret_key_base64(&content[i - run..i]) {
            return Some("it holds a base64 minisign secret key");
        }
        run = 0;
    }
    if run == SECRET_KEY_BASE64_LEN && is_secret_key_base64(&content[content.len() - run..]) {
        return Some("it holds a base64 minisign secret key");
    }
    None
}

#[derive(Default)]
struct Walk {
    scanned: usize,
    not_read_large: usize,
    compiler_files: usize,
    unreadable: usize,
    findings: Vec<(PathBuf, &'static str)>,
}

fn walk(dir: &Path, in_build_output: bool, out: &mut Walk) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        out.unreadable += 1;
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Another build may be writing or deleting files in target/ right now:
        // a file that vanishes or is locked is counted, not fatal.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            out.unreadable += 1;
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if meta.is_dir() {
            if in_build_output && COMPILER_FOLDERS.contains(&name.as_ref()) {
                out.compiler_files += 1;
                continue;
            }
            let build_output = in_build_output || name == "target";
            walk(&path, build_output, out);
            continue;
        }
        let compiler_file = name.rsplit_once('.').is_some_and(|(_, ext)| {
            COMPILER_FILE_TYPES.contains(&ext.to_ascii_lowercase().as_str())
        });
        if in_build_output && compiler_file {
            out.compiler_files += 1;
            continue;
        }
        let limit = if in_build_output {
            MAX_BUILD_OUTPUT_FILE
        } else {
            MAX_SOURCE_FILE
        };
        if meta.len() > limit {
            out.not_read_large += 1;
            continue;
        }
        match std::fs::read(&path) {
            Ok(content) => {
                out.scanned += 1;
                if let Some(why) = secret_key_evidence(&content) {
                    out.findings.push((path, why));
                }
            }
            Err(_) => out.unreadable += 1,
        }
    }
}

#[test]
fn pc3_no_minisign_secret_key_file_anywhere_in_the_link_tree() {
    let link = std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("find the link/ folder");
    assert!(link.join("Cargo.toml").is_file() && link.join("crates").is_dir());
    let started = std::time::Instant::now();
    let mut result = Walk::default();
    walk(&link, false, &mut result);
    println!(
        "Scanned {} files under {} in {:.1} s ({} larger files and {} compiler files or folders not read, {} unreadable).",
        result.scanned,
        link.display(),
        started.elapsed().as_secs_f64(),
        result.not_read_large,
        result.compiler_files,
        result.unreadable
    );
    assert!(
        result.scanned > 20,
        "the walk found too few files to be real"
    );
    if !result.findings.is_empty() {
        let list: Vec<String> = result
            .findings
            .iter()
            .map(|(p, why)| format!("  {} ({why})", p.display()))
            .collect();
        panic!(
            "A release secret key must never be inside link/. Move these files out of the repository:\n{}",
            list.join("\n")
        );
    }
}

#[test]
fn the_scanner_recognises_real_secret_keys() {
    // Keys made in memory only; nothing is written to disk.
    let encrypted = minisign::KeyPair::generate_encrypted_keypair(Some("a test passphrase".into()))
        .unwrap()
        .sk
        .to_box(Some(link_release::SECRET_KEY_COMMENT))
        .unwrap()
        .into_string();
    assert_eq!(
        secret_key_evidence(encrypted.as_bytes()),
        Some("its first line is a minisign secret key header")
    );

    let plain = minisign::KeyPair::generate_unencrypted_keypair()
        .unwrap()
        .sk
        .to_box(None)
        .unwrap()
        .into_string();
    assert!(secret_key_evidence(plain.as_bytes()).is_some());

    // With the comment line changed, the key body alone still gives it away,
    // even pasted into the middle of a source file, or at the very end.
    let body = encrypted.lines().nth(1).unwrap();
    let pasted = format!("fn main() {{\n    let k = \"{body}\";\n}}\n");
    assert_eq!(
        secret_key_evidence(pasted.as_bytes()),
        Some("it holds a base64 minisign secret key")
    );
    let at_end = format!("untrusted comment: renamed\n{body}");
    assert_eq!(
        secret_key_evidence(at_end.as_bytes()),
        Some("it holds a base64 minisign secret key")
    );

    // Public keys, signatures (whose default comment also says "secret key")
    // and this repository's sources are not keys.
    let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
    let public = pair.pk.to_box().unwrap().into_string();
    assert_eq!(secret_key_evidence(public.as_bytes()), None);
    let sig = minisign::sign(Some(&pair.pk), &pair.sk, &b"x"[..], None, None)
        .unwrap()
        .into_string();
    assert!(sig.starts_with("untrusted comment: signature from rsign secret key"));
    assert_eq!(secret_key_evidence(sig.as_bytes()), None);
    assert_eq!(
        secret_key_evidence(include_bytes!("no_secret_keys_in_link_tree.rs")),
        None
    );
    assert_eq!(
        secret_key_evidence(include_bytes!("../../link-update/keys/current.pub")),
        None
    );
    assert_eq!(
        secret_key_evidence(include_bytes!("../../link-update/keys/next.pub")),
        None
    );
}
