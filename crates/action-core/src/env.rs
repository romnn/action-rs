//! Environment variables, read from the process environment or an in-memory map.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::sync::Arc;

/// An in-memory environment for tests, usable from several threads.
#[derive(Debug, Default)]
pub struct EnvMap {
    inner: Arc<Mutex<HashMap<OsString, OsString>>>,
}

impl<K, V> FromIterator<(K, V)> for EnvMap
where
    K: Into<OsString>,
    V: Into<OsString>,
{
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        Self::new(HashMap::from_iter(
            iter.into_iter().map(|(k, v)| (k.into(), v.into())),
        ))
    }
}

impl EnvMap {
    /// Creates an environment holding the variables of `inner`.
    #[must_use]
    pub fn new(inner: HashMap<OsString, OsString>) -> Self {
        let inner = Arc::new(Mutex::new(inner));
        Self { inner }
    }
}

/// Reads environment variables.
pub trait Read {
    /// Get value from environment.
    ///
    /// # Errors
    /// When the environment variable is not present.
    fn get<K>(&self, key: K) -> Option<OsString>
    where
        K: AsRef<OsStr>;
}

/// Sets environment variables.
pub trait Write {
    /// Set value for environment.
    fn set<K, V>(&self, key: K, value: V)
    where
        K: AsRef<OsStr>,
        V: AsRef<OsStr>;
}

impl Read for EnvMap {
    fn get<K>(&self, key: K) -> Option<OsString>
    where
        K: AsRef<OsStr>,
    {
        self.inner.lock().get(key.as_ref()).cloned()
    }
}

impl Write for EnvMap {
    fn set<K, V>(&self, key: K, value: V)
    where
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.inner
            .lock()
            .insert(key.as_ref().to_os_string(), value.as_ref().to_os_string());
    }
}

/// The environment of the current process.
#[derive(Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OsEnv;

impl Read for OsEnv {
    fn get<K>(&self, key: K) -> Option<OsString>
    where
        K: AsRef<OsStr>,
    {
        std::env::var_os(key)
    }
}

impl Write for OsEnv {
    fn set<K, V>(&self, key: K, value: V)
    where
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        // SAFETY: Not upheld in general.
        // Outside Windows, `set_var` is sound only while no other thread accesses the
        // environment, including implicitly through libc calls such as DNS lookups.
        // A safe method cannot require that of its callers.
        #[expect(
            unsafe_code,
            reason = "making the setter sound changes the public API; tracked in #1"
        )]
        unsafe {
            std::env::set_var(key, value);
        }
    }
}

/// Parses environment variable assignments from text.
pub trait Parse {
    /// Why the text cannot be parsed.
    type Error: std::error::Error;

    /// Parses environment from a string.
    ///
    /// # Errors
    /// If the input cannot be parsed as a `HashMap<String, String>`.
    fn from_str(config: &str) -> Result<HashMap<String, String>, Self::Error>;

    /// Parses environment from a reader.
    ///
    /// # Errors
    /// If the input cannot be parsed as a `HashMap<String, String>`.
    fn from_reader(reader: impl std::io::Read) -> Result<HashMap<String, String>, Self::Error>;
}

#[cfg(test)]
mod tests {
    use super::{EnvMap, Read, Write};
    use similar_asserts::assert_eq as sim_assert_eq;

    #[test]
    fn get_env_map() {
        let input_name = "SOME_NAME";
        let env = EnvMap::from_iter([(input_name, "SET")]);
        sim_assert_eq!(env.get(input_name), Some("SET".into()));
    }

    #[test]
    fn set_env_map() {
        let input_name = "SOME_NAME";
        let env = EnvMap::default();
        env.set(input_name, "SET");
        sim_assert_eq!(env.get(input_name), Some("SET".into()));
    }
}
