use std::fs;
use std::path::{Path, PathBuf};

use color_eyre::eyre::Result;
use serde::{Deserialize, Serialize};

use crate::shell::Environment;

/// Overrides the directory session YAML files are stored in (used by tests).
pub const DATA_DIR_ENV_VAR: &str = "SESSIOND_DATA_DIR";

/// The directory session config files (`<name>.yaml`) are stored in.
pub struct SessionFiles {
    storage_dir: PathBuf,
}

impl SessionFiles {
    pub fn new() -> Result<Self> {
        let storage_dir = match std::env::var_os(DATA_DIR_ENV_VAR) {
            Some(dir) => PathBuf::from(dir),
            None => PathBuf::from(std::env::var("HOME")?).join(".local/share/sessiond"),
        };

        Self::with_dir(storage_dir)
    }

    /// Stores session files in `storage_dir`, creating it if needed. The directory is made
    /// private (0700): session files hold the environment of the shell `run` was called
    /// from, which can include secrets.
    pub fn with_dir(storage_dir: PathBuf) -> Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&storage_dir)?;
        fs::set_permissions(&storage_dir, fs::Permissions::from_mode(0o700))?;

        Ok(Self { storage_dir })
    }

    pub fn dir(&self) -> &PathBuf {
        &self.storage_dir
    }

    pub fn path_for(&self, name: &str) -> PathBuf {
        self.storage_dir.join(format!("{name}.yaml"))
    }

    /// All `*.yaml` files in the storage directory, sorted for a stable order.
    pub fn list(&self) -> Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.storage_dir)? {
            let path = entry?.path();
            if path.is_file() && path.extension().is_some_and(|ext| ext == "yaml") {
                files.push(path);
            }
        }
        files.sort();
        Ok(files)
    }

    pub fn load(&self, path: &Path) -> Result<SessionConfig> {
        use color_eyre::eyre::WrapErr;
        let input = fs::read_to_string(path)
            .wrap_err_with(|| format!("Failed to read session file {}", path.display()))?;
        serde_yaml::from_str(&input)
            .wrap_err_with(|| format!("Invalid session file {}", path.display()))
    }

    pub fn save(&self, session: &SessionConfig) -> Result<PathBuf> {
        let path = self.path_for(&session.name);
        self.save_to(session, &path)?;
        Ok(path)
    }

    /// Writes via a temporary file and a rename, so the file is never seen half written:
    /// a systemd unit may load it at any moment. Only the user can read the file (0600),
    /// because it can hold environment variables.
    pub fn save_to(&self, session: &SessionConfig, path: &Path) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        let yaml = self.serialize(session)?;
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let write = || -> std::io::Result<()> {
            let _ = fs::remove_file(&tmp);
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)?;
            file.write_all(yaml.as_bytes())
        };
        if let Err(e) = write() {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }

    pub fn serialize(&self, session: &SessionConfig) -> Result<String> {
        Ok(serde_yaml::to_string(session)?)
    }

    pub fn deserialize(&self, yaml: &str) -> Result<SessionConfig> {
        Ok(serde_yaml::from_str(yaml)?)
    }

    /// Every stored YAML file belonging to `unit_name`. The file name keeps the session's
    /// original case (`Foo.yaml`) while units are lowercase, and there can be more than one
    /// (`Foo.yaml` and `foo.yaml`), so match on the name inside the file, falling back to
    /// the file name for files that do not parse.
    pub fn find_for_unit(&self, unit_name: &str) -> Result<Vec<PathBuf>> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|path| {
                let name = match self.load(path) {
                    Ok(session) => session.name,
                    Err(_) => path
                        .file_stem()
                        .map(|stem| stem.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                };
                name.eq_ignore_ascii_case(unit_name)
            })
            .collect())
    }
}

/// A session as stored in a YAML file: what to recreate when it is started.
#[derive(Debug, Serialize, Deserialize)]
pub struct SessionConfig {
    pub name: String,
    pub windows: Vec<WindowConfig>,
    /// Environment variables set in every window's shell, on top of the daemon's own
    /// environment. `run` fills this with the environment it was called from, so a
    /// command behaves the same in the session as in the shell it was tested in.
    #[serde(default, skip_serializing_if = "Environment::is_empty")]
    pub environment: Environment,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WindowConfig {
    pub command: String,
    pub working_directory: String,
    /// Restart the (systemd) session when this window's command exits on its own.
    /// Ignored for ephemeral sessions.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tracked: bool,
}
