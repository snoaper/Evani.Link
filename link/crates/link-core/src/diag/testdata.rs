//! Test files: make one, hash one, and check a received file name.

use std::{
    fs::File,
    io::{self, BufWriter, Read, Write},
    path::Path,
};

/// Writes `size` bytes of repeatable pseudo-random data to `path` (BLAKE3 in
/// extendable-output mode, seeded by `seed`) and returns the file's hash.
/// Random-looking bytes keep any compression on the way from hiding a fault.
pub fn generate(path: &Path, size: u64, seed: &str) -> io::Result<blake3::Hash> {
    let mut xof = blake3::Hasher::new_derive_key("evani-link spike test data")
        .update(seed.as_bytes())
        .finalize_xof();
    let mut out = BufWriter::with_capacity(1 << 20, File::create(path)?);
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut left = size;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        xof.fill(&mut buf[..n]);
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])?;
        left -= n as u64;
    }
    out.flush()?;
    out.get_ref().sync_all()?;
    Ok(hasher.finalize())
}

/// Size and BLAKE3 hash of a file, read back from disk.
pub fn hash_file(path: &Path) -> io::Result<(u64, blake3::Hash)> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, hasher.finalize()))
}

/// Async wrapper so hashing a big file does not block the network task.
pub async fn hash_file_async(path: &Path) -> io::Result<(u64, blake3::Hash)> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || hash_file(&path))
        .await
        .map_err(io::Error::other)?
}

/// Checks a file name sent by the other computer before it is used: a plain
/// name only, no folders, nothing Windows or macOS cannot hold (SPEC 6.4, 9.1).
pub fn safe_file_name(name: &str) -> Result<&str, String> {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let bad = |why: &str| Err(format!("refused the file name {name:?}: {why}"));
    if name.is_empty() || name.len() > 200 {
        return bad("empty or too long");
    }
    if name == "." || name == ".." {
        return bad("not a file name");
    }
    if name.chars().any(|c| {
        c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return bad("it contains a character Windows or macOS cannot hold in a name");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return bad("Windows cannot hold a name ending in a dot or space");
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        return bad("it is a reserved name on Windows");
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        // Inside the project: $EVANI_LINK_TEST_DIR, or this crate's target folder.
        let dir = std::env::var_os("EVANI_LINK_TEST_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp"))
            .join("unit");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn generate_is_repeatable_and_hash_matches() {
        let a = tmp("a.bin");
        let b = tmp("b.bin");
        let ha = generate(&a, 3 * 1024 * 1024 + 17, "seed").unwrap();
        let hb = generate(&b, 3 * 1024 * 1024 + 17, "seed").unwrap();
        assert_eq!(ha, hb);
        assert_eq!(hash_file(&a).unwrap(), (3 * 1024 * 1024 + 17, ha));
        let hc = generate(&b, 3 * 1024 * 1024 + 17, "other seed").unwrap();
        assert_ne!(ha, hc);
        let _ = std::fs::remove_file(a);
        let _ = std::fs::remove_file(b);
    }

    #[test]
    fn file_names() {
        assert!(safe_file_name("evani-link-test-8MiB.bin").is_ok());
        assert!(safe_file_name("résumé.txt").is_ok());
        for bad in [
            "", ".", "..", "../x", "a/b", "a\\b", "C:x", "con", "NUL.txt", "lpt1", "x.", "x ",
            "a\nb", "a?b",
        ] {
            assert!(safe_file_name(bad).is_err(), "{bad:?} should be refused");
        }
    }
}
