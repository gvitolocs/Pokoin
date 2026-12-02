//! Keyed hashes for every identifying value that leaves the database or the
//! Cloudflare API. HMAC-SHA256 truncated to 16 hex characters: 64 bits is far
//! past what a week of visitors needs, and a short key keeps the CSVs readable.

use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::salt::Salt;

pub const KEY_CHARS: usize = 16;
pub const USER_PREFIX: &str = "u_";

fn key(salt: &Salt, value: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(&salt.0).expect("HMAC takes a key of any length");
    mac.update(value.as_bytes());
    hex::encode(&mac.finalize().into_bytes())[..KEY_CHARS].to_string()
}

/// The visitor key that replaces a Cloudflare `clientIP`.
pub fn visitor_key(salt: &Salt, ip: &str) -> String {
    key(salt, ip)
}

/// The account key that replaces a uid column. `None` stays `None`: hashing an
/// absent uid would invent one anonymous customer out of every unknown row.
pub fn user_key(salt: &Salt, uid: &str) -> String {
    format!("{USER_PREFIX}{}", key(salt, uid))
}
