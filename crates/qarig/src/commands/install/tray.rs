//! The tray next to an installed hub (ADR 0034). It has no data worth a careful stop, and
//! nothing depends on it: what goes wrong here is a warning, never a failed installation.

use std::time::{Duration, Instant};

use anyhow::Context as _;
use qarig_platform::service::{BackgroundProgram, LAUNCHER_LOCK_FILE_NAME, Service};
use qarig_platform::{DataDirLock, PlatformError, create_private_dir};

use crate::home::Home;

/// How long ending it may take.
const RELEASE: Duration = Duration::from_secs(20);

/// Registers the installed tray to start at login and starts it, the new one after an upgrade.
/// Whether it runs now.
pub async fn install(home: &Home) -> bool {
    let (spec, service) = match super::service_of(home, BackgroundProgram::Tray) {
        Ok(tray) if tray.0.program_path().is_file() => tray,
        _ => return false,
    };
    let installed = async {
        stop(home, service.as_ref()).await?;
        create_private_dir(&spec.program_dir())?;
        service.register()?;
        service.start()?;
        anyhow::Ok(())
    };
    match installed.await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("the icon in the notification area was not installed: {e:#}");
            false
        }
    }
}

/// Ends the tray and removes its start at login and its entry in the Start menu.
pub async fn uninstall(home: &Home) {
    let Ok((spec, service)) = super::service_of(home, BackgroundProgram::Tray) else {
        return;
    };
    let program = spec.program_path();
    let removed = async {
        stop(home, service.as_ref()).await?;
        service.unregister()?;
        if program.is_file() {
            // The tray made the entry, so it knows which one is its own.
            tokio::process::Command::new(&program)
                .arg("--forget")
                .arg(spec.data_dir())
                .status()
                .await
                .with_context(|| format!("cannot run {}", program.display()))?;
        }
        anyhow::Ok(())
    };
    if let Err(e) = removed.await {
        tracing::warn!("the icon in the notification area was not removed: {e:#}");
    }
}

/// Ends it with what starts it again.
async fn stop(home: &Home, service: &dyn Service) -> anyhow::Result<()> {
    let dir = home.service_spec(BackgroundProgram::Tray).program_dir();
    service.stop()?;
    if !dir.is_dir() {
        return Ok(());
    }
    let deadline = Instant::now() + RELEASE;
    loop {
        match DataDirLock::acquire(&dir, LAUNCHER_LOCK_FILE_NAME) {
            Ok(_free) => return Ok(()),
            Err(PlatformError::Locked { .. }) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => return Err(anyhow::Error::from(e).context("the tray did not stop")),
        }
    }
}
