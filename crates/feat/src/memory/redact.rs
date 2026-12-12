//! Secret detection for memory writes.
//!
//! A model proposing a fact cannot be trusted to leave credentials out, so
//! every candidate passes through here before it reaches a file. A hit drops
//! the whole entry: silently rewriting a fact into something different is
//! worse than dropping it, because the rewritten text would look reliable.

use super::SkipItem;

/// Patterns that mean "never store this line". Kept as plain substrings rather
/// than a regex: the check runs on every candidate and must be cheap and
/// obvious, and a false positive only loses one candidate.
const SECRET_MARKERS: &[&str] = &[
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "authorization: bearer",
    "password=",
    "passwd=",
    "secret=",
    "private_key",
    "-----begin ",
    "sk-",
    "ghp_",
    "github_pat_",
    "xoxb-",
    "bot token",
];

/// Why a candidate was refused, for the audit `skip` list.
pub fn refusal_reason(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    for marker in SECRET_MARKERS {
        if lower.contains(marker) {
            return Some(format!("contains a credential-like marker ({marker})"));
        }
    }
    // A long hex/base64-looking run next to a key name is usually a token even
    // without a known prefix. Require both to avoid dropping ordinary hashes
    // discussed in a security session.
    if let Some(index) = lower.find("token") {
        let tail = &lower[index..];
        if tail.chars().filter(|c| c.is_ascii_alphanumeric()).count() > 40 {
            return Some("long token-like value next to 'token'".to_string());
        }
    }
    None
}

/// Drops entries containing secrets, recording why for `/memory pending` audit.
pub fn filter_skips(items: &mut Vec<String>, skip: &mut Vec<SkipItem>) {
    let mut kept = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        match refusal_reason(&item) {
            Some(reason) => skip.push(SkipItem { what: item, reason }),
            None => kept.push(item),
        }
    }
    *items = kept;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catches_common_credential_shapes() {
        for text in [
            "the API key is sk-abcdefghijklmnopqrstuvwxyz",
            "export PASSWORD=hunter2 for the test DB",
            "Authorization: Bearer eyJhbGciOi...",
            "-----BEGIN RSA PRIVATE KEY-----",
            "GH_TOKEN=ghp_1234567890abcdefghijklmnopqrstuvwxyz",
        ] {
            assert!(refusal_reason(text).is_some(), "missed: {text}");
        }
    }

    #[test]
    fn keeps_ordinary_facts() {
        for text in [
            "tests run with cargo test --lib",
            "the token budget is 128k",
            "md5 of the fixture changed after the fix",
        ] {
            assert!(refusal_reason(text).is_none(), "false positive: {text}");
        }
    }

    #[test]
    fn filter_records_reason_and_keeps_the_rest() {
        let mut items = vec![
            "safe fact".to_string(),
            "password=secret123".to_string(),
        ];
        let mut skip = Vec::new();
        filter_skips(&mut items, &mut skip);
        assert_eq!(items, vec!["safe fact"]);
        assert_eq!(skip.len(), 1);
        assert!(skip[0].reason.contains("credential"));
    }
}
