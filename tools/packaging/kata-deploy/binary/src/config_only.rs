// Copyright (c) 2026 The Kata Containers Authors
//
// SPDX-License-Identifier: Apache-2.0

use anyhow::{bail, Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::health::{self, HealthState, State};

const DROP_IN: &str = "60-kata-deploy-config-only.toml";

pub async fn run() -> Result<()> {
    use tokio::signal::unix::{signal, SignalKind};

    let directory = std::env::var("KATA_CONFIG_DIRECTORY")?;
    let base = std::env::var("KATA_CONFIG_FILE")?;
    let desired = std::env::var("KATA_CONFIG_OVERRIDE")?;
    let owner = std::env::var("KATA_CONFIG_OWNER")?;
    let seconds: u64 = std::env::var("KATA_CONFIG_INTERVAL_SECONDS")?.parse()?;
    if seconds == 0 || owner.is_empty() || owner.contains(['\n', '\r']) {
        bail!("a positive reconciliation interval and a single-line owner are required");
    }
    validate_base_name(&base)?;

    let mut sigterm = signal(SignalKind::terminate())?;
    let health = HealthState::new();
    let listener = health::bind_health(health::health_port_from_env()).await?;
    tokio::spawn(health::serve_health(listener, health.clone()));
    let mut interval = tokio::time::interval(Duration::from_secs(seconds));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = sigterm.recv() => {
                // Pod replacement must not temporarily reset running nodes.
                log::info!("Stopping config reconciler; leaving the override in place");
                return Ok(());
            }
            _ = interval.tick() => {
                let result = fs::read_to_string(&desired)
                    .context("reading desired override")
                    .and_then(|content| reconcile(Path::new(&directory), &base, &content, &owner));
                match result {
                    Ok(changed) => {
                        health.set(State::Ready);
                        if changed {
                            log::info!("Reconciled {DROP_IN}; existing sandboxes are unchanged");
                        }
                    }
                    Err(error) => {
                        health.set(State::Installing);
                        log::error!("Config reconciliation failed: {error:#}");
                    }
                }
            }
        }
    }
}

fn validate_base_name(base: &str) -> Result<()> {
    let mut components = Path::new(base).components();
    if !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
        || !base.ends_with(".toml")
    {
        bail!("the base configuration must be a TOML file name, not a path");
    }
    Ok(())
}

fn regular_file_content(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(Some(fs::read_to_string(path)?)),
        Ok(_) => bail!("refusing non-regular file {}", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn reconcile(directory: &Path, base: &str, content: &str, owner: &str) -> Result<bool> {
    validate_base_name(base)?;
    let base_path = directory.join(base);
    let base_content = regular_file_content(&base_path)?.with_context(|| {
        format!(
            "existing base configuration {} is missing",
            base_path.display()
        )
    })?;
    base_content
        .parse::<toml_edit::DocumentMut>()
        .context("invalid base configuration TOML")?;
    content
        .parse::<toml_edit::DocumentMut>()
        .context("invalid override TOML; keeping the last applied override")?;

    // Serialize cooperating releases without a persistent lock file.
    let lock = File::open(directory)?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(std::io::Error::last_os_error()).context("locking configuration directory");
    }

    let drop_ins = directory.join("config.d");
    match fs::symlink_metadata(&drop_ins) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => bail!("config.d must be a real directory, not a symlink"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if content.trim().is_empty() {
                return Ok(false);
            }
            fs::create_dir(&drop_ins)?;
        }
        Err(error) => return Err(error.into()),
    }
    let destination = drop_ins.join(DROP_IN);
    let header = format!("# Managed by kata-deploy config-only: {owner}\n");
    let previous = regular_file_content(&destination)?;
    if let Some(previous) = &previous {
        if !previous.starts_with(&header) {
            bail!(
                "{} belongs to another owner; refusing to overwrite or remove it",
                destination.display()
            );
        }
    }
    if content.trim().is_empty() {
        if previous.is_some() {
            fs::remove_file(&destination)?;
            return Ok(true);
        }
        return Ok(false);
    }

    let wanted = format!("{header}{content}");
    if previous.as_deref() == Some(&wanted) {
        return Ok(false);
    }
    // A non-TOML temporary file keeps readers from observing a partial override.
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let temporary = drop_ins.join(format!(".kata-config-{}-{stamp}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&temporary)?;
    let result = (|| -> Result<()> {
        file.write_all(wanted.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, &destination)?;
        File::open(&drop_ins)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    const BASE: &str = "configuration.toml";
    const OWNER: &str = "kata-config/example";
    const INITIAL: &str = "[runtime]\nenable_debug = false\n";
    const OVERRIDE: &str = "[runtime]\nenable_debug = true\n";

    fn fixture() -> TempDir {
        let directory = TempDir::new().unwrap();
        fs::write(directory.path().join(BASE), INITIAL).unwrap();
        directory
    }

    #[test]
    fn applies_updates_and_repairs_only_its_override() {
        let directory = fixture();
        let root = directory.path();
        assert!(reconcile(root, BASE, OVERRIDE, OWNER).unwrap());
        let target = root.join("config.d").join(DROP_IN);
        fs::write(root.join("config.d/70-other.toml"), "# another owner\n").unwrap();
        assert!(!reconcile(root, BASE, OVERRIDE, OWNER).unwrap());
        assert!(reconcile(root, BASE, INITIAL, OWNER).unwrap());
        assert!(fs::read_to_string(&target).unwrap().ends_with(INITIAL));
        fs::remove_file(&target).unwrap();
        assert!(reconcile(root, BASE, OVERRIDE, OWNER).unwrap());
        assert_eq!(fs::read_to_string(root.join(BASE)).unwrap(), INITIAL);
        assert_eq!(
            fs::read_to_string(root.join("config.d/70-other.toml")).unwrap(),
            "# another owner\n"
        );
    }

    #[test]
    fn replacement_node_receives_the_same_override() {
        for directory in [fixture(), fixture()] {
            assert!(reconcile(directory.path(), BASE, OVERRIDE, OWNER).unwrap());
            assert!(
                fs::read_to_string(directory.path().join("config.d").join(DROP_IN))
                    .unwrap()
                    .ends_with(OVERRIDE)
            );
        }
    }

    #[test]
    fn invalid_toml_preserves_the_last_applied_override() {
        let directory = fixture();
        let root = directory.path();
        reconcile(root, BASE, OVERRIDE, OWNER).unwrap();
        let target = root.join("config.d").join(DROP_IN);
        let before = fs::read_to_string(&target).unwrap();
        assert!(reconcile(root, BASE, "[broken", OWNER).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), before);
    }

    #[test]
    fn empty_content_removes_only_the_owned_override() {
        let directory = fixture();
        let root = directory.path();
        assert!(!reconcile(root, BASE, "", OWNER).unwrap());
        assert!(!root.join("config.d").exists());
        reconcile(root, BASE, OVERRIDE, OWNER).unwrap();
        fs::write(root.join("config.d/70-other.toml"), "# keep\n").unwrap();
        assert!(reconcile(root, BASE, "", OWNER).unwrap());
        assert!(!root.join("config.d").join(DROP_IN).exists());
        assert!(root.join("config.d/70-other.toml").exists());
        assert!(root.join(BASE).exists());
    }

    #[test]
    fn refuses_foreign_files_for_updates_and_removal() {
        let directory = fixture();
        let root = directory.path();
        reconcile(root, BASE, OVERRIDE, OWNER).unwrap();
        assert!(reconcile(root, BASE, INITIAL, "another/release").is_err());
        assert!(reconcile(root, BASE, "", "another/release").is_err());
    }

    #[test]
    fn missing_or_invalid_base_does_not_create_drop_ins() {
        let directory = fixture();
        let root = directory.path();
        for name in [
            "missing.toml",
            "../configuration.toml",
            "/configuration.toml",
        ] {
            assert!(reconcile(root, name, OVERRIDE, OWNER).is_err());
        }
        fs::write(root.join(BASE), "[broken").unwrap();
        assert!(reconcile(root, BASE, OVERRIDE, OWNER).is_err());
        assert!(!root.join("config.d").exists());
    }

    #[test]
    fn refuses_symlinked_directories_and_files() {
        let directory = fixture();
        let outside = TempDir::new().unwrap();
        let root = directory.path();
        symlink(outside.path(), root.join("config.d")).unwrap();
        assert!(reconcile(root, BASE, OVERRIDE, OWNER).is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        fs::remove_file(root.join("config.d")).unwrap();
        reconcile(root, BASE, OVERRIDE, OWNER).unwrap();
        let target = root.join("config.d").join(DROP_IN);
        fs::remove_file(&target).unwrap();
        symlink(root.join(BASE), &target).unwrap();
        assert!(reconcile(root, BASE, OVERRIDE, OWNER).is_err());
        assert_eq!(fs::read_to_string(root.join(BASE)).unwrap(), INITIAL);
    }

    #[test]
    fn refuses_concurrent_directory_writer() {
        let directory = fixture();
        let lock = File::open(directory.path()).unwrap();
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        assert!(reconcile(directory.path(), BASE, OVERRIDE, OWNER).is_err());
        assert!(!directory.path().join("config.d").exists());
    }
}
