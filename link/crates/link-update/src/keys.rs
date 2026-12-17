//! Release public keys.
//!
//! SPEC 7.2: the Evani release key is built into the app and cannot be changed by
//! a peer or a service. BUILD-PLAN M9a and D6: two public keys are built in, the
//! "current" key and a "next" key whose secret half stays offline, so a lost
//! current key can be replaced; a manifest signed by either is accepted.
//!
//! The built-in keys are the files `keys/current.pub` and `keys/next.pub` (minisign
//! public key format). Until the D6 key ceremony they are placeholders: their
//! secret halves were never kept, so nothing can be signed for them and no update
//! is ever accepted. `keys/README.md` says how to replace them.

use std::fmt;

/// Name of the built-in key that signs releases now.
pub const CURRENT: &str = "current";
/// Name of the built-in replacement key; its secret half stays offline (D6).
pub const NEXT: &str = "next";

const CURRENT_PUB: &str = include_str!("../keys/current.pub");
const NEXT_PUB: &str = include_str!("../keys/next.pub");

/// A public key file whose comment line contains this word is a placeholder.
pub const PLACEHOLDER_MARK: &str = "PLACEHOLDER";

/// Largest public key text accepted (a minisign `.pub` file is about 200 bytes).
const MAX_KEY_TEXT: usize = 2048;

/// Length of a decoded minisign public key: algorithm (2), key ID (8), Ed25519 key (32).
const PUBLIC_KEY_BYTES: usize = 42;
/// Length of a decoded minisign secret key, used only to recognise one by mistake.
pub(crate) const SECRET_KEY_BYTES: usize = 158;

/// A public key that cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error(
        "The release public key \"{name}\" could not be read. It should be a minisign public key."
    )]
    Unreadable { name: String },
    #[error(
        "\"{name}\" is a secret release key, not a public key. Keep secret keys offline and give the matching .pub file instead."
    )]
    IsSecretKey { name: String },
}

/// One public key a manifest signature may come from.
#[derive(Clone)]
pub struct TrustedKey {
    name: String,
    key: minisign_verify::PublicKey,
    key_id: u64,
    placeholder: bool,
}

impl fmt::Debug for TrustedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustedKey")
            .field("name", &self.name)
            .field("key_id", &self.key_id())
            .field("placeholder", &self.placeholder)
            .finish()
    }
}

impl TrustedKey {
    /// Reads the text of a minisign `.pub` file (an `untrusted comment:` line, then
    /// the key in base64), or a bare base64 key line.
    pub fn from_public_key_text(name: &str, text: &str) -> Result<Self, KeyError> {
        let unreadable = || KeyError::Unreadable { name: name.into() };
        if text.len() > MAX_KEY_TEXT {
            return Err(unreadable());
        }
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        let first = lines.next().ok_or_else(unreadable)?;
        let (comment, base64) = if first.starts_with("untrusted comment:") {
            (Some(first), lines.next().ok_or_else(unreadable)?)
        } else {
            (None, first)
        };
        let mut key = Self::from_base64(name, base64)?;
        key.placeholder = comment.is_some_and(|c| c.contains(PLACEHOLDER_MARK));
        Ok(key)
    }

    /// Reads a bare base64 minisign public key (the second line of a `.pub` file).
    pub fn from_base64(name: &str, base64: &str) -> Result<Self, KeyError> {
        let unreadable = || KeyError::Unreadable { name: name.into() };
        let base64 = base64.trim();
        let bytes = data_encoding::BASE64
            .decode(base64.as_bytes())
            .map_err(|_| unreadable())?;
        if bytes.len() == SECRET_KEY_BYTES {
            return Err(KeyError::IsSecretKey { name: name.into() });
        }
        if bytes.len() != PUBLIC_KEY_BYTES || &bytes[0..2] != b"Ed" {
            return Err(unreadable());
        }
        let key_id = read_key_id(&bytes[2..10]).ok_or_else(unreadable)?;
        let key = minisign_verify::PublicKey::from_base64(base64).map_err(|_| unreadable())?;
        Ok(TrustedKey {
            name: name.into(),
            key,
            key_id,
            placeholder: false,
        })
    }

    /// The name used in messages and logs ("current", "next", or a file name).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The minisign key ID as 16 upper-case hex digits, as `minisign` prints it.
    pub fn key_id(&self) -> String {
        format_key_id(self.key_id)
    }

    /// True for a placeholder key (its secret half was never kept, BUILD-PLAN M9a).
    pub fn is_placeholder(&self) -> bool {
        self.placeholder
    }

    pub(crate) fn raw_key_id(&self) -> u64 {
        self.key_id
    }

    pub(crate) fn public_key(&self) -> &minisign_verify::PublicKey {
        &self.key
    }
}

/// The keys a manifest may be signed by. A manifest signed by any one of them is
/// accepted.
#[derive(Clone, Debug, Default)]
pub struct KeyRing {
    keys: Vec<TrustedKey>,
}

impl KeyRing {
    /// A ring of explicit keys (tests, the release tool's `--pubkey`).
    pub fn new(keys: Vec<TrustedKey>) -> Self {
        KeyRing { keys }
    }

    /// The two keys built into this build: "current" and "next" (D6).
    pub fn built_in() -> Result<Self, KeyError> {
        Ok(KeyRing {
            keys: vec![
                TrustedKey::from_public_key_text(CURRENT, CURRENT_PUB)?,
                TrustedKey::from_public_key_text(NEXT, NEXT_PUB)?,
            ],
        })
    }

    pub fn keys(&self) -> &[TrustedKey] {
        &self.keys
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The key with this minisign key ID (16 hex digits, any case), if any.
    pub fn find_by_key_id(&self, key_id: &str) -> Option<&TrustedKey> {
        let wanted = u64::from_str_radix(key_id.trim(), 16).ok()?;
        self.keys.iter().find(|k| k.key_id == wanted)
    }

    /// True when every key is a placeholder: such a build can never accept an
    /// update. M14's release check must see `false` here.
    pub fn all_placeholders(&self) -> bool {
        !self.keys.is_empty() && self.keys.iter().all(|k| k.placeholder)
    }
}

/// Reads the little-endian key ID that minisign keeps in keys and signatures.
pub(crate) fn read_key_id(bytes: &[u8]) -> Option<u64> {
    let arr: [u8; 8] = bytes.get(0..8)?.try_into().ok()?;
    Some(u64::from_le_bytes(arr))
}

pub(crate) fn format_key_id(id: u64) -> String {
    format!("{id:016X}")
}

/// The key ID named inside a minisign signature text, if it can be read. Used
/// only to say which unknown key signed something; it is never trusted.
pub(crate) fn signature_key_id(signature: &str) -> Option<String> {
    let line = signature.lines().nth(1)?.trim();
    let bytes = data_encoding::BASE64.decode(line.as_bytes()).ok()?;
    read_key_id(bytes.get(2..10)?).map(format_key_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_ring_has_current_and_next() {
        let ring = KeyRing::built_in().expect("built-in keys parse");
        let names: Vec<&str> = ring.keys().iter().map(|k| k.name()).collect();
        assert_eq!(names, [CURRENT, NEXT]);
        assert_ne!(ring.keys()[0].key_id(), ring.keys()[1].key_id());
        assert_eq!(ring.keys()[0].key_id().len(), 16);
    }

    #[test]
    fn built_in_keys_are_marked_placeholders_until_the_d6_ceremony() {
        // When the real keys go in at the D6 ceremony, this test is changed to
        // expect `false` (BUILD-PLAN M14 check 5).
        let ring = KeyRing::built_in().unwrap();
        assert!(ring.keys().iter().all(TrustedKey::is_placeholder));
        assert!(ring.all_placeholders());
    }

    #[test]
    fn key_id_matches_the_comment_of_the_pub_file() {
        let ring = KeyRing::built_in().unwrap();
        assert!(CURRENT_PUB.contains(&ring.keys()[0].key_id()));
        assert!(NEXT_PUB.contains(&ring.keys()[1].key_id()));
        let found = ring.find_by_key_id(&ring.keys()[1].key_id().to_lowercase());
        assert_eq!(found.map(TrustedKey::name), Some(NEXT));
        assert!(ring.find_by_key_id("not hex").is_none());
    }

    #[test]
    fn bare_base64_line_is_accepted() {
        let line = CURRENT_PUB.lines().nth(1).unwrap();
        let key = TrustedKey::from_base64("x", line).unwrap();
        assert!(!key.is_placeholder());
        let key = TrustedKey::from_public_key_text("x", line).unwrap();
        assert_eq!(
            key.key_id(),
            KeyRing::built_in().unwrap().keys()[0].key_id()
        );
    }

    #[test]
    fn garbage_keys_are_refused_with_a_sentence() {
        for bad in [
            "",
            "untrusted comment: only a comment",
            "not base64 !!!",
            "RWQ=",
            &"A".repeat(5000),
        ] {
            let err = TrustedKey::from_public_key_text("bad", bad).unwrap_err();
            assert!(
                err.to_string()
                    .starts_with("The release public key \"bad\"")
            );
        }
    }

    #[test]
    fn a_secret_key_given_as_public_key_is_named_as_such() {
        // 158 bytes with the minisign secret key layout: "Ed", "Sc", "B2", ...
        let mut bytes = vec![0u8; SECRET_KEY_BYTES];
        bytes[0..6].copy_from_slice(b"EdScB2");
        let b64 = data_encoding::BASE64.encode(&bytes);
        let err = TrustedKey::from_base64("oops", &b64).unwrap_err();
        assert!(matches!(err, KeyError::IsSecretKey { .. }));
        assert!(err.to_string().contains("is a secret release key"));
    }
}
