//! The deny list for the title and the reason of a new entry. A pattern list cannot find every secret, so it is the
//! second line of defence.

use std::sync::LazyLock;

use regex::Regex;

use super::MemoryError;

struct Rule {
    name: &'static str,
    pattern: Regex,
    /// What the pattern cannot say, because it has no lookahead.
    accepts: fn(&str) -> bool,
}

static RULES: LazyLock<[Rule; 7]> = LazyLock::new(|| {
    let any: fn(&str) -> bool = |_| true;
    let digit: fn(&str) -> bool = |found| found.bytes().any(|b| b.is_ascii_digit());
    [
        (
            "private key",
            r"-----BEGIN[A-Z0-9 ]*PRIVATE KEY( BLOCK)?-----",
            any,
        ),
        // A prefix counts at the start of a word only, so that `task-list` passes. Each prefix needs a tail as
        // long as a token has, so that a name such as `ASIA Pacific` passes.
        (
            "token prefix",
            r"(^|[^\p{L}\p{N}])((gh[pousr]_|github_pat_|xox[a-z]-)[A-Za-z0-9_-]{8,}|glpat-[A-Za-z0-9_-]{16,}|(AKIA|ASIA)[A-Z0-9]{12,}|AIza[A-Za-z0-9_-]{20,})",
            any,
        ),
        // A package name can start with `sk-`. A key also has a digit.
        (
            "token prefix",
            r"(^|[^\p{L}\p{N}])sk-[A-Za-z0-9_-]{16,}",
            digit,
        ),
        (
            "bearer credential",
            r"(?i)Bearer\s+[A-Za-z0-9._~+/=-]{16,}",
            digit,
        ),
        (
            "email address",
            r"[\p{L}\p{N}._%+-]+@[\p{L}\p{N}-]+(\.[\p{L}\p{N}-]+)*\.\p{L}{2,}(:\S)?",
            not_git_remote,
        ),
        (
            "JSON Web Token",
            r"eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
            any,
        ),
        // Hex and both Base64 alphabets.
        ("long encoded run", r"[A-Za-z0-9+/_-]{32,}", encoded),
    ]
    .map(|(name, pattern, accepts)| Rule {
        name,
        pattern: Regex::new(pattern).expect("a valid pattern"),
        accepts,
    })
});

/// `git@host:path` names a repository, not a person.
fn not_git_remote(found: &str) -> bool {
    !(found.starts_with("git@") && found.contains(':'))
}

/// A path or a branch name is as long as an encoded value, but its parts are short words. A part of an encoded value
/// is long, or it mixes letter cases and digits.
fn encoded(run: &str) -> bool {
    run.split(['+', '/', '_', '-']).any(|part| {
        let has = |class: fn(&u8) -> bool| part.bytes().any(|b| class(&b));
        part.len() >= 32
            || part.len() >= 8
                && has(u8::is_ascii_lowercase)
                && has(u8::is_ascii_uppercase)
                && has(u8::is_ascii_digit)
    })
}

/// Refuse `text` that matches a rule. The error names the rule only.
pub(crate) fn check(text: &str) -> Result<(), MemoryError> {
    let matched = |rule: &&Rule| {
        rule.pattern
            .find_iter(text)
            .any(|found| (rule.accepts)(found.as_str()))
    };
    match RULES.iter().find(matched) {
        Some(rule) => Err(MemoryError::Privacy(rule.name)),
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

    const PREFIXES: [&str; 17] = [
        "sk-",
        "ghp_",
        "github_pat_",
        "gho_",
        "ghs_",
        "ghu_",
        "ghr_",
        "glpat-",
        "xoxa-",
        "xoxb-",
        "xoxe-",
        "xoxp-",
        "xoxr-",
        "xoxs-",
        "AKIA",
        "ASIA",
        "AIza",
    ];

    #[test]
    fn a_token_prefix_is_refused_at_a_word_start() {
        let tail = "AB12".repeat(5);
        for prefix in PREFIXES {
            refused("token prefix", &format!("{prefix}{tail}"));
            refused("token prefix", &format!("key={prefix}{tail}"));
            assert!(check(&format!("x{prefix}{tail}")).is_ok(), "{prefix}");
        }
    }

    #[test]
    fn a_prefix_needs_a_token_like_tail() {
        for (prefix, least) in [
            ("sk-", 16),
            ("ghp_", 8),
            ("github_pat_", 8),
            ("xoxb-", 8),
            ("glpat-", 16),
            ("AKIA", 12),
            ("ASIA", 12),
            ("AIza", 20),
        ] {
            let tail = |length| format!("{prefix}{}", &"A1".repeat(16)[..length]);
            refused("token prefix", &tail(least));
            assert!(check(&tail(least - 1)).is_ok(), "{prefix}");
        }
        for text in [
            "a task-list",
            "risk-based work",
            "sk-learn",
            "sk-learn-compatible-pipelines",
            "ASIA Pacific",
            "EURASIA",
            "SK-1",
            "Akia",
        ] {
            assert!(check(text).is_ok(), "{text}");
        }
    }

    #[test]
    fn a_bearer_credential_is_refused() {
        for scheme in ["Bearer", "bearer", "BEARER"] {
            refused("bearer credential", &format!("{scheme} abc.def-ghi_jkl12"));
        }
        assert!(check("Bearer tokens expire").is_ok());
    }

    #[test]
    fn a_json_web_token_is_refused() {
        let head = format!("{}{}", "ey", "JhbGciOiJ9");
        refused("JSON Web Token", &format!("{head}.eyJzdWIiOiJ9.sig"));
        assert!(check(&format!("{}{}.abcdefgh", "ey", "Jshort")).is_ok());
    }

    #[test]
    fn an_email_address_is_refused() {
        refused("email address", "someone+x@mail.example.org");
        assert!(check("pin pkg@1.2.3 and ask @team").is_ok());
    }

    #[test]
    fn a_bearer_word_with_no_digit_passes() {
        assert!(check("Bearer authentication-middleware").is_ok());
    }

    #[test]
    fn a_git_remote_is_not_an_email_address() {
        for text in ["clone git@github.com:org/repo.git", "git@example.org:path"] {
            assert!(check(text).is_ok(), "{text}");
        }
        for address in [
            "git@example.org.",
            "git@example.org: hello",
            "legit@example.org:path",
        ] {
            refused("email address", address);
        }
    }

    #[test]
    fn a_long_encoded_run_is_refused() {
        refused("long encoded run", &"0123abcd".repeat(4));
        refused("long encoded run", &"Zm9vYmFy+/".repeat(4));
        // 43 base64url characters, with no segment of 32.
        let url = ["q7Rk2mZx9A", "b3Lp8TnW4v", "Yc6Hd1Jf5G", "s0Ue_Qa-Xo9iK"].concat();
        assert_eq!(url.len(), 43);
        refused("long encoded run", &url);
        assert!(check(&"a".repeat(31)).is_ok());
    }

    #[test]
    fn long_paths_and_names_pass() {
        for text in [
            "server/crates/refract/src/memory/store",
            "fix-the-windows-process-tree-and-the-dashboard-bundle-check",
            "a_worker_can_read_memory_but_not_write_it",
            "3f2b8c1e-9d4a-4e7b-a1c6-5f0e2d9b8a17",
        ] {
            assert!(check(text).is_ok(), "{text}");
        }
    }
}
