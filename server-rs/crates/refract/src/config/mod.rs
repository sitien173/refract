//! Port of `server/src/refract/config/__init__.py`: daemon configuration models, loading, and safe error
//! inspection.

pub mod catalog;
pub mod inspection;
pub mod load;
pub mod models;
pub mod profile_issues;
pub mod reasoning;

pub use inspection::{
    ConfigError, ConfigIssue, ConfigSource, ConfigurationLoadError, MAX_CONFIG_ERROR_LENGTH,
    bound_error, read_config_source, sanitize_config_error, sha256_bytes, utc_now,
};
pub use load::{
    load_config, load_config_at, load_project_config, load_project_config_bytes, refract_home,
    resolve_target_environment, validate_target_args,
};
pub use models::{
    Config, DEFAULT_ASK_TIMEOUT_S, DEFAULT_PORT, LoggingConfig, NotificationsConfig,
    ProfileDeclaration, RetryPolicy, TargetConfig, TargetSelection,
};

/// Helpers that the config tests share.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::Path;

    use crate::config::inspection::loc_text;
    use crate::config::models::TargetSelection;
    use crate::config::{Config, ConfigError, load_config_at, load_project_config};

    /// A config with one target and the three built-in workflows.
    pub(crate) fn explicit_config() -> String {
        global("schema_version = 4\n\n", "", "", "")
    }

    /// The shared global config text. The three extras go at the end of the target, the profile, and the file.
    pub(crate) fn global(
        schema: &str,
        target_extra: &str,
        profile_extra: &str,
        sections: &str,
    ) -> String {
        format!(
            "{schema}[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n{target_extra}\n\n[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\n{profile_extra}\n{sections}\n"
        )
    }

    /// The default global config text.
    pub(crate) fn plain() -> String {
        global("schema_version = 4\n\n", "", "", "")
    }

    pub(crate) fn with_target(target_extra: &str) -> String {
        global("schema_version = 4\n\n", target_extra, "", "")
    }

    pub(crate) fn with_profile(profile_extra: &str) -> String {
        global("schema_version = 4\n\n", "", profile_extra, "")
    }

    pub(crate) fn with_sections(sections: &str) -> String {
        global("schema_version = 4\n\n", "", "", sections)
    }

    /// Add a line after the default profile of a global config text.
    pub(crate) fn with_daemon(text: &str, line: &str) -> String {
        text.replacen(
            "default_profile = \"balanced\"",
            &format!("default_profile = \"balanced\"\n{line}"),
            1,
        )
    }

    pub(crate) fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    pub(crate) fn load_text(dir: &Path, text: &str) -> Result<Config, ConfigError> {
        let path = dir.join("config.toml");
        std::fs::write(&path, text).unwrap();
        load_config_at(&path, &dir.join("home"))
    }

    pub(crate) fn load_ok(dir: &Path, text: &str) -> Config {
        load_text(dir, text)
            .unwrap_or_else(|error| panic!("load failed: {error} {:?}", error.issues))
    }

    pub(crate) fn load_err(dir: &Path, text: &str) -> ConfigError {
        match load_text(dir, text) {
            Ok(_) => panic!("the config loaded but should fail:\n{text}"),
            Err(error) => error,
        }
    }

    pub(crate) fn project_text(
        dir: &Path,
        base: &Config,
        text: &str,
    ) -> Result<Config, ConfigError> {
        let root = dir.join("project");
        std::fs::create_dir_all(root.join(".refract")).unwrap();
        std::fs::write(root.join(".refract").join("config.toml"), text).unwrap();
        load_project_config(&root, base)
    }

    pub(crate) fn project_ok(dir: &Path, base: &Config, text: &str) -> Config {
        project_text(dir, base, text)
            .unwrap_or_else(|error| panic!("load failed: {error} {:?}", error.issues))
    }

    pub(crate) fn project_err(dir: &Path, base: &Config, text: &str) -> ConfigError {
        match project_text(dir, base, text) {
            Ok(_) => panic!("the project config loaded but should fail:\n{text}"),
            Err(error) => error,
        }
    }

    /// The code and the dotted location of each issue of an error.
    pub(crate) fn pairs(error: &ConfigError) -> Vec<(String, String)> {
        error
            .issues
            .iter()
            .map(|issue| (issue.code.clone(), loc_text(&issue.loc)))
            .collect()
    }

    pub(crate) fn pair(code: &str, loc: &str) -> (String, String) {
        (code.to_owned(), loc.to_owned())
    }

    pub(crate) fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    pub(crate) fn sel(targets: &[&str], timeout_s: u64) -> TargetSelection {
        TargetSelection::with_timeout(strings(targets), timeout_s)
    }
}
