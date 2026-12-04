//! `secrets.toml` handling.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use secrecy::SecretString;
use serde::Deserialize;

use crate::{ConfigError, Paths, fsutil};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SecretsFile {
    secrets: BTreeMap<String, String>,
}

/// Named secrets loaded from `secrets.toml` (`[secrets] name = "value"`).
/// `Debug` lists names only, never values.
#[derive(Clone)]
pub struct Secrets {
    path: PathBuf,
    map: BTreeMap<String, SecretString>,
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets")
            .field("path", &self.path)
            .field("names", &self.map.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Secrets {
    /// Load secrets. A missing file yields an empty set. On Unix the file is
    /// refused if group or others have any access (`mode & 0o077 != 0`).
    pub fn load(paths: &Paths) -> Result<Self, ConfigError> {
        let path = paths.secrets_file();
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    path,
                    map: BTreeMap::new(),
                });
            }
            Err(e) => return Err(ConfigError::io(path, e)),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                return Err(ConfigError::InsecureSecrets { path, mode });
            }
        }
        #[cfg(not(unix))]
        let _ = meta;
        let text = std::fs::read_to_string(&path).map_err(|e| ConfigError::io(&path, e))?;
        let map = parse(&path, &text)?
            .secrets
            .into_iter()
            .map(|(k, v)| (k, SecretString::from(v)))
            .collect();
        Ok(Self { path, map })
    }

    /// Look up a secret by name.
    pub fn get(&self, name: &str) -> Option<SecretString> {
        self.map.get(name).cloned()
    }

    /// Names of all stored secrets.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.map.keys().map(String::as_str)
    }

    /// Ensure `name` exists, generating a random 32-byte hex token and saving
    /// the file (mode 0600) if it does not. Returns the secret.
    ///
    /// The file is read again just before writing: the daemon and the CLI
    /// both generate secrets, so it may have changed since [`Secrets::load`].
    /// Entries written meanwhile are kept (and a token another process has
    /// just made for `name` is reused), and the new entry is added to the
    /// file as it is, so the user's comments and layout survive.
    pub fn ensure(&mut self, name: &str) -> Result<SecretString, ConfigError> {
        if let Some(s) = self.get(name) {
            return Ok(s);
        }
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(ConfigError::io(&self.path, e)),
        };
        for (k, v) in parse(&self.path, &text)?.secrets {
            self.map.insert(k, SecretString::from(v));
        }
        if let Some(s) = self.get(name) {
            return Ok(s);
        }
        let mut doc: toml_edit::DocumentMut = text.parse().map_err(|_| ConfigError::Parse {
            path: self.path.clone(),
            message: "cannot be edited".to_owned(),
            span: None,
        })?;
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| ConfigError::Random(e.to_string()))?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let table = doc
            .entry("secrets")
            .or_insert_with(toml_edit::table)
            .as_table_like_mut()
            .ok_or_else(|| {
                ConfigError::Invalid("`secrets` in secrets.toml is not a table".into())
            })?;
        table.insert(name, toml_edit::value(token.as_str()));
        fsutil::atomic_write(&self.path, doc.to_string().as_bytes(), Some(0o600))?;
        let secret = SecretString::from(token);
        self.map.insert(name.to_owned(), secret.clone());
        Ok(secret)
    }

    /// Path of the backing file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn parse(path: &Path, text: &str) -> Result<SecretsFile, ConfigError> {
    // Deliberately do not include the parser's source excerpt: it could echo secrets.
    toml::from_str(text).map_err(|e| ConfigError::Parse {
        path: path.to_owned(),
        message: e.message().to_owned(),
        span: None,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use secrecy::ExposeSecret as _;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let s = Secrets::load(&Paths::with_root(dir.path())).unwrap();
        assert!(s.get("daemon").is_none());
    }

    #[test]
    fn ensure_creates_0600_file_and_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path().join("cfg"));
        let mut s = Secrets::load(&paths).unwrap();
        let a = s.ensure("daemon").unwrap();
        assert_eq!(a.expose_secret().len(), 64);
        assert!(a.expose_secret().chars().all(|c| c.is_ascii_hexdigit()));
        let mode = std::fs::metadata(paths.secrets_file())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);

        let mut again = Secrets::load(&paths).unwrap();
        assert_eq!(
            again.get("daemon").unwrap().expose_secret(),
            a.expose_secret()
        );
        assert_eq!(
            again.ensure("daemon").unwrap().expose_secret(),
            a.expose_secret()
        );
        let b = again.ensure("other").unwrap();
        assert_ne!(a.expose_secret(), b.expose_secret());
    }

    #[test]
    fn ensure_keeps_entries_written_since_load_and_comments() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path());
        std::fs::write(
            paths.secrets_file(),
            "# my keys\n[secrets]\nprowlarr = \"abc\" # from the web UI\n",
        )
        .unwrap();
        std::fs::set_permissions(paths.secrets_file(), std::fs::Permissions::from_mode(0o600))
            .unwrap();
        // Two processes load the file, then each generates a different secret.
        let mut cli = Secrets::load(&paths).unwrap();
        let mut daemon = Secrets::load(&paths).unwrap();
        let web = daemon.ensure("web").unwrap();
        let token = cli.ensure("daemon").unwrap();
        // A secret the other process generated meanwhile is reused, not replaced.
        assert_eq!(
            cli.ensure("web").unwrap().expose_secret(),
            web.expose_secret()
        );
        let text = std::fs::read_to_string(paths.secrets_file()).unwrap();
        assert!(text.starts_with("# my keys\n"), "{text}");
        assert!(
            text.contains("prowlarr = \"abc\" # from the web UI"),
            "{text}"
        );
        let all = Secrets::load(&paths).unwrap();
        assert_eq!(all.get("web").unwrap().expose_secret(), web.expose_secret());
        assert_eq!(
            all.get("daemon").unwrap().expose_secret(),
            token.expose_secret()
        );
        assert_eq!(all.get("prowlarr").unwrap().expose_secret(), "abc");
    }

    #[test]
    fn refuses_group_or_other_access() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path());
        std::fs::write(paths.secrets_file(), "[secrets]\ndaemon = \"hunter2\"\n").unwrap();
        for mode in [0o644, 0o640, 0o604, 0o660] {
            std::fs::set_permissions(paths.secrets_file(), std::fs::Permissions::from_mode(mode))
                .unwrap();
            let err = Secrets::load(&paths).unwrap_err();
            assert!(
                matches!(err, ConfigError::InsecureSecrets { .. }),
                "{mode:o}"
            );
            assert!(err.to_string().contains("chmod 600"));
        }
        std::fs::set_permissions(paths.secrets_file(), std::fs::Permissions::from_mode(0o600))
            .unwrap();
        let s = Secrets::load(&paths).unwrap();
        assert_eq!(s.get("daemon").unwrap().expose_secret(), "hunter2");
    }

    #[test]
    fn debug_never_prints_values() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path());
        let mut s = Secrets::load(&paths).unwrap();
        let v = s.ensure("daemon").unwrap();
        let dbg = format!("{s:?}");
        assert!(dbg.contains("daemon"));
        assert!(!dbg.contains(v.expose_secret()));
    }
}
