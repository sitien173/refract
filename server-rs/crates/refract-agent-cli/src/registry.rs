//! Port of `coding_agent_cli/registry.py`: an instance-scoped registry for public CLI drivers.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::args::py_repr;
use crate::driver::CliDriver;
use crate::drivers::builtin_drivers;

/// Maps a driver name to a driver. Clones share the drivers.
#[derive(Clone)]
pub struct DriverRegistry {
    drivers: BTreeMap<String, Arc<dyn CliDriver>>,
}

impl Default for DriverRegistry {
    fn default() -> Self {
        DriverRegistry::new()
    }
}

impl DriverRegistry {
    /// A registry that holds the built-in drivers.
    pub fn new() -> Self {
        let mut registry = DriverRegistry::without_builtins();
        for (name, driver) in builtin_drivers() {
            registry.drivers.insert(name.to_string(), driver);
        }
        registry
    }

    /// A registry with no drivers.
    pub fn without_builtins() -> Self {
        DriverRegistry {
            drivers: BTreeMap::new(),
        }
    }

    /// Add a driver. A duplicate name is an error unless `replace` is set.
    pub fn register(
        &mut self,
        name: &str,
        driver: Arc<dyn CliDriver>,
        replace: bool,
    ) -> Result<(), String> {
        if self.drivers.contains_key(name) && !replace {
            return Err(format!("driver {} is already registered", py_repr(name)));
        }
        self.drivers.insert(name.to_string(), driver);
        Ok(())
    }

    /// The driver for `name`. Python raises `KeyError` for an unknown name.
    pub fn get(&self, name: &str) -> Option<Arc<dyn CliDriver>> {
        self.drivers.get(name).cloned()
    }

    /// The registered names in sorted order.
    pub fn names(&self) -> Vec<String> {
        self.drivers.keys().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::driver::{Launch, ParseResult, Parser, RequestError};
    use crate::types::Request;

    struct Stub(&'static str);

    impl CliDriver for Stub {
        fn name(&self) -> &'static str {
            self.0
        }

        fn executable(&self) -> &'static str {
            self.0
        }

        fn launch(&self, _req: &Request, _exe: &Path, _tmp: &Path) -> Result<Launch, RequestError> {
            Ok(Launch::default())
        }

        fn parser(&self, _req: &Request) -> ParseResult<Box<dyn Parser>> {
            Err("stub".into())
        }
    }

    #[test]
    fn a_registry_without_builtins_starts_empty() {
        assert!(DriverRegistry::without_builtins().names().is_empty());
    }

    #[test]
    fn register_adds_a_driver_that_get_returns() {
        let mut registry = DriverRegistry::without_builtins();
        registry.register("b", Arc::new(Stub("b")), false).unwrap();
        registry.register("a", Arc::new(Stub("a")), false).unwrap();
        assert_eq!(registry.names(), ["a", "b"]);
        assert_eq!(registry.get("a").unwrap().name(), "a");
    }

    #[test]
    fn get_of_an_unknown_name_is_none() {
        assert!(DriverRegistry::without_builtins().get("missing").is_none());
    }

    #[test]
    fn a_duplicate_name_is_an_error_unless_replace_is_set() {
        let mut registry = DriverRegistry::without_builtins();
        registry
            .register("x", Arc::new(Stub("first")), false)
            .unwrap();
        let error = registry
            .register("x", Arc::new(Stub("second")), false)
            .unwrap_err();
        assert_eq!(error, "driver 'x' is already registered");
        assert_eq!(registry.get("x").unwrap().name(), "first");
        registry
            .register("x", Arc::new(Stub("second")), true)
            .unwrap();
        assert_eq!(registry.get("x").unwrap().name(), "second");
    }

    #[test]
    fn clones_have_their_own_name_table() {
        let mut registry = DriverRegistry::without_builtins();
        let snapshot = registry.clone();
        registry.register("x", Arc::new(Stub("x")), false).unwrap();
        assert!(snapshot.names().is_empty());
    }
}
