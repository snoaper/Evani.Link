//! The owner's release tool, `evani-link-release` (BUILD-PLAN M9a; D6 for the
//! real keys).
//!
//! - [`keygen`]: a passphrase-protected minisign (Ed25519) release key, made only
//!   outside every code folder; prints the public key.
//! - [`sign_release`]: hashes the release files (size, BLAKE3, SHA-256), writes
//!   the canonical manifest of SPEC 3.4, its minisign signature (trusted comment
//!   `evani-link-release version=<v> channel=<c>`) and a readable copy.
//! - [`verify_release`]: checks a manifest's signature and every file it names,
//!   with the agent's own verifier (`link-update`).
//!
//! Only this tool links the `minisign` crate (signing, secret keys); the agent
//! verifies with `minisign-verify` and never holds secret-key code.

pub mod check;
pub mod error;
pub mod keygen;
pub mod location;
pub mod sign;

pub use check::{PubKeySource, VerifyOutcome, load_key_ring, verify_release};
pub use error::ReleaseError;
pub use keygen::{
    KeygenOutcome, MIN_PASSPHRASE_CHARS, PASSPHRASE_ENV, PUBLIC_KEY_FILE, SECRET_KEY_COMMENT,
    SECRET_KEY_FILE, check_new_passphrase, keygen, load_secret_key, passphrase_from_env,
};
pub use location::{check_key_folder, display_path};
pub use sign::{
    ArtifactSpec, Discovery, FILE_NAME_PATTERNS, SignOptions, SignOutcome, classify_file_name,
    discover_artifacts, parse_artifact_flag, sign_manifest, sign_release,
};
