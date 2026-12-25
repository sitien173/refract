//! Port of `server/src/refract/config/catalog.py`: the global catalog, the per-project catalogs, and the
//! config health.
//!
//! Parsed files are cached by file identity and parsed again only on change. The caller holds the runtime lock
//! around each method that reads or reloads, so admission and a reload never interleave.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hmac::{Hmac, KeyInit, Mac};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::config::inspection::{
    ConfigError, as_posix, bound_error, hex, sanitize_config_error, utc_now,
};
use crate::config::load::{load_config_at, load_project_config};
use crate::config::models::{CONFIG_FILE, Config, REFRACT_DIR};
use crate::models::{ConfigHealth, ProjectView};

/// The modification time, the size, and the inode of a file.
pub type FileIdentity = (i128, u64, u64);

/// A catalog error: a load error or a plain message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogError {
    /// A configuration file failed to load.
    Config(ConfigError),
    /// A condition that is not a load error.
    Message(String),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CatalogError::Config(error) => error.fmt(f),
            CatalogError::Message(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for CatalogError {}

impl From<ConfigError> for CatalogError {
    fn from(error: ConfigError) -> Self {
        CatalogError::Config(error)
    }
}

/// Hash the file so a same-size rewrite within one file-time tick still changes the cache key.
pub fn file_digest(path: &Path) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|data| hex(&Sha256::digest(&data)))
}

/// The identity of a file, or `None` when it cannot be read.
pub fn file_identity(path: &Path) -> Option<FileIdentity> {
    let info = std::fs::metadata(path).ok()?;
    let mtime = match info.modified().ok()?.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => i128::try_from(after.as_nanos()).ok()?,
        Err(before) => -i128::try_from(before.duration().as_nanos()).ok()?,
    };
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&info);
    #[cfg(not(unix))]
    let inode = 0;
    Some((mtime, info.len(), inode))
}

/// The health of a config that loaded without a reload yet.
pub fn seed_config_health(config: &Config) -> ConfigHealth {
    let loaded_at = if config.config_loaded_at.is_empty() {
        utc_now()
    } else {
        config.config_loaded_at.clone()
    };
    ConfigHealth {
        attempted_at: loaded_at.clone(),
        successful_at: loaded_at,
        source_path: config
            .config_path
            .as_deref()
            .map(as_posix)
            .unwrap_or_default(),
        modification_time: config.config_modification_time.clone(),
        revision: config.config_revision.clone(),
        valid: true,
        latest_error: String::new(),
        last_known_good_revision: config.config_revision.clone(),
    }
}

struct ProjectEntry {
    identity: Option<FileIdentity>,
    base: Arc<Config>,
    config: Arc<Config>,
    revision: String,
    digest: Option<String>,
}

/// `current` is the last good global config. `on_reload` receives each newly loaded one.
pub struct Catalog {
    pub config: Arc<Config>,
    pub current: Arc<Config>,
    pub health: ConfigHealth,
    on_reload: Box<dyn Fn(&Config) + Send + Sync>,
    stat: Option<FileIdentity>,
    // A per-catalog secret makes revision contexts opaque and prevents session keys from becoming
    // fingerprints of secret-bearing config hashes.
    revision_secret: [u8; 32],
    project_cache: HashMap<PathBuf, ProjectEntry>,
}

impl fmt::Debug for Catalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Catalog")
            .field("health", &self.health)
            .finish_non_exhaustive()
    }
}

impl Catalog {
    /// A catalog that starts with `config` as its good config.
    pub fn new(config: Config, on_reload: impl Fn(&Config) + Send + Sync + 'static) -> Self {
        let config = Arc::new(config);
        let mut revision_secret = [0u8; 32];
        getrandom::fill(&mut revision_secret).expect("the operating system provides random bytes");
        Self {
            health: seed_config_health(&config),
            current: Arc::clone(&config),
            config,
            on_reload: Box::new(on_reload),
            stat: None,
            revision_secret,
            project_cache: HashMap::new(),
        }
    }

    /// Reload the global config when its file changed. The caller holds the lock.
    pub fn reload_locked(&mut self) -> Result<Arc<Config>, ConfigError> {
        let Some(path) = self.config.config_path.clone() else {
            return Ok(Arc::clone(&self.current));
        };
        let stat = file_identity(&path);
        if stat.is_some() && stat == self.stat {
            return Ok(Arc::clone(&self.current));
        }
        let loaded = match load_config_at(&path, &self.config.home) {
            Ok(loaded) => loaded,
            Err(error) => {
                self.stat = None;
                self.health = ConfigHealth {
                    attempted_at: error.attempted_at.clone(),
                    source_path: as_posix(&error.path),
                    modification_time: error.modification_time.clone(),
                    revision: error.revision.clone(),
                    valid: false,
                    latest_error: bound_error(&sanitize_config_error(&error)),
                    ..self.health.clone()
                };
                return Err(error);
            }
        };
        let previous = std::mem::take(&mut self.health);
        let loaded = Arc::new(loaded);
        self.current = Arc::clone(&loaded);
        self.stat = stat;
        // Planning and execution must read the same settings after any reload.
        (self.on_reload)(&loaded);
        let loaded_at = if loaded.config_loaded_at.is_empty() {
            utc_now()
        } else {
            loaded.config_loaded_at.clone()
        };
        self.health = ConfigHealth {
            attempted_at: loaded_at.clone(),
            successful_at: loaded_at,
            source_path: loaded
                .config_path
                .as_deref()
                .map(as_posix)
                .unwrap_or_default(),
            modification_time: loaded.config_modification_time.clone(),
            revision: loaded.config_revision.clone(),
            valid: true,
            latest_error: String::new(),
            last_known_good_revision: if loaded.config_revision.is_empty() {
                previous.last_known_good_revision
            } else {
                loaded.config_revision.clone()
            },
        };
        Ok(loaded)
    }

    /// Reload from the committed file, so disk and memory agree after a global mutation.
    pub fn publish(&mut self) -> Result<(), ConfigError> {
        self.stat = None;
        self.reload_locked().map(|_| ())
    }

    fn revision_for(&self, catalog: &Config, identity: Option<FileIdentity>) -> String {
        let mut targets: Vec<_> = catalog.targets.iter().collect();
        targets.sort_by(|left, right| left.id.cmp(&right.id));
        // The keys go in sorted order, so equal settings give equal bytes.
        let targets: Vec<Value> = targets
            .into_iter()
            .map(|target| {
                let mut env: Vec<(&String, &String)> = target.env.iter().collect();
                env.sort();
                let env: Map<String, Value> = env
                    .into_iter()
                    .map(|(key, value)| (key.clone(), json!(value)))
                    .collect();
                json!({"env": env, "id": target.id})
            })
            .collect();
        let identity = identity.map_or(Value::Null, |(mtime, size, inode)| {
            json!([mtime.to_string(), size, inode])
        });
        let payload = json!([{"targets": targets}, identity]).to_string();
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&self.revision_secret)
            .expect("HMAC accepts a key of any length");
        mac.update(payload.as_bytes());
        hex(&mac.finalize().into_bytes())
    }

    /// The catalog of a project on top of `base`, with the opaque revision of its environment.
    pub fn project_snapshot(
        &mut self,
        root: &Path,
        base: &Arc<Config>,
    ) -> Result<(Arc<Config>, String), CatalogError> {
        let config_path = root.join(REFRACT_DIR).join(CONFIG_FILE);
        for _ in 0..3 {
            let before = file_identity(&config_path);
            let before_digest = file_digest(&config_path);
            if let Some(cached) = self.project_cache.get(root)
                && cached.identity == before
                && cached.digest == before_digest
                && Arc::ptr_eq(&cached.base, base)
            {
                return Ok((Arc::clone(&cached.config), cached.revision.clone()));
            }
            let catalog = if config_path.exists() {
                Arc::new(load_project_config(root, base)?)
            } else {
                Arc::clone(base)
            };
            let after = file_identity(&config_path);
            if before != after || before_digest != file_digest(&config_path) {
                continue;
            }
            // Bind sessions to environment configuration, not unrelated target capacity. Environment
            // values stay inside this keyed opaque digest.
            let revision = self.revision_for(&catalog, after);
            self.project_cache.insert(
                root.to_owned(),
                ProjectEntry {
                    identity: after,
                    base: Arc::clone(base),
                    config: Arc::clone(&catalog),
                    revision: revision.clone(),
                    digest: before_digest,
                },
            );
            return Ok((catalog, revision));
        }
        Err(CatalogError::Message(
            "Project configuration changed during loading".to_owned(),
        ))
    }

    /// The catalog of a project on top of `base`.
    pub fn project_catalog(
        &mut self,
        root: &Path,
        base: &Arc<Config>,
    ) -> Result<Arc<Config>, CatalogError> {
        self.project_snapshot(root, base).map(|(config, _)| config)
    }

    /// The project catalog on top of a freshly reloaded global one.
    pub fn for_root(&mut self, root: &Path) -> Result<Arc<Config>, CatalogError> {
        let base = self.reload_locked()?;
        self.project_catalog(root, &base)
    }

    /// Resolve the environment of a target against the current project catalog.
    pub fn resolve_target_environment(
        &mut self,
        project: &ProjectView,
        target_id: &str,
    ) -> Result<(IndexMap<String, String>, String), CatalogError> {
        let base = self.reload_locked()?;
        let (catalog, revision) = self.project_snapshot(Path::new(&project.root), &base)?;
        let target = catalog
            .targets
            .iter()
            .find(|item| item.id == target_id)
            .ok_or_else(|| CatalogError::Message("Unknown target".to_owned()))?;
        Ok((target.env.clone(), revision))
    }
}
