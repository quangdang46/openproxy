//! Dashboard password hashing — bcrypt, mirroring `bcryptjs`
//! (`genSalt(10)` + `hash` for settings password rotation,
//! `compare` for login/current-password verification).

/// `bcrypt.hash(password, await bcrypt.genSalt(10))` → `$2b$10$…` string.
/// bcryptjs truncates input at 72 bytes; the Rust `bcrypt` crate does
/// the same internally (cost 10 = the JS `genSalt(10)`).
pub fn hash_password(password: &str) -> Result<String, String> {
    bcrypt::hash(password, 10).map_err(|e| e.to_string())
}

/// `bcrypt.compare(password, hash)` — false on any parse/verify error,
/// matching bcryptjs returning false for malformed hashes.
pub fn verify_password(password: &str, hash: &str) -> bool {
    bcrypt::verify(password, hash).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_roundtrip_and_reject() {
        let h = hash_password("correct horse battery staple").unwrap();
        assert!(h.starts_with("$2b$10$"), "hash prefix: {h}");
        assert!(verify_password("correct horse battery staple", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password(
            "correct horse battery staple",
            "not-a-hash"
        ));
        assert!(!verify_password("correct horse battery staple", ""));
    }
}
