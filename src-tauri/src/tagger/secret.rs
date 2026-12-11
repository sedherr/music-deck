//! Discogs personal access token in the OS credential store (Windows Credential Manager /
//! macOS Keychain / Secret Service). Never written to `config.json`, never logged.

const SERVICE: &str = "com.sdh.musicdeck";
const DISCOGS_ACCOUNT: &str = "discogs-personal-access-token";

fn entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, DISCOGS_ACCOUNT).map_err(|e| format!("credential store unavailable: {e}"))
}

/// Returns the stored token, or `None` when unset or the store is unavailable.
pub fn discogs_token() -> Option<String> {
    entry()
        .ok()?
        .get_password()
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// Trims and checks a pasted token: empty (= remove) or 8–200 printable ASCII characters.
pub fn validate_token(token: &str) -> Result<String, String> {
    let t = token.trim();
    if t.is_empty() {
        return Ok(String::new());
    }
    if t.len() < 8 || t.len() > 200 || !t.chars().all(|c| c.is_ascii_graphic()) {
        return Err("That does not look like a Discogs personal access token".into());
    }
    Ok(t.to_string())
}

pub fn set_discogs_token(token: &str) -> Result<(), String> {
    let t = validate_token(token)?;
    if t.is_empty() {
        return clear_discogs_token();
    }
    entry()?
        .set_password(&t)
        .map_err(|e| format!("could not save token to the credential store: {e}"))
}

pub fn clear_discogs_token() -> Result<(), String> {
    match entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("could not remove token from the credential store: {e}")),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn token_validation_rejects_short_spaced_and_non_ascii() {
        assert_eq!(super::validate_token("  ").unwrap(), "");
        assert!(super::validate_token("abc").is_err());
        assert!(super::validate_token("abcd efgh ijkl").is_err());
        assert!(super::validate_token("abcdéfghijkl").is_err());
        assert_eq!(super::validate_token(" AbCdEfGh12345 ").unwrap(), "AbCdEfGh12345");
    }
}
