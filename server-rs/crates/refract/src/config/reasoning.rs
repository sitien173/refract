//! Port of `server/src/refract/config/reasoning.py`: the valid reasoning levels of each backend.

/// The valid reasoning levels of one backend, or `None` for an unknown backend.
pub fn backend_reasoning_values(backend: &str) -> Option<&'static [&'static str]> {
    match backend {
        "claude" => Some(&["low", "medium", "high", "xhigh", "max"]),
        "codex" => Some(&[
            "none",
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
        ]),
        "pi" => Some(&["off", "minimal", "low", "medium", "high", "xhigh", "max"]),
        "agy" => Some(&["low", "medium", "high", "xhigh"]),
        _ => None,
    }
}

/// The backends that have reasoning levels, in table order.
pub const BACKENDS: [&str; 4] = ["claude", "codex", "pi", "agy"];

/// The union of the reasoning levels of every backend.
pub const ALL_REASONING_VALUES: [&str; 10] = [
    "off",
    "none",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
];

/// True when `value` is a reasoning level of some backend.
pub fn is_reasoning_value(value: &str) -> bool {
    ALL_REASONING_VALUES.contains(&value)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn backend_reasoning_values_match_design_table() {
        assert_eq!(
            backend_reasoning_values("claude"),
            Some(&["low", "medium", "high", "xhigh", "max"][..])
        );
        assert_eq!(
            backend_reasoning_values("codex"),
            Some(
                &[
                    "none",
                    "minimal",
                    "low",
                    "medium",
                    "high",
                    "xhigh",
                    "max",
                    "ultra",
                    "persistent"
                ][..]
            )
        );
        assert_eq!(
            backend_reasoning_values("pi"),
            Some(&["off", "minimal", "low", "medium", "high", "xhigh", "max"][..])
        );
        assert_eq!(
            backend_reasoning_values("agy"),
            Some(&["low", "medium", "high", "xhigh"][..])
        );
        assert_eq!(backend_reasoning_values("other"), None);
    }

    #[test]
    fn all_reasoning_values_is_the_union_of_the_backends() {
        let union: BTreeSet<&str> = BACKENDS
            .iter()
            .flat_map(|backend| backend_reasoning_values(backend).unwrap().iter().copied())
            .collect();
        let all: BTreeSet<&str> = ALL_REASONING_VALUES.iter().copied().collect();
        assert_eq!(all, union);
        assert_eq!(all.len(), ALL_REASONING_VALUES.len());
        assert!(is_reasoning_value("persistent"));
        assert!(!is_reasoning_value("HIGH"));
    }
}
