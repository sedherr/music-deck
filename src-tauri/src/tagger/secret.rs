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

pub fn set_discogs_token(token: &str) -> Result<(), String> {
    let t = token.trim();
    if t.is_empty() {
        return clear_discogs_token();
    }
    if t.len() > 200 || t.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("That does not look like a Discogs personal access token".into());
    }
    entry()?
        .set_password(t)
        .map_err(|e| format!("could not save token to the credential store: {e}"))
}

pub fn clear_discogs_token() -> Result<(), String> {
    match entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("could not remove token from the credential store: {e}")),
    }
}
