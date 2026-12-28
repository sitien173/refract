//! The deny list for the title and the reason of a new entry. A pattern list cannot find every secret, so it is the
//! second line of defence.

use std::sync::LazyLock;

use regex::Regex;

use super::MemoryError;

static RULES: LazyLock<[(&str, Regex); 5]> = LazyLock::new(|| {
    [
        (
            "private key",
            r"-----BEGIN[A-Z0-9 ]*PRIVATE KEY( BLOCK)?-----",
        ),
        // A prefix counts at the start of a word only, so that `task-list` passes.
        (
            "token prefix",
            r"(^|[^\p{L}\p{N}])(sk-|ghp_|github_pat_|gho_|xoxb-|xoxp-|AKIA|ASIA|AIza)",
        ),
        ("bearer credential", r"Bearer\s+[A-Za-z0-9._~+/=-]{16,}"),
        (
            "email address",
            r"[\p{L}\p{N}._%+-]+@[\p{L}\p{N}-]+(\.[\p{L}\p{N}-]+)*\.\p{L}{2,}",
        ),
        // Hex is a subset of the Base64 alphabet.
        ("long encoded run", r"[A-Za-z0-9+/]{32,}"),
    ]
    .map(|(name, pattern)| (name, Regex::new(pattern).expect("a valid pattern")))
});

/// Refuse `text` that matches a rule. The error names the rule only.
pub(crate) fn check(text: &str) -> Result<(), MemoryError> {
    match RULES.iter().find(|(_, pattern)| pattern.is_match(text)) {
        Some((name, _)) => Err(MemoryError::Privacy(name)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(rule: &str, secret: &str) {
        let text = format!("note {secret} end");
        let error = check(&text).expect_err(secret);
        assert!(
            matches!(error, MemoryError::Privacy(name) if name == rule),
            "{error}"
        );
        let message = format!("{error} {error:?}");
        assert!(
            message.contains(rule) && !message.contains(secret),
            "{message}"
        );
    }

    #[test]
    fn a_private_key_block_is_refused() {
        for kind in ["", "RSA ", "OPENSSH "] {
            refused("private key", &format!("-----BEGIN {kind}PRIVATE KEY-----"));
        }
    }

    #[test]
    fn a_token_prefix_is_refused_at_a_word_start() {
        for prefix in [
            "sk-",
            "ghp_",
            "github_pat_",
            "gho_",
            "xoxb-",
            "xoxp-",
            "AKIA",
            "ASIA",
            "AIza",
        ] {
            refused("token prefix", &format!("{prefix}abc"));
            refused("token prefix", &format!("key={prefix}abc"));
        }
        for text in ["a task-list", "risk-based work", "EURASIA", "SK-1", "Akia"] {
            assert!(check(text).is_ok(), "{text}");
        }
    }

    #[test]
    fn a_bearer_credential_is_refused() {
        refused("bearer credential", "Bearer abc.def-ghi_jkl12");
        assert!(check("Bearer tokens expire").is_ok());
    }

    #[test]
    fn an_email_address_is_refused() {
        refused("email address", "someone+x@mail.example.org");
        assert!(check("pin pkg@1.2.3 and ask @team").is_ok());
    }

    #[test]
    fn a_long_encoded_run_is_refused() {
        refused("long encoded run", &"0123abcd".repeat(4));
        refused("long encoded run", &"Zm9vYmFy+/".repeat(4));
        assert!(check(&"a".repeat(31)).is_ok());
    }
}
