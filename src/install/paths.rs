use std::{env, fs, path::PathBuf};

use crate::{
    cache::{home_dir, validate_managed_root},
    error::{GitxError, Result},
};

#[derive(Debug, Clone)]
pub struct InstallPaths {
    pub(super) home: PathBuf,
}

impl InstallPaths {
    pub fn discover() -> Result<Self> {
        if let Some(home) = env::var_os("GITX_HOME") {
            return Ok(Self {
                home: PathBuf::from(home),
            });
        }

        Ok(Self {
            home: home_dir("GITX_HOME")?.join(".gitx"),
        })
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.home.join("bin")
    }

    pub fn records_dir(&self) -> PathBuf {
        self.home.join("installed")
    }

    pub fn shim_path(&self, name: &str) -> PathBuf {
        self.bin_dir().join(name)
    }

    pub fn record_path(&self, name: &str) -> PathBuf {
        self.records_dir().join(format!("{name}.json"))
    }

    pub(super) fn ensure_dirs(&self) -> Result<()> {
        self.validate_root()?;
        for path in [self.bin_dir(), self.records_dir()] {
            fs::create_dir_all(&path).map_err(|source| GitxError::Io {
                context: format!("creating install directory {}", path.display()),
                source,
            })?;
        }
        // Re-resolve after creation so a pre-existing symlink cannot turn the
        // managed install root into the filesystem root, home, or cwd.
        self.validate_root()?;
        self.validate_managed_dirs()?;

        Ok(())
    }

    pub(super) fn validate_managed_dirs(&self) -> Result<()> {
        let canonical_root = self.home.canonicalize().map_err(|source| GitxError::Io {
            context: format!("resolving install root {}", self.home.display()),
            source,
        })?;

        for path in [self.bin_dir(), self.records_dir()] {
            if !path.exists() {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).map_err(|source| GitxError::Io {
                context: format!("inspecting managed install directory {}", path.display()),
                source,
            })?;
            let resolved = path.canonicalize().map_err(|source| GitxError::Io {
                context: format!("resolving managed install directory {}", path.display()),
                source,
            })?;
            if metadata.file_type().is_symlink()
                || !metadata.is_dir()
                || !resolved.starts_with(&canonical_root)
                || resolved == canonical_root
            {
                return Err(GitxError::Message(format!(
                    "refusing unsafe managed install directory {}",
                    path.display()
                )));
            }
        }

        Ok(())
    }

    pub(super) fn validate_root(&self) -> Result<()> {
        validate_managed_root(&self.home, "GITX_HOME")
    }
}
