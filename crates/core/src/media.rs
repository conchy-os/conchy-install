use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, Result, bail};

pub const ROOT_SFS_CANDIDATES: &[&str] = &[
    "/run/initramfs/live/LiveOS/conchy-root.sfs",
    "/run/live/medium/LiveOS/conchy-root.sfs",
    "/opt/conchy/conchy-root.sfs",
];

pub const LOCAL_REPO_CANDIDATES: &[&str] = &[
    "/run/initramfs/live/LiveOS/conchy-repo",
    "/run/live/medium/LiveOS/conchy-repo",
    "/var/cache/conchy-repo",
    "/opt/conchy/repo",
];

pub const LIVE_BOOT_DIR_CANDIDATES: &[&str] =
    &["/run/initramfs/live/boot", "/run/live/medium/boot"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveMediaPaths {
    pub live_dir: PathBuf,
    pub root_sfs: PathBuf,
    pub sha256sums: Option<PathBuf>,
    pub local_repo: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaVerifyState {
    NotApplicable,
    Verifying,
    Verified { checked_files: usize },
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StreamProgress {
    pub bytes_written: u64,
    pub total_bytes: u64,
    pub mib_per_sec: f64,
}

/// Discovers bundled `conchy-root.sfs`, `SHA256SUMS`, and offline delta repo on the ISO.
pub fn discover_live_media() -> Option<LiveMediaPaths> {
    discover_live_media_from(ROOT_SFS_CANDIDATES, LOCAL_REPO_CANDIDATES)
}

pub fn discover_live_media_from(
    root_sfs_candidates: &[&str],
    local_repo_candidates: &[&str],
) -> Option<LiveMediaPaths> {
    let root_sfs = root_sfs_candidates
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())?;
    let live_dir = root_sfs.parent()?.to_path_buf();
    let sha_candidate = live_dir.join("SHA256SUMS");
    let sha256sums = sha_candidate.is_file().then_some(sha_candidate);
    let local_repo = local_repo_candidates
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_dir());
    Some(LiveMediaPaths {
        live_dir,
        root_sfs,
        sha256sums,
        local_repo,
    })
}

/// Verifies `SHA256SUMS` inside the ISO `LiveOS` directory via `sha256sum -c`.
/// Reading `conchy-root.sfs` sequentially also warms the Linux page cache.
pub fn verify_live_media(media: &LiveMediaPaths) -> MediaVerifyState {
    let Some(sums_path) = &media.sha256sums else {
        return MediaVerifyState::NotApplicable;
    };
    let Ok(contents) = fs::read_to_string(sums_path) else {
        return MediaVerifyState::Failed(format!("failed to read {}", sums_path.display()));
    };
    let checked_files = contents
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .count();
    if checked_files == 0 {
        return MediaVerifyState::NotApplicable;
    }

    let output = Command::new("sha256sum")
        .args(["-c", "--strict"])
        .arg(sums_path)
        .current_dir(&media.live_dir)
        .output();
    match output {
        Ok(out) if out.status.success() => MediaVerifyState::Verified { checked_files },
        Ok(out) => {
            let msg = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            MediaVerifyState::Failed(format!(
                "Install media checksum failed (please re-flash USB): {}",
                msg.trim()
            ))
        }
        Err(err) => MediaVerifyState::Failed(format!("failed to run sha256sum: {err}")),
    }
}

/// Streams a raw Btrfs filesystem image sequentially onto a target block device
/// in 4 MiB chunks. Zero blocks are intentionally written (never skipped) so
/// fresh LUKS2 volumes and non-zeroed SSDs never retain stale/random ciphertext.
pub fn stream_image_to_device<F>(
    src_path: &Path,
    dst_path: &Path,
    mut on_progress: F,
) -> Result<u64>
where
    F: FnMut(StreamProgress),
{
    const CHUNK_SIZE: usize = 4 * 1024 * 1024;

    let mut src = File::open(src_path)
        .with_context(|| format!("failed to open root image {}", src_path.display()))?;
    let total_bytes = src
        .metadata()
        .with_context(|| format!("failed to stat {}", src_path.display()))?
        .len();
    if total_bytes == 0 {
        bail!("root image {} is empty", src_path.display());
    }

    let mut dst = OpenOptions::new()
        .write(true)
        .open(dst_path)
        .with_context(|| {
            format!(
                "failed to open target device {} for writing",
                dst_path.display()
            )
        })?;

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut bytes_written: u64 = 0;
    let started = Instant::now();
    let mut last_report = Instant::now();

    loop {
        let n = src
            .read(&mut buf)
            .with_context(|| format!("failed reading from {}", src_path.display()))?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])
            .with_context(|| format!("failed writing to {}", dst_path.display()))?;
        bytes_written += n as u64;

        let now = Instant::now();
        if now.duration_since(last_report).as_millis() >= 200 || bytes_written == total_bytes {
            let elapsed = now.duration_since(started).as_secs_f64().max(0.001);
            let mib_per_sec = (bytes_written as f64 / (1024.0 * 1024.0)) / elapsed;
            on_progress(StreamProgress {
                bytes_written,
                total_bytes,
                mib_per_sec,
            });
            last_report = now;
        }
    }

    dst.sync_all()
        .with_context(|| format!("failed to fsync {}", dst_path.display()))?;
    Ok(bytes_written)
}

/// Generates a random RFC 4122 UUIDv4 from Linux `/proc/sys/kernel/random/uuid`.
pub fn generate_fresh_uuid() -> Result<String> {
    let raw = fs::read_to_string("/proc/sys/kernel/random/uuid")
        .context("failed to read /proc/sys/kernel/random/uuid")?;
    let uuid = raw.trim().to_string();
    if uuid.len() < 32 {
        bail!("unexpected kernel UUID '{uuid}'");
    }
    Ok(uuid)
}

/// Builds the kernel command line used to kexec from TUI installer mode into "Just Try" Live mode.
pub fn build_just_try_cmdline(current_cmdline: &str) -> String {
    let mut tokens: Vec<String> = current_cmdline
        .split_whitespace()
        .filter(|tok| {
            !tok.starts_with("rd.live.squashimg=")
                && *tok != "rd.live.ram"
                && !tok.starts_with("conchy.mode=")
                && !tok.starts_with("live.user=")
                && !tok.starts_with("live.shell=")
                && !tok.starts_with("BOOT_IMAGE=")
        })
        .map(String::from)
        .collect();

    if !tokens
        .iter()
        .any(|t| t == "rd.overlay=1" || t == "rd.overlayfs=1")
    {
        tokens.push("rd.overlay=1".into());
    }
    tokens.push("rd.live.squashimg=conchy-root.sfs".into());
    tokens.push("conchy.mode=live".into());
    tokens.push("live.user=conchy".into());
    tokens.push("live.shell=/bin/bash".into());
    tokens.join(" ")
}

fn run_kexec_load(args: &[String]) -> Result<(), String> {
    let output = Command::new("kexec")
        .args(args)
        .output()
        .map_err(|e| format!("failed to spawn kexec: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let detail = if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        format!("status {}", output.status)
    };
    Err(detail)
}

/// Switches into "Just Try" Live desktop mode immediately using `kexec`,
/// bypassing BIOS/UEFI POST and discarding installer.sfs from RAM with zero overhead.
pub fn trigger_kexec_just_try() -> Result<()> {
    let boot_dir = LIVE_BOOT_DIR_CANDIDATES
        .iter()
        .map(PathBuf::from)
        .find(|d| d.join("vmlinuz").is_file() && d.join("initrd").is_file())
        .context("live boot files (vmlinuz/initrd) not found under /run/initramfs/live/boot")?;

    let vmlinuz = boot_dir.join("vmlinuz");
    let initrd = boot_dir.join("initrd");
    let current = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let append = build_just_try_cmdline(&current);

    let initrd_arg = format!("--initrd={}", initrd.display());
    let append_arg = format!("--append={append}");
    let vmlinuz_arg = vmlinuz.display().to_string();

    // Prefer kexec_file_load (-s -l) for clean UEFI/Secure Boot handover; fall back to legacy kexec_load (-l).
    let file_load_args = vec![
        "-s".into(),
        "-l".into(),
        vmlinuz_arg.clone(),
        initrd_arg.clone(),
        append_arg.clone(),
    ];
    if let Err(file_err) = run_kexec_load(&file_load_args) {
        let legacy_args = vec!["-l".into(), vmlinuz_arg, initrd_arg, append_arg];
        if let Err(legacy_err) = run_kexec_load(&legacy_args) {
            bail!("kexec -s -l failed ({file_err}); fallback kexec -l failed ({legacy_err})");
        }
    }

    let _ = Command::new("sync").status();
    let exec_out = Command::new("kexec")
        .arg("-e")
        .output()
        .context("failed to execute kexec -e")?;
    if !exec_out.status.success() {
        let stderr = String::from_utf8_lossy(&exec_out.stderr).trim().to_string();
        bail!(
            "kexec -e failed ({}): {stderr}",
            exec_out.status
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn streams_image_bytes_faithfully() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("rootfs.img");
        let dst = tmp.path().join("target.raw");
        let mut payload = vec![0u8; 5 * 1024 * 1024];
        payload[0] = 0xAB;
        payload[4 * 1024 * 1024 + 17] = 0xCD;
        fs::write(&src, &payload).unwrap();
        File::create(&dst).unwrap();

        let mut last_written = 0;
        let total = stream_image_to_device(&src, &dst, |p| {
            last_written = p.bytes_written;
            assert_eq!(p.total_bytes, payload.len() as u64);
        })
        .unwrap();

        assert_eq!(total, payload.len() as u64);
        assert_eq!(last_written, payload.len() as u64);
        assert_eq!(fs::read(&dst).unwrap(), payload);
    }

    #[test]
    fn rewrites_cmdline_for_just_try() {
        let orig = "BOOT_IMAGE=/boot/vmlinuz root=live:CDLABEL=CONCHY_LIVE ro rd.overlay=1 rd.live.ram rd.live.squashimg=installer.sfs conchy.mode=install quiet";
        let live = build_just_try_cmdline(orig);
        assert!(live.contains("rd.live.squashimg=conchy-root.sfs"));
        assert!(live.contains("conchy.mode=live"));
        assert!(live.contains("live.user=conchy"));
        assert!(!live.contains("installer.sfs"));
        assert!(!live.contains("conchy.mode=install"));
        assert!(!live.contains("rd.live.ram"));
    }
}
