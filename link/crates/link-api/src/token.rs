//! The API token (BUILD-PLAN M4 "Token"): 32 random bytes, stored as 64 hex
//! characters in `<settings folder>/api-token`, readable by this user only
//! (Windows: a protected access list with one entry for the current user;
//! macOS: mode 0600). Sent as `Authorization: Bearer <hex>`.
//!
//! The agent makes the file on first start and keeps it while it is valid, so
//! a client that read it once keeps working across agent restarts.
//!
//! Scoped tokens (BUILD-PLAN M15, Evani.App later): the server accepts extra
//! tokens with a [`TokenScope`]; a `read_only` token may call `GET` routes only.

use std::fmt;
use std::path::Path;

use crate::error::{ClientError, ServerError};
use crate::sys;

/// File name of the token inside the settings folder.
pub const TOKEN_FILE: &str = "api-token";

/// File name of the scope-`app` token (0.6.0): Evani.App's sync client uses it,
/// so it may carry app messages and files but not pair, unpair or change settings.
pub const APP_TOKEN_FILE: &str = "api-token-app";

/// One API token. `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiToken([u8; 32]);

impl fmt::Debug for ApiToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiToken(hidden)")
    }
}

impl ApiToken {
    /// 32 bytes from the system's random source.
    pub fn generate() -> std::io::Result<Self> {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(ApiToken(b))
    }

    /// Reads 64 hex characters (surrounding white space ignored).
    pub fn from_hex(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.len() != 64 || !s.is_ascii() {
            return None;
        }
        let mut b = [0u8; 32];
        for (i, out) in b.iter_mut().enumerate() {
            *out = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(ApiToken(b))
    }

    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Compares in constant time, so the answer time says nothing about how
    /// much of a guess was right.
    pub fn matches(&self, other: &ApiToken) -> bool {
        let mut diff = 0u8;
        for (a, b) in self.0.iter().zip(other.0.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

/// What a token may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenScope {
    /// Every route (the `api-token` file).
    Full,
    /// `GET` routes only, including `/v1/events`.
    ReadOnly,
    /// `/v1/app/*`, `GET /v1/peers`, `GET /v1/status` and `GET /v1/events` only
    /// (the `api-token-app` file).
    App,
}

/// Server side: reads a valid token from the settings folder, or makes a new
/// one. Either way the file is set back to "this user only".
pub fn load_or_create(settings_dir: &Path) -> Result<ApiToken, ServerError> {
    load_or_create_file(settings_dir, TOKEN_FILE)
}

/// As [`load_or_create`], for a token file with another name ([`APP_TOKEN_FILE`]).
pub fn load_or_create_file(settings_dir: &Path, name: &str) -> Result<ApiToken, ServerError> {
    let path = settings_dir.join(name);
    let err = |detail: String| ServerError::Token {
        path: path.display().to_string(),
        detail,
    };
    if let Ok(text) = std::fs::read_to_string(&path)
        && let Some(t) = ApiToken::from_hex(&text)
    {
        sys::restrict_to_user(&path).map_err(|e| err(e.to_string()))?;
        return Ok(t);
    }
    let t = ApiToken::generate().map_err(|e| err(e.to_string()))?;
    sys::write_user_only_file(&path, format!("{}\n", t.to_hex()).as_bytes())
        .map_err(|e| err(e.to_string()))?;
    Ok(t)
}

/// Client side: reads the token from the settings folder.
pub fn read(settings_dir: &Path) -> Result<ApiToken, ClientError> {
    read_file(settings_dir, TOKEN_FILE)
}

/// Client side: reads a token file with another name ([`APP_TOKEN_FILE`]).
pub fn read_file(settings_dir: &Path, name: &str) -> Result<ApiToken, ClientError> {
    let path = settings_dir.join(name);
    let missing = || ClientError::TokenMissing {
        path: path.display().to_string(),
    };
    let text = std::fs::read_to_string(&path).map_err(|_| missing())?;
    ApiToken::from_hex(&text).ok_or_else(missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip_and_compare() {
        let t = ApiToken::generate().unwrap();
        let back = ApiToken::from_hex(&format!("  {}\n", t.to_hex())).unwrap();
        assert!(t.matches(&back));
        assert!(!t.matches(&ApiToken::generate().unwrap()));
        assert!(ApiToken::from_hex("abc").is_none());
        assert!(ApiToken::from_hex(&"zz".repeat(32)).is_none());
        assert_eq!(format!("{t:?}"), "ApiToken(hidden)");
    }
}
