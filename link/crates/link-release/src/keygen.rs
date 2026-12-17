//! `evani-link-release keygen`: makes a release key pair (BUILD-PLAN M9a, D6).
//!
//! The secret key is minisign's passphrase-protected format (Ed25519, scrypt), so
//! the standard `minisign` tool can read it too. It is written only outside every
//! code folder ([`check_key_folder`](crate::location::check_key_folder)), never
//! over an existing key, and checked by reading it back with the passphrase.
//! The public key is printed and written beside it; at the D6 ceremony it goes
//! into `link/crates/link-update/keys/current.pub` (or `next.pub`).

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use minisign::{KeyPair, PublicKey, SecretKey};

use crate::error::ReleaseError;
use crate::location::{check_key_folder, display_path};

/// File name of the secret key in the `--out` folder.
pub const SECRET_KEY_FILE: &str = "evani-link-release.key";
/// File name of the public key in the `--out` folder.
pub const PUBLIC_KEY_FILE: &str = "evani-link-release.pub";
/// First-line comment of the secret key file, the same as the `minisign` tool's.
pub const SECRET_KEY_COMMENT: &str = "minisign encrypted secret key";
/// Shortest passphrase accepted when a key is made.
pub const MIN_PASSPHRASE_CHARS: usize = 12;
/// The environment variable a script or test may use instead of the prompt.
pub const PASSPHRASE_ENV: &str = "EVANI_RELEASE_PASSPHRASE";

/// What `keygen` made.
#[derive(Debug, Clone)]
pub struct KeygenOutcome {
    pub secret_key_path: PathBuf,
    pub public_key_path: PathBuf,
    /// The public key file's text: a comment line, then the key in base64.
    pub public_key_text: String,
    /// The public key alone, in base64 (the line that goes into a `.pub` file).
    pub public_key_base64: String,
    /// The key ID, 16 upper-case hex digits.
    pub key_id: String,
}

/// The passphrase from [`PASSPHRASE_ENV`], when it is set and not empty.
pub fn passphrase_from_env() -> Option<String> {
    std::env::var(PASSPHRASE_ENV).ok().filter(|p| !p.is_empty())
}

/// Refuses a passphrase shorter than [`MIN_PASSPHRASE_CHARS`].
pub fn check_new_passphrase(passphrase: &str) -> Result<(), ReleaseError> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(ReleaseError::PassphraseTooShort {
            min: MIN_PASSPHRASE_CHARS,
        });
    }
    Ok(())
}

/// Makes a new release key pair in `out_dir` (created if needed).
pub fn keygen(out_dir: &Path, passphrase: &str) -> Result<KeygenOutcome, ReleaseError> {
    check_new_passphrase(passphrase)?;
    let dir = check_key_folder(out_dir)?;
    let secret_key_path = dir.join(SECRET_KEY_FILE);
    let public_key_path = dir.join(PUBLIC_KEY_FILE);
    for path in [&secret_key_path, &public_key_path] {
        if path.exists() {
            return Err(ReleaseError::KeyExists {
                path: display_path(path),
            });
        }
    }
    std::fs::create_dir_all(&dir).map_err(|e| ReleaseError::io("make the folder", &dir, e))?;

    let pair = KeyPair::generate_encrypted_keypair(Some(passphrase.to_string())).map_err(|e| {
        ReleaseError::Signing {
            detail: format!("the key could not be made ({e})"),
        }
    })?;
    let public_key_text = public_key_text(&pair.pk)?;
    let secret_box =
        pair.sk
            .to_box(Some(SECRET_KEY_COMMENT))
            .map_err(|e| ReleaseError::Signing {
                detail: format!("the key could not be written out ({e})"),
            })?;

    write_new_file(&public_key_path, public_key_text.as_bytes(), false)?;
    if let Err(e) = write_new_file(&secret_key_path, &secret_box.to_bytes(), true) {
        let _ = std::fs::remove_file(&public_key_path);
        return Err(e);
    }

    // Read the key back with the passphrase, so a key that cannot be opened is
    // noticed now and not on release day.
    // (`pair.sk` is the encrypted form; the opened key must name the public key's ID.)
    let reread = load_secret_key(&secret_key_path, passphrase)?;
    if reread.keynum() != pair.pk.keynum() {
        return Err(ReleaseError::NotASecretKey {
            path: display_path(&secret_key_path),
        });
    }

    let public_key_base64 = pair.pk.to_base64();
    let key_id = link_update::TrustedKey::from_base64("new", &public_key_base64)?.key_id();
    Ok(KeygenOutcome {
        secret_key_path,
        public_key_path,
        public_key_text,
        public_key_base64,
        key_id,
    })
}

/// Opens a passphrase-protected secret key.
pub fn load_secret_key(path: &Path, passphrase: &str) -> Result<SecretKey, ReleaseError> {
    let text = std::fs::read_to_string(path).map_err(|e| ReleaseError::io("read", path, e))?;
    let shown = || display_path(path);
    // minisign reports a wrong passphrase as a failed checksum ("Wrong password").
    SecretKey::from_box(text.into(), Some(passphrase.to_string())).map_err(|e| {
        let words = e.to_string().to_ascii_lowercase();
        if words.contains("wrong password") {
            ReleaseError::WrongPassphrase { path: shown() }
        } else {
            ReleaseError::NotASecretKey { path: shown() }
        }
    })
}

/// The public half of a secret key.
pub fn public_key_of(secret: &SecretKey) -> Result<PublicKey, ReleaseError> {
    PublicKey::from_secret_key(secret).map_err(|e| ReleaseError::Signing {
        detail: format!("the public key could not be worked out ({e})"),
    })
}

fn public_key_text(pk: &PublicKey) -> Result<String, ReleaseError> {
    pk.to_box()
        .map(|b| b.into_string())
        .map_err(|e| ReleaseError::Signing {
            detail: format!("the public key could not be written out ({e})"),
        })
}

/// Writes a file that must not exist yet. Secret files are readable by their
/// owner only on macOS; on Windows they inherit the folder's access list.
fn write_new_file(path: &Path, bytes: &[u8], secret: bool) -> Result<(), ReleaseError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if secret {
            options.mode(0o600);
        }
    }
    #[cfg(not(unix))]
    let _ = secret;
    let mut file = options.open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            ReleaseError::KeyExists {
                path: display_path(path),
            }
        } else {
            ReleaseError::io("write", path, e)
        }
    })?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| ReleaseError::io("write", path, e))
}
