//! Device keys as the relay sends them.
//!
//! iroh-relay 1.4.1 (`src/main.rs`, `http_access_check_inner`) puts the connecting
//! endpoint's public key in the `X-Iroh-Endpoint-Id` header as 64 lowercase hex
//! characters (`EndpointId`'s `Display`). The allow file uses the same form, so a
//! key copied from `evani-link` output or from a relay log line works as it is.

use std::fmt;

/// Length of a device key (an Ed25519 public key) in bytes.
pub const KEY_LEN: usize = 32;

/// One computer's public device key (SPEC 2.1). Public by design; still never
/// logged in full at info level (SPEC 7.4).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceKey([u8; KEY_LEN]);

/// Why some text is not a device key. Plain sentences: these reach the operator.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("A device key is 64 hexadecimal characters, but this one has {0}.")]
    WrongLength(usize),
    #[error("A device key may only contain the characters 0-9 and a-f.")]
    NotHex,
}

impl DeviceKey {
    /// Wraps raw key bytes.
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        DeviceKey(bytes)
    }

    /// The raw key bytes.
    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }

    /// Parses the 64-character hex form. Upper case is accepted too; surrounding
    /// spaces are ignored.
    pub fn parse(text: &str) -> Result<Self, KeyError> {
        let text = text.trim();
        if text.len() != KEY_LEN * 2 {
            return Err(KeyError::WrongLength(text.chars().count()));
        }
        let mut out = [0u8; KEY_LEN];
        hex::decode_to_slice(text, &mut out).map_err(|_| KeyError::NotHex)?;
        Ok(DeviceKey(out))
    }

    /// The first 5 bytes in hex, the same short form iroh uses (`fmt_short`). Only
    /// for debug-level logs.
    pub fn short(&self) -> String {
        hex::encode(&self.0[..5])
    }
}

impl fmt::Display for DeviceKey {
    /// The full 64-character lowercase hex form.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for DeviceKey {
    /// Debug output shows only the short form, so a stray `{:?}` cannot put a full
    /// key into a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceKey({}…)", self.short())
    }
}

impl std::str::FromStr for DeviceKey {
    type Err = KeyError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        DeviceKey::parse(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: &str = "6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b";

    #[test]
    fn parses_the_relay_header_form_and_prints_it_back() {
        let k = DeviceKey::parse(K).unwrap();
        assert_eq!(k.to_string(), K);
        assert_eq!(k.short(), "6b86b273ff");
        assert_eq!(DeviceKey::parse(&K.to_uppercase()).unwrap(), k);
        assert_eq!(DeviceKey::parse(&format!("  {K}\t")).unwrap(), k);
    }

    #[test]
    fn debug_never_shows_the_full_key() {
        let k = DeviceKey::parse(K).unwrap();
        let d = format!("{k:?}");
        assert!(!d.contains(K));
        assert!(d.contains("6b86b273ff"));
    }

    #[test]
    fn rejects_bad_keys_with_plain_messages() {
        assert_eq!(DeviceKey::parse("abc"), Err(KeyError::WrongLength(3)));
        let bad = format!("{}zz", &K[..62]);
        assert_eq!(DeviceKey::parse(&bad), Err(KeyError::NotHex));
        assert_eq!(
            DeviceKey::parse("").unwrap_err().to_string(),
            "A device key is 64 hexadecimal characters, but this one has 0."
        );
        // Multi-byte input must not panic on slicing.
        let wide = "é".repeat(32);
        assert!(DeviceKey::parse(&wide).is_err());
    }
}
