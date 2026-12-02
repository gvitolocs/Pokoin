//! Keyed hashes for every identifying value that leaves the database or the
//! Cloudflare API. HMAC-SHA256 truncated to 16 hex characters: 64 bits is far
//! past what a week of visitors needs, and a short key keeps the CSVs readable.

use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::salt::Salt;

pub const KEY_CHARS: usize = 16;
pub const USER_PREFIX: &str = "u_";

fn key(salt: &Salt, value: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(&salt.0).expect("HMAC takes a key of any length");
    mac.update(value.as_bytes());
    hex::encode(mac.finalize().into_bytes())[..KEY_CHARS].to_string()
}

/// The visitor key that replaces a Cloudflare `clientIP`. An IPv6 address is keyed on its
/// /64: the interface identifier below it rotates, so the whole address would name a new
/// visitor every day while the prefix is the same connection.
pub fn visitor_key(salt: &Salt, ip: &str) -> String {
    key(salt, &network_of(ip))
}

fn network_of(ip: &str) -> String {
    let trimmed = ip.trim();
    match trimmed.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(six)) => {
            let bytes = six.octets();
            let mut prefix = [0u8; 8];
            prefix.copy_from_slice(&bytes[..8]);
            std::net::Ipv6Addr::from(prefix).to_string()
        }
        Ok(parsed) => parsed.to_string(),
        Err(_) => trimmed.to_string(),
    }
}

/// A value that is already one of this tool's account keys: the prefix plus exactly the
/// hex this crate writes. Anything else is raw and gets keyed.
pub fn is_keyed(text: &str) -> bool {
    let Some(rest) = text.strip_prefix(USER_PREFIX) else {
        return false;
    };
    rest.len() == KEY_CHARS
        && rest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// The account key that replaces a uid column. `None` stays `None`: hashing an
/// absent uid would invent one anonymous customer out of every unknown row.
pub fn user_key(salt: &Salt, uid: &str) -> String {
    format!("{USER_PREFIX}{}", key(salt, uid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::salt::SALT_LEN;

    fn salt(first: u8) -> Salt {
        Salt({
            let mut bytes = [0u8; SALT_LEN];
            bytes[0] = first;
            bytes
        })
    }

    #[test]
    fn a_key_is_short_lowercase_hex() {
        let key = visitor_key(&salt(1), "203.0.113.9");
        assert_eq!(key.len(), KEY_CHARS);
        assert!(
            key.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase()),
            "{key}"
        );
        assert!(visitor_key(&salt(1), "2001:db8::42")
            .chars()
            .all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn an_ipv6_visitor_is_keyed_on_its_network_not_its_interface() {
        // One /64 hands a single connection every address below it, and the interface
        // identifier rotates: the whole address would name a new visitor every day.
        let salt = salt(5);
        assert_eq!(
            visitor_key(&salt, "2001:db8:1:2:1111:2222:3333:4444"),
            visitor_key(&salt, "2001:db8:1:2:aaaa:bbbb:cccc:dddd"),
        );
        assert_eq!(
            visitor_key(&salt, "2001:0DB8:0001:0002::9"),
            visitor_key(&salt, "2001:db8:1:2:aaaa:bbbb:cccc:dddd"),
        );
        assert_ne!(
            visitor_key(&salt, "2001:db8:1:2::1"),
            visitor_key(&salt, "2001:db8:1:3::1")
        );
        // v4 has no such split; only the whitespace of the header is ignored
        assert_eq!(
            visitor_key(&salt, " 198.51.100.4 "),
            visitor_key(&salt, "198.51.100.4")
        );
        assert_ne!(
            visitor_key(&salt, "198.51.100.4"),
            visitor_key(&salt, "198.51.100.5")
        );
    }

    #[test]
    fn only_this_tools_own_key_counts_as_already_keyed() {
        let key = user_key(&salt(6), "made-up-uid");
        assert_eq!(key.len(), USER_PREFIX.len() + KEY_CHARS);
        assert!(is_keyed(&key), "{key}");
        assert!(!is_keyed(&key.to_uppercase()), "case is part of the shape");
        for not in [
            "",
            "u_",
            &format!("u_{}", "a".repeat(KEY_CHARS - 1)),
            &format!("u_{}", "a".repeat(KEY_CHARS + 1)),
            &format!("v_{}", "a".repeat(KEY_CHARS)),
            &format!("u_{}", "g".repeat(KEY_CHARS)),
            &visitor_key(&salt(6), "198.51.100.4"),
            "A1b2C3d4E5f6G7h8I9j0K1l2M3n4",
        ] {
            assert!(!is_keyed(not), "{not:?} read as keyed");
        }
    }

    #[test]
    fn the_same_input_and_salt_always_give_the_same_key() {
        let one = visitor_key(&salt(7), "198.51.100.4");
        let two = visitor_key(&salt(7), "198.51.100.4");
        assert_eq!(one, two, "a visitor must be followable across days");
        assert_eq!(user_key(&salt(7), "abc123"), user_key(&salt(7), "abc123"));
    }

    #[test]
    fn a_different_salt_gives_a_different_key() {
        assert_ne!(
            visitor_key(&salt(1), "198.51.100.4"),
            visitor_key(&salt(2), "198.51.100.4")
        );
        assert_ne!(user_key(&salt(1), "uid"), user_key(&salt(2), "uid"));
    }

    #[test]
    fn a_key_holds_nothing_of_the_value_it_came_from() {
        let ip = "192.0.2.123";
        let uid = "Xy7qS0b9RkT2uW4eA6iO8pL1n";
        for key in [visitor_key(&salt(3), ip), user_key(&salt(3), uid)] {
            for part in ["192", "123", "Xy7", "L1n"] {
                assert!(!key.contains(part), "{key} leaks {part:?}");
            }
        }
    }

    #[test]
    fn an_account_key_is_marked_so_it_is_never_mistaken_for_an_ip_key() {
        let key = user_key(&salt(9), "00000000-0000-4000-8000-000000000000");
        assert!(key.starts_with(USER_PREFIX), "{key}");
        assert_eq!(key.len(), USER_PREFIX.len() + KEY_CHARS);
        // the same value under the two names is not the same string
        assert_ne!(
            key,
            visitor_key(&salt(9), "00000000-0000-4000-8000-000000000000")
        );
    }

    #[test]
    fn different_values_do_not_collide_on_16_hex_characters() {
        let salt = salt(11);
        let keys = (0..20_000)
            .map(|index| visitor_key(&salt, &format!("10.0.{}.{}", index / 256, index % 256)))
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(keys.len(), 20_000);
    }
}
