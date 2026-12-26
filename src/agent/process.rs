use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::{Error, Result};

/// Per-run directory. Keep credentials outside the CLI's working directory.
/// Both directories are accessible to the same OS user.
pub struct Scratch {
    root: TempDir,
    work: PathBuf,
}

impl Scratch {
    pub fn create() -> Result<Self> {
        let fail = |e: std::io::Error| Error::Agent(format!("creating scratch dir: {e}"));
        let root = tempfile::Builder::new()
            .prefix("agent-run-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .map_err(fail)?;
        let work = root.path().join("work");
        fs::create_dir(&work).map_err(fail)?;
        Ok(Self { root, work })
    }

    pub fn work_dir(&self) -> &Path {
        &self.work
    }

    pub fn write_secret(&self, name: &str, value: &serde_json::Value) -> Result<PathBuf> {
        let path = self.root.path().join(name);
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| Error::Agent(format!("writing {name}: {e}")))?;
        f.write_all(value.to_string().as_bytes())
            .map_err(|e| Error::Agent(format!("writing {name}: {e}")))?;
        Ok(path)
    }
}

/// Kills the CLI and everything it started. Runs `kill(1)` because `killpg` needs `unsafe`.
pub fn kill_process_group(pgid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-KILL", "--", &format!("-{pgid}")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn scratch_is_private_empty_and_removed() {
        let s = Scratch::create().unwrap();
        let root = s.root.path().to_path_buf();
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(fs::read_dir(s.work_dir()).unwrap().count(), 0);
        let p = s
            .write_secret("x.json", &serde_json::json!({"a": 1}))
            .unwrap();
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!p.starts_with(s.work_dir()));
        drop(s);
        assert!(!root.exists());
    }
}
