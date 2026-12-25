//! Port of `coding_agent_cli/_args.py`: shared validation of raw `args` and portable options.

use crate::types::{Diagnostic, ErrorCode, Request};

/// The portable request fields, in the order the Python library checks them.
pub const PORTABLE_FIELDS: [&str; 3] = ["model", "reasoning", "system_prompt"];

/// Format a string like the Python `repr` of a `str`.
pub fn py_repr(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {
                let code = c as u32;
                if code < 0x100 {
                    out.push_str(&format!("\\x{code:02x}"));
                } else {
                    out.push_str(&format!("\\u{code:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn flag_name(token: &str) -> &str {
    token.split_once('=').map_or(token, |(name, _)| name)
}

/// Return the first token in `args` that is one of `flags` or `flag=value`.
fn has_flag<'a>(args: &'a [String], flags: &[&str]) -> Option<&'a str> {
    args.iter()
        .map(String::as_str)
        .find(|token| flags.contains(token) || flags.contains(&flag_name(token)))
}

/// Return the value of a portable field by name.
fn portable_field<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
    match name {
        "model" => req.model.as_deref(),
        "reasoning" => req.reasoning.as_deref(),
        "system_prompt" => req.system_prompt.as_deref(),
        _ => None,
    }
}

/// Reject NUL bytes and the reserved bare `--` token. Rust args are always strings.
pub fn validate_args(args: &[String]) -> Option<Diagnostic> {
    if args.iter().any(|value| value.contains('\0')) {
        return Some(Diagnostic::new(
            ErrorCode::InvalidArgs,
            "args cannot contain NUL bytes",
        ));
    }
    if args.iter().any(|value| value == "--") {
        return Some(Diagnostic::new(
            ErrorCode::InvalidArgs,
            "args cannot contain the reserved '--' token",
        ));
    }
    None
}

/// Validate the request fields that are common to every CLI driver.
pub fn validate_request(req: &Request) -> Option<Diagnostic> {
    if let Some(error) = validate_args(&req.args) {
        return Some(error);
    }
    if !req.cwd.is_dir() {
        return Some(Diagnostic::new(
            ErrorCode::BadCwd,
            "cwd is not an existing directory",
        ));
    }
    None
}

/// Reject a raw arg that overrides a flag the driver owns for transport.
pub fn reject_transport_flags(args: &[String], owned: &[&str]) -> Option<Diagnostic> {
    let token = has_flag(args, owned)?;
    Some(Diagnostic::new(
        ErrorCode::InvalidArgs,
        format!(
            "args cannot override the driver-owned flag {}",
            py_repr(flag_name(token))
        ),
    ))
}

/// Reject a portable option this driver cannot express.
pub fn reject_unsupported(req: &Request, supported: &[&str]) -> Option<Diagnostic> {
    for name in PORTABLE_FIELDS {
        if portable_field(req, name).is_some() && !supported.contains(&name) {
            return Some(Diagnostic::new(
                ErrorCode::UnsupportedOption,
                format!("driver {} does not support {name}", py_repr(&req.driver)),
            ));
        }
    }
    None
}

/// Reject a raw arg that sets a portable field already given. `flags` maps a field to its flags.
pub fn reject_conflicts(req: &Request, flags: &[(&str, &[&str])]) -> Option<Diagnostic> {
    for (name, field_flags) in flags {
        if portable_field(req, name).is_none() {
            continue;
        }
        if let Some(token) = has_flag(&req.args, field_flags) {
            return Some(Diagnostic::new(
                ErrorCode::InvalidArgs,
                format!(
                    "args flag {} conflicts with the {name} option",
                    py_repr(flag_name(token))
                ),
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request::new("claude", "p", std::env::temp_dir())
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn reserved_dashes_and_nul_bytes_are_rejected() {
        let error = validate_args(&strings(&["--"])).unwrap();
        assert_eq!(
            error,
            Diagnostic::new(
                ErrorCode::InvalidArgs,
                "args cannot contain the reserved '--' token"
            )
        );
        let error = validate_args(&strings(&["a\0"])).unwrap();
        assert_eq!(
            error,
            Diagnostic::new(ErrorCode::InvalidArgs, "args cannot contain NUL bytes")
        );
        assert_eq!(validate_args(&strings(&["--x", "-"])), None);
    }

    #[test]
    fn a_missing_cwd_is_bad_cwd() {
        let mut req = request();
        req.cwd = std::env::temp_dir().join("refract-agent-cli-no-such-directory");
        let error = validate_request(&req).unwrap();
        assert_eq!(
            error,
            Diagnostic::new(ErrorCode::BadCwd, "cwd is not an existing directory")
        );
        assert_eq!(validate_request(&request()), None);
    }

    #[test]
    fn transport_flags_match_bare_and_equals_forms() {
        let error = reject_transport_flags(&strings(&["--print=x"]), &["-p", "--print"]).unwrap();
        assert_eq!(
            error.message,
            "args cannot override the driver-owned flag '--print'"
        );
        assert_eq!(
            reject_transport_flags(&strings(&["--printer"]), &["-p", "--print"]),
            None
        );
    }

    #[test]
    fn unsupported_options_name_the_driver_with_python_quoting() {
        let mut req = request();
        req.system_prompt = Some("s".into());
        let error = reject_unsupported(&req, &["model", "reasoning"]).unwrap();
        assert_eq!(error.code, ErrorCode::UnsupportedOption);
        assert_eq!(
            error.message,
            "driver 'claude' does not support system_prompt"
        );
    }

    #[test]
    fn conflicts_fire_only_when_the_portable_field_is_set() {
        let mut req = request();
        req.args = strings(&["--model=x"]);
        let flags: [(&str, &[&str]); 1] = [("model", &["--model"])];
        assert_eq!(reject_conflicts(&req, &flags), None);
        req.model = Some("m".into());
        let error = reject_conflicts(&req, &flags).unwrap();
        assert_eq!(
            error.message,
            "args flag '--model' conflicts with the model option"
        );
    }

    #[test]
    fn py_repr_matches_python_quote_choice() {
        assert_eq!(py_repr("abc"), "'abc'");
        assert_eq!(py_repr("it's"), "\"it's\"");
        assert_eq!(py_repr("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(py_repr("a\\b\n"), "'a\\\\b\\n'");
    }
}
