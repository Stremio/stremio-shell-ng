use std::{
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{self, Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{ensure, Context, Result};
use semver::Version;
use stremio_updater::{
    download_verified_installer, fetch_check_response, fetch_descriptor_bytes,
    os_verify::windows::{open_locked_for_verify, verify_windows_pe_handle, RevocationMode},
    rehash_open_file, verify_descriptor_bytes, TrustPolicy, VerifiedRelease, VerifyContext,
};
use url::Url;
use winapi::um::winbase::CREATE_BREAKAWAY_FROM_JOB;

use super::constants::APP_NAME;

pub struct Update {
    pub version: Version,
    file: PathBuf,
    staging_dir: PathBuf,
    release: VerifiedRelease,
}

impl Update {
    pub fn install(&self) -> Result<()> {
        let mut file = open_locked_for_verify(&self.file)?;
        rehash_open_file(&mut file, self.release.size, &self.release.sha256)?;
        verify_windows_pe_handle(&file, &self.file, RevocationMode::InstallCacheOnly)?;

        for entry in fs::read_dir(&self.staging_dir)? {
            let entry = entry?;
            ensure!(
                entry.path() == self.file && entry.file_type()?.is_file(),
                "Unexpected entry in update directory"
            );
        }
        let installer = Command::new(&self.file)
            .current_dir(&self.staging_dir)
            .args([
                "/SILENT",
                "/NOCANCEL",
                "/FORCECLOSEAPPLICATIONS",
                "/MERGETASKS=runapp",
            ])
            .creation_flags(CREATE_BREAKAWAY_FROM_JOB)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        drop(file);
        println!("Updater started. (PID {})", installer.id());
        Ok(())
    }

    pub fn cleanup(self) {
        remove_staging_dir(&self.staging_dir);
    }
}

fn updates_dir() -> Result<PathBuf> {
    let dir = dirs::data_local_dir()
        .context("Local app data directory is unavailable")?
        .join(APP_NAME)
        .join("updates");
    fs::create_dir_all(&dir)?;
    ensure!(
        fs::symlink_metadata(&dir)?.is_dir(),
        "Invalid updates directory"
    );
    Ok(dir)
}

fn remove_staging_dir(dir: &Path) {
    if let Err(error) = fs::remove_dir_all(dir) {
        eprintln!("Failed to remove {}: {error}", dir.display());
    }
}

pub fn cleanup_updates() -> Result<()> {
    for entry in fs::read_dir(updates_dir()?)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_staging_dir(&entry.path());
        }
    }
    Ok(())
}

pub fn autoupdate(endpoint: &Url, release_candidate: bool, force_update: bool) -> Result<Update> {
    let policy = TrustPolicy::production();
    let product = env!("CARGO_PKG_NAME");
    let response = fetch_check_response(endpoint, product, &policy)?;
    let descriptor = fetch_descriptor_bytes(&response.version_desc, &policy)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let context = VerifyContext {
        product: product.into(),
        channel: if release_candidate { "rc" } else { "stable" }.into(),
        arch: env!("ARCH").into(),
        current_version: env!("CARGO_PKG_VERSION").parse()?,
        allow_same_version: force_update,
        now_unix: now.as_secs() as i64,
    };
    let release = verify_descriptor_bytes(&descriptor, &context, &policy)?;
    ensure!(
        Version::parse(&response.version)? == release.version,
        "Mismatched update versions"
    );

    let staging_dir = updates_dir()?.join(format!("{}-{}", process::id(), now.as_nanos()));
    fs::create_dir(&staging_dir)?;
    let file = download_and_verify(&release, &staging_dir, &policy)
        .inspect_err(|_| remove_staging_dir(&staging_dir))?;
    Ok(Update {
        version: release.version.clone(),
        file,
        staging_dir,
        release,
    })
}

fn download_and_verify(
    release: &VerifiedRelease,
    staging_dir: &Path,
    policy: &TrustPolicy,
) -> Result<PathBuf> {
    let dest = download_verified_installer(release, staging_dir, policy, |_, _| {})?;
    let file = open_locked_for_verify(&dest)?;
    verify_windows_pe_handle(&file, &dest, RevocationMode::BackgroundOnline)?;
    Ok(dest)
}
