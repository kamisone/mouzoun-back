//! Review link tokens: 32 random bytes (URL-safe), stored only as their SHA-256.

pub fn new_token() -> String {
    crate::services::accounts::tokens::random_token()
}

pub fn hash(token: &str) -> Vec<u8> {
    crate::services::accounts::tokens::sha256(token)
}

/// A plausible token (43 URL-safe characters): anything else is refused before any lookup.
pub fn well_formed(token: &str) -> bool {
    token.len() == 43
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Salted hash of a client IP for abuse checks (never the IP itself); purged with the
/// technical retention period.
pub fn ip_hash(secret: &str, ip: std::net::IpAddr) -> Vec<u8> {
    crate::services::accounts::tokens::sha256(&format!("mouzoun:review-ip:{secret}:{ip}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_well_formed_and_hashed() {
        let t = new_token();
        assert!(well_formed(&t));
        assert!(!well_formed("short"));
        assert!(!well_formed(&format!("{}!", &t[..42])));
        assert_eq!(hash(&t).len(), 32);
        assert_ne!(hash(&t), hash(&new_token()));
    }
}
