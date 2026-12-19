use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use chrono::Utc;

use crate::answers::{InstallAnswers, InstallSource};
use crate::disks::split_partition_device;
use crate::media::{
    MediaVerifyState, StreamProgress, discover_live_media, generate_fresh_uuid,
    stream_image_to_device, verify_live_media,
};
use crate::network::check_network_status;
use crate::plan::{InstallPlan, PartitionMode, build_install_plan, render_target_configs};
use crate::software::{
    FLATHUB_REPO_URL, FinishAppsConfig, OptionalSoftwareOption, SoftwareInstallMethod,
    render_zcode_install_script, resolve_optional_software, write_finish_apps_artifacts,
};

pub const DEFAULT_USER_GROUPS: &[&str] = &[
    "wheel",
    "video",
    "input",
    "audio",
    "network",
    "bluetooth",
    "_seatd",
    "docker",
];

pub const OPTIONAL_RUNIT_SERVICES: &[&str] = &["docker", "bluetoothd"];

#[derive(Debug, Clone)]
pub enum InstallEvent {
    Step(String),
    StreamProgress(StreamProgress),
}

pub struct InstallLogger {
    file: File,
    pub path: PathBuf,
}

impl InstallLogger {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create log dir {}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .with_context(|| format!("failed to open install log {}", path.display()))?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    pub fn line(&mut self, msg: &str) {
        let ts = Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
        let _ = writeln!(self.file, "[{ts}] {msg}");
        let _ = self.file.flush();
    }
}

struct CleanupGuard {
    mount_points: Vec<PathBuf>,
    luks_opened: bool,
}

impl CleanupGuard {
    fn unmount_all(&mut self) {
        for mp in self.mount_points.drain(..).rev() {
            let _ = Command::new("umount").arg("-l").arg(&mp).status();
        }
        if self.luks_opened {
            let _ = Command::new("cryptsetup")
                .args(["close", "cryptroot"])
                .status();
            self.luks_opened = false;
        }
    }
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        self.unmount_all();
    }
}

/// Runs the full installation plan (or simulates without touching block devices when `dry_run` is true).
pub fn execute_install<F>(
    answers: &InstallAnswers,
    dry_run: bool,
    mut progress: F,
) -> Result<InstallPlan>
where
    F: FnMut(&str),
{
    execute_install_with_events(answers, dry_run, |ev| {
        if let InstallEvent::Step(msg) = ev {
            progress(&msg);
        }
    })
}

/// Runs the full installation plan, emitting structured step and streaming progress events.
pub fn execute_install_with_events<F>(
    answers: &InstallAnswers,
    dry_run: bool,
    mut on_event: F,
) -> Result<InstallPlan>
where
    F: FnMut(InstallEvent),
{
    answers.validate()?;
    let plan = build_install_plan(answers);
    let mut logger = InstallLogger::open(&answers.log_path)?;

    macro_rules! step {
        ($msg:expr) => {{
            let msg_s: &str = $msg;
            logger.line(msg_s);
            on_event(InstallEvent::Step(msg_s.to_string()));
        }};
    }

    let live_media = discover_live_media();
    let use_image_deploy = match answers.install_source {
        InstallSource::Image => {
            if live_media.is_none() {
                bail!("install_source=image requested, but conchy-root.sfs was not found on media");
            }
            true
        }
        InstallSource::Xbps => false,
        InstallSource::Auto => live_media.is_some(),
    };

    let source_label = if use_image_deploy {
        "btrfs-image"
    } else {
        "xbps"
    };
    match &plan.partition_mode {
        PartitionMode::WholeDisk => step!(&format!(
            "Starting Conchy OS installation on {} (mode={source_label}, LUKS2={}, hibernation={} MiB, home_snap={})",
            answers.disk.display(),
            plan.encrypt_luks,
            plan.swap_size_mib,
            plan.enable_home_snapshots
        )),
        PartitionMode::ExistingPartitions {
            esp_partition,
            root_partition,
        } => step!(&format!(
            "Starting Conchy OS installation on existing partitions ESP={} Root={} (mode={source_label}, LUKS2={}, hibernation={} MiB, home_snap={})",
            esp_partition.display(),
            root_partition.display(),
            plan.encrypt_luks,
            plan.swap_size_mib,
            plan.enable_home_snapshots
        )),
    }

    if dry_run {
        step!("Dry-run enabled: rendering target configurations without modifying disks");
        let cfgs = render_target_configs(
            answers,
            &plan,
            "0000-0000",
            "00000000-0000-0000-0000-000000000000",
            plan.encrypt_luks
                .then_some("11111111-1111-1111-1111-111111111111"),
            plan.enable_hibernation.then_some(123456),
            "6.18.0_1",
        );
        step!(&format!("Generated fstab ({} bytes)", cfgs.fstab.len()));
        step!(&format!(
            "Generated limine.conf ({} bytes)",
            cfgs.limine_conf.len()
        ));
        if !answers.optional_software.is_empty() {
            step!(&format!(
                "Selected optional software ({}): {}",
                answers.optional_software.len(),
                answers.optional_software.join(", ")
            ));
        }
        step!("Dry-run completed cleanly.");
        return Ok(plan);
    }

    match &plan.partition_mode {
        PartitionMode::WholeDisk => {
            if !answers.disk.exists() {
                bail!("target block device {} not found", answers.disk.display());
            }
        }
        PartitionMode::ExistingPartitions {
            esp_partition,
            root_partition,
        } => {
            if !esp_partition.exists() {
                bail!("target ESP partition {} not found", esp_partition.display());
            }
            if !root_partition.exists() {
                bail!(
                    "target root partition {} not found",
                    root_partition.display()
                );
            }
        }
    }

    // Pre-flight media integrity check BEFORE touching the user's disk.
    if use_image_deploy
        && !answers.skip_media_verify
        && let Some(media) = &live_media
        && media.sha256sums.is_some()
    {
        step!("Verifying install media SHA-256 checksums before touching disk");
        match verify_live_media(media) {
            MediaVerifyState::Verified { checked_files } => {
                step!(&format!(
                    "Install media verified cleanly ({checked_files} files)"
                ));
            }
            MediaVerifyState::NotApplicable => {}
            MediaVerifyState::Verifying => {}
            MediaVerifyState::Failed(err) => {
                bail!("Pre-flight media verification failed (disk untouched): {err}");
            }
        }
    }

    let mut guard = CleanupGuard {
        mount_points: Vec::new(),
        luks_opened: false,
    };

    match &plan.partition_mode {
        PartitionMode::WholeDisk => {
            step!("Wiping existing partition table and creating GPT ESP + root");
            let _ = run_cmd(
                "wipefs",
                &["-a", &answers.disk.to_string_lossy()],
                &mut logger,
            );
            run_checked(
                "sgdisk",
                &[
                    "--zap-all",
                    "-n",
                    "1:0:+1024M",
                    "-t",
                    "1:ef00",
                    "-c",
                    "1:CONCHY_ESP",
                    "-n",
                    "2:0:0",
                    "-t",
                    "2:8300",
                    "-c",
                    "2:CONCHY_ROOT",
                    &answers.disk.to_string_lossy(),
                ],
                &mut logger,
            )?;
            let _ = run_cmd("partprobe", &[&answers.disk.to_string_lossy()], &mut logger);
            let _ = run_cmd("udevadm", &["settle"], &mut logger);
            wait_for_device(&plan.esp_partition)?;
            wait_for_device(&plan.root_partition)?;

            step!("Formatting EFI System Partition as FAT32");
            run_checked(
                "mkfs.fat",
                &[
                    "-F",
                    "32",
                    "-n",
                    "CONCHY_ESP",
                    &plan.esp_partition.to_string_lossy(),
                ],
                &mut logger,
            )?;
        }
        PartitionMode::ExistingPartitions { .. } => {
            step!(&format!(
                "Dual-boot mode: preserving partition table and existing ESP {} (formatting only root {})",
                plan.esp_partition.display(),
                plan.root_partition.display()
            ));
            wait_for_device(&plan.esp_partition)?;
            wait_for_device(&plan.root_partition)?;
        }
    }

    let luks_uuid = if plan.encrypt_luks {
        step!("Initializing LUKS2 container on root partition");
        let pass = answers.luks_passphrase.as_deref().unwrap_or_default();
        run_with_stdin(
            "cryptsetup",
            &[
                "luksFormat",
                "--type",
                "luks2",
                "--batch-mode",
                "-q",
                &plan.root_partition.to_string_lossy(),
                "-",
            ],
            pass,
            &mut logger,
        )?;
        run_with_stdin(
            "cryptsetup",
            &[
                "open",
                "--type",
                "luks2",
                "--allow-discards",
                "--persistent",
                &plan.root_partition.to_string_lossy(),
                "cryptroot",
                "-",
            ],
            pass,
            &mut logger,
        )?;
        guard.luks_opened = true;
        Some(blkid_uuid(&plan.root_partition)?)
    } else {
        None
    };

    let top_mount = PathBuf::from("/tmp/conchy-btrfs-top");
    let btrfs_uuid = if use_image_deploy {
        let media = live_media
            .as_ref()
            .context("conchy-root.sfs disappeared during installation")?;
        let sfs_mount = PathBuf::from("/tmp/conchy-root-sfs");
        fs::create_dir_all(&sfs_mount)?;
        step!("Mounting pre-built Btrfs root image (conchy-root.sfs)");
        run_checked(
            "mount",
            &[
                "-o",
                "ro,loop",
                &media.root_sfs.to_string_lossy(),
                &sfs_mount.to_string_lossy(),
            ],
            &mut logger,
        )?;
        guard.mount_points.push(sfs_mount.clone());

        let raw_img = sfs_mount.join("LiveOS/rootfs.img");
        if !raw_img.is_file() {
            bail!(
                "pre-built Btrfs image missing inside {}: expected LiveOS/rootfs.img",
                media.root_sfs.display()
            );
        }

        step!("Streaming pre-built Btrfs image onto target partition");
        let written = stream_image_to_device(&raw_img, &plan.btrfs_device, |sp| {
            on_event(InstallEvent::StreamProgress(sp));
        })?;
        step!(&format!(
            "Streamed {:.1} MiB to {}",
            written as f64 / (1024.0 * 1024.0),
            plan.btrfs_device.display()
        ));

        // Unmount squashfs before tuning Btrfs.
        let _ = run_cmd("umount", &[&sfs_mount.to_string_lossy()], &mut logger);
        guard.mount_points.retain(|p| p != &sfs_mount);

        // Assign a fresh Btrfs fsid BEFORE first mount so the kernel never collides
        // with a loop-mounted Live image when installing from "Just Try" mode.
        step!("Assigning fresh Btrfs UUID and expanding filesystem to fill partition");
        let fresh_uuid = generate_fresh_uuid()?;
        run_checked(
            "btrfstune",
            &[
                "-f",
                "-U",
                &fresh_uuid,
                &plan.btrfs_device.to_string_lossy(),
            ],
            &mut logger,
        )?;
        let _ = run_cmd("udevadm", &["settle"], &mut logger);

        fs::create_dir_all(&top_mount)?;
        guard.mount_points.push(top_mount.clone());
        run_checked(
            "mount",
            &[
                "-o",
                "subvolid=5",
                &plan.btrfs_device.to_string_lossy(),
                &top_mount.to_string_lossy(),
            ],
            &mut logger,
        )?;
        // Restore flat top-level subvolid=5 as default (required by snapper + rollback).
        run_checked(
            "btrfs",
            &[
                "subvolume",
                "set-default",
                "5",
                &top_mount.to_string_lossy(),
            ],
            &mut logger,
        )?;
        run_checked(
            "btrfs",
            &["filesystem", "resize", "max", &top_mount.to_string_lossy()],
            &mut logger,
        )?;
        for sub in &plan.subvolumes {
            let sub_path = top_mount.join(&sub.name);
            if !sub_path.exists() {
                run_checked(
                    "btrfs",
                    &["subvolume", "create", &sub_path.to_string_lossy()],
                    &mut logger,
                )?;
            }
        }
        ensure_at_mountpoints(&top_mount.join("@"))?;
        run_checked("umount", &[&top_mount.to_string_lossy()], &mut logger)?;
        guard.mount_points.retain(|p| p != &top_mount);
        blkid_uuid(&plan.btrfs_device)?
    } else {
        step!("Formatting Btrfs filesystem and creating flat subvolumes");
        run_checked(
            "mkfs.btrfs",
            &[
                "-f",
                "-L",
                "CONCHY_BTRFS",
                &plan.btrfs_device.to_string_lossy(),
            ],
            &mut logger,
        )?;
        let uuid = blkid_uuid(&plan.btrfs_device)?;

        fs::create_dir_all(&top_mount)?;
        guard.mount_points.push(top_mount.clone());
        run_checked(
            "mount",
            &[
                "-o",
                "subvolid=5",
                &plan.btrfs_device.to_string_lossy(),
                &top_mount.to_string_lossy(),
            ],
            &mut logger,
        )?;

        for sub in &plan.subvolumes {
            let sub_path = top_mount.join(&sub.name);
            run_checked(
                "btrfs",
                &["subvolume", "create", &sub_path.to_string_lossy()],
                &mut logger,
            )?;
        }
        ensure_at_mountpoints(&top_mount.join("@"))?;
        run_checked("umount", &[&top_mount.to_string_lossy()], &mut logger)?;
        guard.mount_points.retain(|p| p != &top_mount);
        uuid
    };
    let esp_uuid = blkid_uuid(&plan.esp_partition)?;

    step!("Mounting target subvolumes and ESP");
    fs::create_dir_all(&answers.root_mount)?;
    for sub in &plan.subvolumes {
        let target = if sub.mountpoint == "/" {
            answers.root_mount.clone()
        } else {
            answers
                .root_mount
                .join(sub.mountpoint.trim_start_matches('/'))
        };
        fs::create_dir_all(&target)?;
        let opts = format!("{},subvol={}", sub.options, sub.name);
        run_checked(
            "mount",
            &[
                "-o",
                &opts,
                &plan.btrfs_device.to_string_lossy(),
                &target.to_string_lossy(),
            ],
            &mut logger,
        )?;
        guard.mount_points.push(target.clone());
        if sub.nocow {
            let _ = run_cmd("chattr", &["+C", &target.to_string_lossy()], &mut logger);
        }
    }
    let snaps_mount = answers.root_mount.join(".snapshots");
    let _ = fs::set_permissions(&snaps_mount, fs::Permissions::from_mode(0o750));

    let boot_mount = answers.root_mount.join("boot");
    fs::create_dir_all(&boot_mount)?;
    run_checked(
        "mount",
        &[
            "-o",
            "umask=0077",
            &plan.esp_partition.to_string_lossy(),
            &boot_mount.to_string_lossy(),
        ],
        &mut logger,
    )?;
    guard.mount_points.push(boot_mount.clone());

    let resume_offset = if plan.enable_hibernation && plan.swap_size_mib > 0 {
        step!("Creating Btrfs swapfile for hibernation");
        let swapfile = answers.root_mount.join("swap/swapfile");
        let size_arg = format!("{}m", plan.swap_size_mib);
        run_checked(
            "btrfs",
            &[
                "filesystem",
                "mkswapfile",
                "--size",
                &size_arg,
                &swapfile.to_string_lossy(),
            ],
            &mut logger,
        )?;
        let off = run_capture(
            "btrfs",
            &[
                "inspect-internal",
                "map-swapfile",
                "-r",
                &swapfile.to_string_lossy(),
            ],
            &mut logger,
        )?
        .trim()
        .parse::<u64>()
        .context("failed to parse resume_offset from btrfs inspect-internal")?;
        Some(off)
    } else {
        None
    };

    if use_image_deploy {
        // Restore stashed kernel images from @/usr/lib/conchy/boot-stash onto the FAT32 ESP.
        let stash_dir = answers.root_mount.join("usr/lib/conchy/boot-stash");
        if stash_dir.is_dir() {
            step!("Copying pre-built kernel files onto EFI System Partition");
            for entry in fs::read_dir(&stash_dir)? {
                let entry = entry?;
                let src = entry.path();
                if src.is_file() {
                    fs::copy(&src, boot_mount.join(entry.file_name()))?;
                }
            }
            let _ = fs::remove_dir_all(&stash_dir);
        }

        // Compute hardware/extra package delta against packages already baked into the image.
        let mut requested = answers.packages.clone();
        for extra in &answers.extra_packages {
            if !requested.contains(extra) {
                requested.push(extra.clone());
            }
        }
        let installed = query_installed_packages(&answers.root_mount);
        let delta = filter_missing_packages(&requested, &installed);

        if !delta.is_empty() {
            step!(&format!(
                "Installing {} delta packages ({})",
                delta.len(),
                delta.join(", ")
            ));
            copy_host_xbps_keys(&answers.root_mount)?;
            let repos = resolve_repositories(
                &answers.repositories,
                live_media.as_ref().and_then(|m| m.local_repo.as_deref()),
                answers.enable_online_repos,
            );
            run_xbps_install(
                &answers.root_mount,
                answers.xbps_cachedir.as_deref(),
                &repos,
                &delta,
                &mut logger,
            )?;
        } else {
            step!("All requested packages are already present in the Btrfs image (0 delta)");
        }
    } else {
        step!("Installing packages via xbps-install into target root");
        copy_host_xbps_keys(&answers.root_mount)?;
        let mut all_pkgs = answers.packages.clone();
        for extra in &answers.extra_packages {
            if !all_pkgs.contains(extra) {
                all_pkgs.push(extra.clone());
            }
        }
        let repos = resolve_repositories(
            &answers.repositories,
            live_media.as_ref().and_then(|m| m.local_repo.as_deref()),
            true,
        );
        run_xbps_install(
            &answers.root_mount,
            answers.xbps_cachedir.as_deref(),
            &repos,
            &all_pkgs,
            &mut logger,
        )?;
    }

    step!("Mounting chroot API filesystems");
    for (src, fstype, rel, bind) in [
        ("proc", "proc", "proc", false),
        ("sysfs", "sysfs", "sys", false),
        ("/dev", "", "dev", true),
        ("devpts", "devpts", "dev/pts", false),
    ] {
        let dst = answers.root_mount.join(rel);
        fs::create_dir_all(&dst)?;
        if bind {
            run_checked(
                "mount",
                &["--rbind", src, &dst.to_string_lossy()],
                &mut logger,
            )?;
            let _ = run_cmd(
                "mount",
                &["--make-rslave", &dst.to_string_lossy()],
                &mut logger,
            );
        } else {
            run_checked(
                "mount",
                &["-t", fstype, src, &dst.to_string_lossy()],
                &mut logger,
            )?;
        }
        guard.mount_points.push(dst);
    }
    let host_efivars = Path::new("/sys/firmware/efi/efivars");
    if host_efivars.is_dir() {
        let target_efivars = answers.root_mount.join("sys/firmware/efi/efivars");
        if fs::create_dir_all(&target_efivars).is_ok()
            && run_cmd(
                "mount",
                &[
                    "--bind",
                    &host_efivars.to_string_lossy(),
                    &target_efivars.to_string_lossy(),
                ],
                &mut logger,
            ) == 0
        {
            guard.mount_points.push(target_efivars);
        }
    }

    let kernel_version = discover_installed_kernel_version(&answers.root_mount, &boot_mount)?;
    let configs = render_target_configs(
        answers,
        &plan,
        &esp_uuid,
        &btrfs_uuid,
        luks_uuid.as_deref(),
        resume_offset,
        &kernel_version,
    );

    step!("Writing fstab, dracut, locale, snapper, greetd, and limine.conf");
    fs::write(answers.root_mount.join("etc/fstab"), &configs.fstab)?;
    if let Some(ct) = &configs.crypttab {
        fs::write(answers.root_mount.join("etc/crypttab"), ct)?;
    }
    let dracut_dir = answers.root_mount.join("etc/dracut.conf.d");
    fs::create_dir_all(&dracut_dir)?;
    fs::write(
        dracut_dir.join("10-conchy-resume.conf"),
        &configs.dracut_conf,
    )?;
    if let Some(plymouth) = &configs.plymouth_conf {
        let plymouth_dir = answers.root_mount.join("etc/plymouth");
        fs::create_dir_all(&plymouth_dir)?;
        fs::write(plymouth_dir.join("plymouthd.conf"), plymouth)?;
    }
    if let Some(sb_cfg) = &configs.secureboot_conf {
        let conchy_etc = answers.root_mount.join("etc/conchy");
        fs::create_dir_all(&conchy_etc)?;
        fs::write(conchy_etc.join("secureboot.conf"), sb_cfg)?;
    }
    fs::write(
        answers.root_mount.join("etc/hostname"),
        format!("{}\n", answers.hostname),
    )?;
    fs::write(answers.root_mount.join("etc/rc.conf"), &configs.rc_conf)?;
    fs::write(
        answers.root_mount.join("etc/locale.conf"),
        &configs.locale_conf,
    )?;

    let localtime = answers.root_mount.join("etc/localtime");
    let _ = fs::remove_file(&localtime);
    let _ = std::os::unix::fs::symlink(
        format!("/usr/share/zoneinfo/{}", answers.timezone),
        &localtime,
    );

    configure_libc_locales(
        &answers.root_mount,
        &answers.locale,
        answers.include_russian_locale,
    )?;

    fs::create_dir_all(answers.root_mount.join("etc/conf.d"))?;
    fs::write(
        answers.root_mount.join("etc/conf.d/snapper"),
        &configs.snapper_sysconf,
    )?;
    fs::create_dir_all(answers.root_mount.join("etc/snapper/configs"))?;
    fs::write(
        answers.root_mount.join("etc/snapper/configs/root"),
        &configs.snapper_root_config,
    )?;
    if let Some(home_cfg) = &configs.snapper_home_config {
        // Snapper's home configuration needs its own nested Btrfs subvolume.
        let home_snapshots = answers.root_mount.join("home/.snapshots");
        let home_snapshots_str = home_snapshots.to_string_lossy();
        if !home_snapshots.exists() {
            run_checked(
                "btrfs",
                &["subvolume", "create", &home_snapshots_str],
                &mut logger,
            )?;
        } else {
            run_checked(
                "btrfs",
                &["subvolume", "show", &home_snapshots_str],
                &mut logger,
            )?;
        }
        fs::set_permissions(&home_snapshots, fs::Permissions::from_mode(0o750))?;
        fs::write(
            answers.root_mount.join("etc/snapper/configs/home"),
            home_cfg,
        )?;
    }
    fs::create_dir_all(answers.root_mount.join("etc/greetd"))?;
    fs::write(
        answers.root_mount.join("etc/greetd/config.toml"),
        &configs.greetd_config,
    )?;
    let preserve_existing_fallback = matches!(
        plan.partition_mode,
        PartitionMode::ExistingPartitions { .. }
    );
    let limine_conf_path = boot_mount.join("limine.conf");
    if preserve_existing_fallback && limine_conf_path.exists() {
        let backup = boot_mount.join("limine.conf.pre-conchy.bak");
        if !backup.exists() {
            let _ = fs::copy(&limine_conf_path, &backup);
        }
    }
    fs::write(&limine_conf_path, &configs.limine_conf)?;

    step!("Installing Limine UEFI bootloader");
    let limine_efi = answers.root_mount.join("usr/share/limine/BOOTX64.EFI");
    if !limine_efi.exists() {
        bail!(
            "Limine EFI binary missing inside target rootfs at {}",
            limine_efi.display()
        );
    }
    install_limine_efi(&limine_efi, &boot_mount, preserve_existing_fallback)?;
    let (efi_disk, efi_part) = match &plan.partition_mode {
        PartitionMode::WholeDisk => (answers.disk.clone(), 1u32),
        PartitionMode::ExistingPartitions { esp_partition, .. } => {
            split_partition_device(esp_partition).unwrap_or_else(|| (answers.disk.clone(), 1u32))
        }
    };
    let efi_part_str = efi_part.to_string();
    let efiboot_rc = run_cmd(
        "efibootmgr",
        &[
            "--create",
            "--disk",
            &efi_disk.to_string_lossy(),
            "--part",
            &efi_part_str,
            "--label",
            "Conchy OS",
            "--loader",
            "\\EFI\\limine\\BOOTX64.EFI",
        ],
        &mut logger,
    );
    if preserve_existing_fallback
        && boot_mount.join("EFI/BOOT/BOOTX64.EFI").exists()
        && efiboot_rc != 0
    {
        bail!(
            "Dual-boot install preserved existing EFI/BOOT/BOOTX64.EFI, but failed to register UEFI boot entry via efibootmgr (exit code {efiboot_rc}). Register \\EFI\\limine\\BOOTX64.EFI manually or enable UEFI NVRAM access."
        );
    }

    step!("Configuring user account, locales, initramfs, conchy-system, and initial snapshot");
    fs::create_dir_all(answers.root_mount.join("etc/sudoers.d"))?;
    fs::write(
        answers.root_mount.join("etc/sudoers.d/wheel"),
        "%wheel ALL=(ALL:ALL) ALL\n",
    )?;
    fs::set_permissions(
        answers.root_mount.join("etc/sudoers.d/wheel"),
        fs::Permissions::from_mode(0o440),
    )?;

    let root_str = answers.root_mount.to_string_lossy().into_owned();
    if use_image_deploy {
        if needs_locale_regen(&answers.locale, answers.include_russian_locale) {
            step!("Regenerating glibc locales for selected language configuration");
            let _ = run_cmd(
                "chroot",
                &[
                    &root_str,
                    "/usr/bin/xbps-reconfigure",
                    "-f",
                    "glibc-locales",
                ],
                &mut logger,
            );
        }
        // Generate the host-only zstd initramfs directly instead of reconfiguring 600+ packages.
        step!(&format!(
            "Generating host-only zstd initramfs for kernel {kernel_version}"
        ));
        let initrd_target = format!("/boot/initramfs-{kernel_version}.img");
        run_checked(
            "chroot",
            &[
                &root_str,
                "/usr/bin/dracut",
                "--force",
                "--kver",
                &kernel_version,
                &initrd_target,
            ],
            &mut logger,
        )?;
    } else {
        let _ = run_cmd(
            "chroot",
            &[&root_str, "/usr/bin/xbps-reconfigure", "-f", "base-files"],
            &mut logger,
        );
        let _ = run_cmd(
            "chroot",
            &[
                &root_str,
                "/usr/bin/xbps-reconfigure",
                "-f",
                "glibc-locales",
            ],
            &mut logger,
        );
        let _ = run_cmd(
            "chroot",
            &[&root_str, "/usr/bin/xbps-reconfigure", "-fa"],
            &mut logger,
        );
    }

    let user_cmd = build_useradd_command(&answers.root_mount, &answers.username);
    run_checked(
        "chroot",
        &[&root_str, "/bin/sh", "-c", &user_cmd],
        &mut logger,
    )?;
    run_with_stdin(
        "chroot",
        &[&root_str, "/usr/bin/chpasswd"],
        &format!("{}:{}\n", answers.username, answers.password),
        &mut logger,
    )?;

    if answers.root_mount.join("usr/bin/conchy-system").exists() {
        run_checked(
            "chroot",
            &[&root_str, "conchy-system", "apply"],
            &mut logger,
        )?;
    }

    let enabled_services = enable_optional_runit_services(&answers.root_mount)?;
    if !enabled_services.is_empty() {
        step!(&format!(
            "Enabled runit services: {}",
            enabled_services.join(", ")
        ));
    }

    let finish_apps_note = install_optional_software_best_effort(
        answers,
        live_media.as_ref().and_then(|m| m.local_repo.as_deref()),
        &mut logger,
        &mut on_event,
    );

    if answers.root_mount.join("usr/bin/snapper").exists() {
        run_checked(
            "chroot",
            &[
                &root_str,
                "snapper",
                "--no-dbus",
                "-c",
                "root",
                "create",
                "-d",
                "initial-install",
            ],
            &mut logger,
        )?;
    }

    if plan.enable_secure_boot && answers.root_mount.join("usr/bin/conchy-system").exists() {
        step!("Configuring UEFI Secure Boot keys via sbctl");
        let mut sb_args = vec![
            root_str.as_str(),
            "conchy-system",
            "secureboot",
            "setup",
            "--esp",
            "/boot",
            "--skip-sign",
        ];
        if !answers.secure_boot_microsoft_keys {
            sb_args.push("--microsoft=false");
        }
        run_checked("chroot", &sb_args, &mut logger)?;
    }

    if plan.enable_tpm2 && answers.root_mount.join("usr/bin/conchy-system").exists() {
        let tpm_present = Path::new("/dev/tpmrm0").exists();
        let sb_already_active = is_uefi_secure_boot_active();
        if !tpm_present {
            step!(
                "Warning: /dev/tpmrm0 not detected; skipping TPM2 enrollment (dracut module installed)"
            );
        } else if plan.enable_secure_boot && !sb_already_active {
            step!(&format!(
                "Secure Boot will activate on next reboot (changing PCR 7); skipping pre-reboot TPM2 seal. \
                 After booting with Secure Boot active, run: sudo conchy-system tpm enroll --device {} --pcrs {}",
                plan.root_partition.display(),
                plan.tpm2_pcrs
            ));
            write_pending_tpm2_reminder(
                &answers.root_mount,
                &plan.root_partition,
                &plan.tpm2_pcrs,
            )?;
        } else if let (Some(pin), Some(pass)) = (
            answers.tpm2_pin.as_deref(),
            answers.luks_passphrase.as_deref(),
        ) {
            step!(&format!(
                "Enrolling TPM2+PIN LUKS2 token (PCR {})",
                plan.tpm2_pcrs
            ));
            let pin_tmp = answers.root_mount.join("tmp/.conchy-tpm-pin");
            let pass_tmp = answers.root_mount.join("tmp/.conchy-luks-pass");
            fs::write(&pin_tmp, pin)?;
            fs::write(&pass_tmp, pass)?;
            let _ = fs::set_permissions(&pin_tmp, fs::Permissions::from_mode(0o600));
            let _ = fs::set_permissions(&pass_tmp, fs::Permissions::from_mode(0o600));
            let dev_s = plan.root_partition.to_string_lossy().into_owned();
            let res = run_checked(
                "chroot",
                &[
                    &root_str,
                    "conchy-system",
                    "tpm",
                    "enroll",
                    "--device",
                    &dev_s,
                    "--pcrs",
                    &plan.tpm2_pcrs,
                    "--pin-file",
                    "/tmp/.conchy-tpm-pin",
                    "--passphrase-file",
                    "/tmp/.conchy-luks-pass",
                ],
                &mut logger,
            );
            let _ = fs::remove_file(&pin_tmp);
            let _ = fs::remove_file(&pass_tmp);
            res?;
        }
    }

    if answers.root_mount.join("usr/bin/conchy-snap-boot").exists() {
        run_checked(
            "chroot",
            &[&root_str, "conchy-snap-boot", "install-hook"],
            &mut logger,
        )?;
        let mut sync_args = vec![root_str.as_str(), "conchy-snap-boot", "sync"];
        if plan.enable_secure_boot {
            sync_args.push("--secure-boot");
        }
        run_checked("chroot", &sync_args, &mut logger)?;
    }

    // Persist install log into target /var/log/conchy-install.log.
    let target_log = answers.root_mount.join("var/log/conchy-install.log");
    let _ = fs::copy(&logger.path, &target_log);

    step!("Unmounting target filesystems");
    guard.unmount_all();
    if let Some(note) = finish_apps_note {
        step!(&note);
    }
    step!("Conchy OS installation finished cleanly.");
    Ok(plan)
}

/// Returns `/usr/bin/fish` if present inside `root_mount`, otherwise falls back to `/bin/bash`.
pub fn resolve_user_login_shell(root_mount: &Path) -> &'static str {
    if root_mount.join("usr/bin/fish").symlink_metadata().is_ok() {
        "/usr/bin/fish"
    } else {
        "/bin/bash"
    }
}

/// Filters [`DEFAULT_USER_GROUPS`] (including `docker`) to groups present in `<root>/etc/group`.
pub fn filter_existing_user_groups(root_mount: &Path) -> Vec<&'static str> {
    let group_file = root_mount.join("etc/group");
    let Ok(content) = fs::read_to_string(&group_file) else {
        return Vec::new();
    };
    let present: HashSet<&str> = content
        .lines()
        .filter_map(|line| line.split(':').next())
        .collect();
    DEFAULT_USER_GROUPS
        .iter()
        .copied()
        .filter(|g| present.contains(g))
        .collect()
}

/// Builds the chroot `useradd` command using the resolved login shell and existing target groups.
pub fn build_useradd_command(root_mount: &Path, username: &str) -> String {
    let shell = resolve_user_login_shell(root_mount);
    let groups = filter_existing_user_groups(root_mount);
    if groups.is_empty() {
        format!(
            "PATH=/usr/sbin:/usr/bin:/sbin:/bin; \
             if ! id -u {username} >/dev/null 2>&1; then \
               useradd -m -s {shell} {username}; \
             fi"
        )
    } else {
        let joined = groups.join(",");
        format!(
            "PATH=/usr/sbin:/usr/bin:/sbin:/bin; \
             if ! id -u {username} >/dev/null 2>&1; then \
               useradd -m -G {joined} -s {shell} {username}; \
             fi"
        )
    }
}

/// Enables optional runit services (`docker`, `bluetoothd`) in `<root>/etc/runit/runsvdir/default`
/// when their service directories exist under `<root>/etc/sv/`.
pub fn enable_optional_runit_services(root_mount: &Path) -> Result<Vec<String>> {
    let sv_dir = root_mount.join("etc/sv");
    let runsvdir = root_mount.join("etc/runit/runsvdir/default");
    let mut enabled = Vec::new();

    for svc in OPTIONAL_RUNIT_SERVICES {
        if sv_dir.join(svc).is_dir() {
            fs::create_dir_all(&runsvdir)?;
            let link_path = runsvdir.join(svc);
            if link_path.symlink_metadata().is_err() {
                std::os::unix::fs::symlink(format!("/etc/sv/{svc}"), &link_path)?;
            }
            enabled.push((*svc).to_string());
        }
    }

    Ok(enabled)
}

enum SavedResolvConf {
    None,
    File(Vec<u8>),
    Symlink(PathBuf),
}

struct ChrootResolvConfGuard {
    target: PathBuf,
    saved: SavedResolvConf,
}

impl ChrootResolvConfGuard {
    fn install(root_mount: &Path) -> Option<Self> {
        let host_bytes = fs::read("/etc/resolv.conf").ok()?;
        let target = root_mount.join("etc/resolv.conf");
        let saved = match target.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link_target = fs::read_link(&target).ok()?;
                let _ = fs::remove_file(&target);
                SavedResolvConf::Symlink(link_target)
            }
            Ok(_) => {
                let bytes = fs::read(&target).ok()?;
                let _ = fs::remove_file(&target);
                SavedResolvConf::File(bytes)
            }
            Err(_) => SavedResolvConf::None,
        };
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::write(&target, host_bytes).is_err() {
            return None;
        }
        Some(Self { target, saved })
    }
}

impl Drop for ChrootResolvConfGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.target);
        match &self.saved {
            SavedResolvConf::None => {}
            SavedResolvConf::File(bytes) => {
                let _ = fs::write(&self.target, bytes);
            }
            SavedResolvConf::Symlink(link_target) => {
                let _ = std::os::unix::fs::symlink(link_target, &self.target);
            }
        }
    }
}

fn is_network_available() -> bool {
    let status = check_network_status();
    if status.online {
        return true;
    }
    if !status.nmcli_available
        && let Ok(entries) = fs::read_dir("/sys/class/net")
    {
        for entry in entries.flatten() {
            if entry.file_name() == "lo" {
                continue;
            }
            if let Ok(state) = fs::read_to_string(entry.path().join("operstate"))
                && state.trim().eq_ignore_ascii_case("up")
            {
                return true;
            }
        }
    }
    false
}

fn resolve_optional_xbps_repositories(
    configured: &[String],
    discovered_local_repo: Option<&Path>,
    network_online: bool,
) -> Vec<String> {
    if network_online {
        return resolve_repositories(configured, discovered_local_repo, true);
    }
    let mut local_only = Vec::new();
    for repo in configured {
        if !repo.starts_with("http://")
            && !repo.starts_with("https://")
            && Path::new(repo).is_dir()
            && !local_only.contains(repo)
        {
            local_only.push(repo.clone());
        }
    }
    if let Some(local) = discovered_local_repo {
        let s = local.to_string_lossy().into_owned();
        if local.is_dir() && !local_only.contains(&s) {
            local_only.push(s);
        }
    }
    for local in [
        "/run/initramfs/live/LiveOS/conchy-repo",
        "/var/cache/conchy-repo",
        "/opt/conchy/repo",
        "/run/initramfs/live/conchy-repo",
    ] {
        let s = local.to_string();
        if Path::new(local).is_dir() && !local_only.contains(&s) {
            local_only.push(s);
        }
    }
    local_only
}

fn run_chroot_as_user_script(
    root_mount: &Path,
    username: &str,
    script_body: &str,
    logger: &mut InstallLogger,
) -> i32 {
    let script_host_path = root_mount.join("tmp/.conchy-opt-app.sh");
    let script_contents = format!(
        "#!/usr/bin/env bash\n\
         export HOME=\"/home/{username}\"\n\
         export USER=\"{username}\"\n\
         export LOGNAME=\"{username}\"\n\
         export PATH=\"/home/{username}/.local/bin:/home/{username}/.opencode/bin:/home/{username}/.antigravity/bin:/usr/local/bin:/usr/bin:/bin\"\n\
         {script_body}\n"
    );
    if fs::write(&script_host_path, script_contents).is_err() {
        return -1;
    }
    let _ = fs::set_permissions(&script_host_path, fs::Permissions::from_mode(0o644));

    let root_str = root_mount.to_string_lossy().into_owned();
    let has_timeout = root_mount
        .join("usr/bin/timeout")
        .symlink_metadata()
        .is_ok();
    let su_bin = if root_mount.join("usr/bin/su").symlink_metadata().is_ok() {
        "/usr/bin/su"
    } else {
        "/bin/su"
    };
    let rc = if has_timeout {
        run_cmd(
            "chroot",
            &[
                &root_str,
                "/usr/bin/timeout",
                "180",
                su_bin,
                "-s",
                "/bin/bash",
                username,
                "-c",
                "bash /tmp/.conchy-opt-app.sh",
            ],
            logger,
        )
    } else {
        run_cmd(
            "chroot",
            &[
                &root_str,
                su_bin,
                "-s",
                "/bin/bash",
                username,
                "-c",
                "bash /tmp/.conchy-opt-app.sh",
            ],
            logger,
        )
    };
    let _ = fs::remove_file(&script_host_path);
    rc
}

/// Returns `true` if `<root>/var/lib/flatpak/repo/config` already defines `[remote "flathub"]`.
pub(crate) fn is_flathub_remote_configured(root_mount: &Path) -> bool {
    let repo_config = root_mount.join("var/lib/flatpak/repo/config");
    let Ok(content) = fs::read_to_string(repo_config) else {
        return false;
    };
    content
        .lines()
        .any(|line| line.trim() == r#"[remote "flathub"]"#)
}

fn install_optional_software_best_effort<F>(
    answers: &InstallAnswers,
    local_repo: Option<&Path>,
    logger: &mut InstallLogger,
    on_event: &mut F,
) -> Option<String>
where
    F: FnMut(InstallEvent),
{
    install_optional_software_best_effort_with_network(
        answers,
        local_repo,
        is_network_available(),
        logger,
        on_event,
    )
}

fn install_optional_software_best_effort_with_network<F>(
    answers: &InstallAnswers,
    local_repo: Option<&Path>,
    network_online: bool,
    logger: &mut InstallLogger,
    on_event: &mut F,
) -> Option<String>
where
    F: FnMut(InstallEvent),
{
    macro_rules! emit {
        ($msg:expr) => {{
            let msg_s: &str = $msg;
            logger.line(msg_s);
            on_event(InstallEvent::Step(msg_s.to_string()));
        }};
    }

    let has_flatpak = answers
        .root_mount
        .join("usr/bin/flatpak")
        .symlink_metadata()
        .is_ok();
    let selected_items = resolve_optional_software(&answers.optional_software);
    let onlyoffice_selected = selected_items.iter().any(|item| item.id == "onlyoffice");
    let root_str = answers.root_mount.to_string_lossy().into_owned();

    let mut flathub_configured = has_flatpak && is_flathub_remote_configured(&answers.root_mount);
    let needs_flathub_setup = has_flatpak && !flathub_configured;

    let _resolv_guard = if network_online && (needs_flathub_setup || !selected_items.is_empty()) {
        ChrootResolvConfGuard::install(&answers.root_mount)
    } else {
        None
    };

    if needs_flathub_setup && network_online {
        emit!("Configuring Flathub Flatpak remote (best-effort)");
        let rc = run_cmd(
            "chroot",
            &[
                &root_str,
                "/usr/bin/flatpak",
                "remote-add",
                "--if-not-exists",
                "flathub",
                FLATHUB_REPO_URL,
            ],
            logger,
        );
        if rc == 0 {
            flathub_configured = true;
        } else {
            emit!(
                "Warning: Flathub remote setup failed (deferred to /usr/local/bin/conchy-finish-apps)"
            );
        }
    }

    let mut pending_items: Vec<OptionalSoftwareOption> = Vec::new();
    if !selected_items.is_empty() {
        let installed_xbps = query_installed_packages(&answers.root_mount);
        let xbps_repos =
            resolve_optional_xbps_repositories(&answers.repositories, local_repo, network_online);
        let mut xbps_keys_copied = false;

        for item in &selected_items {
            match &item.method {
                SoftwareInstallMethod::Xbps { packages } => {
                    let missing = filter_missing_packages(packages, &installed_xbps);
                    if missing.is_empty() {
                        emit!(&format!(
                            "Optional software '{}' already installed",
                            item.display_label()
                        ));
                        continue;
                    }
                    if xbps_repos.is_empty() {
                        emit!(&format!(
                            "Offline: deferring '{}' to /usr/local/bin/conchy-finish-apps",
                            item.display_label()
                        ));
                        pending_items.push(item.clone());
                        continue;
                    }
                    if !xbps_keys_copied {
                        let _ = copy_host_xbps_keys(&answers.root_mount);
                        xbps_keys_copied = true;
                    }
                    emit!(&format!(
                        "Installing optional software '{}' (best-effort)",
                        item.display_label()
                    ));
                    if run_xbps_install(
                        &answers.root_mount,
                        answers.xbps_cachedir.as_deref(),
                        &xbps_repos,
                        &missing,
                        logger,
                    )
                    .is_err()
                    {
                        emit!(&format!(
                            "Deferred '{}' to /usr/local/bin/conchy-finish-apps (unavailable offline / network error)",
                            item.display_label()
                        ));
                        pending_items.push(item.clone());
                    }
                }
                SoftwareInstallMethod::Flatpak {
                    app_id,
                    system_override_args,
                } => {
                    if !has_flatpak || !network_online || !flathub_configured {
                        emit!(&format!(
                            "Deferred '{}' to /usr/local/bin/conchy-finish-apps",
                            item.display_label()
                        ));
                        pending_items.push(item.clone());
                        continue;
                    }
                    emit!(&format!(
                        "Installing Flatpak '{}' (best-effort)",
                        item.display_label()
                    ));
                    let rc = run_cmd(
                        "chroot",
                        &[
                            &root_str,
                            "/usr/bin/flatpak",
                            "install",
                            "-y",
                            "--noninteractive",
                            "flathub",
                            app_id,
                        ],
                        logger,
                    );
                    if rc != 0 {
                        emit!(&format!(
                            "Deferred '{}' to /usr/local/bin/conchy-finish-apps (Flatpak install failed)",
                            item.display_label()
                        ));
                        pending_items.push(item.clone());
                        continue;
                    }
                    if !system_override_args.is_empty() {
                        let mut ov_args = vec![root_str.as_str(), "/usr/bin/flatpak"];
                        ov_args.extend(system_override_args.iter().map(String::as_str));
                        let ov_rc = run_cmd("chroot", &ov_args, logger);
                        if ov_rc != 0 {
                            emit!(&format!(
                                "Warning: Flatpak HiDPI override for '{}' failed (will retry in conchy-finish-apps)",
                                item.display_label()
                            ));
                            pending_items.push(item.clone());
                        }
                    }
                }
                SoftwareInstallMethod::OnlineScript { command, .. } => {
                    if !network_online {
                        emit!(&format!(
                            "Offline: deferring '{}' to /usr/local/bin/conchy-finish-apps",
                            item.display_label()
                        ));
                        pending_items.push(item.clone());
                        continue;
                    }
                    emit!(&format!(
                        "Installing '{}' as user '{}' (best-effort)",
                        item.display_label(),
                        answers.username
                    ));
                    let rc = run_chroot_as_user_script(
                        &answers.root_mount,
                        &answers.username,
                        command,
                        logger,
                    );
                    if rc != 0 {
                        emit!(&format!(
                            "Deferred '{}' to /usr/local/bin/conchy-finish-apps (network/geo-block error)",
                            item.display_label()
                        ));
                        pending_items.push(item.clone());
                    }
                }
                SoftwareInstallMethod::ZCodeDeb { url } => {
                    if !network_online {
                        emit!(&format!(
                            "Offline: deferring '{}' to /usr/local/bin/conchy-finish-apps",
                            item.display_label()
                        ));
                        pending_items.push(item.clone());
                        continue;
                    }
                    emit!(&format!(
                        "Installing '{}' as user '{}' (best-effort)",
                        item.display_label(),
                        answers.username
                    ));
                    let script = render_zcode_install_script(url);
                    let rc = run_chroot_as_user_script(
                        &answers.root_mount,
                        &answers.username,
                        &script,
                        logger,
                    );
                    if rc != 0 {
                        emit!(&format!(
                            "Deferred '{}' to /usr/local/bin/conchy-finish-apps (download/extract failed)",
                            item.display_label()
                        ));
                        pending_items.push(item.clone());
                    }
                }
            }
        }
    }

    let needs_flathub_in_finish = has_flatpak && !flathub_configured;
    if !pending_items.is_empty() || needs_flathub_in_finish {
        let cfg = FinishAppsConfig {
            username: &answers.username,
            configure_flathub: needs_flathub_in_finish,
            pending_items: &pending_items,
            onlyoffice_selected,
        };
        if let Err(err) = write_finish_apps_artifacts(&answers.root_mount, &cfg) {
            emit!(&format!(
                "Warning: failed to write /usr/local/bin/conchy-finish-apps: {err}"
            ));
            return None;
        }
        let summary = if pending_items.is_empty() {
            "Reminder: Flathub remote setup was saved to /usr/local/bin/conchy-finish-apps. After connecting online, run: conchy-finish-apps".to_string()
        } else {
            let names: Vec<&str> = pending_items.iter().map(|i| i.id.as_str()).collect();
            format!(
                "Reminder: Deferred optional software ({}) saved to /usr/local/bin/conchy-finish-apps. After rebooting and connecting online (or enabling VPNx with ';vpnx'), run: conchy-finish-apps",
                names.join(", ")
            )
        };
        return Some(summary);
    }

    if !selected_items.is_empty() {
        emit!("All selected optional software installed cleanly.");
    }
    None
}

pub(crate) fn install_limine_efi(
    limine_efi: &Path,
    boot_mount: &Path,
    preserve_existing_fallback: bool,
) -> Result<()> {
    let limine_dir = boot_mount.join("EFI/limine");
    fs::create_dir_all(&limine_dir)?;
    fs::copy(limine_efi, limine_dir.join("BOOTX64.EFI"))?;

    let fallback_dir = boot_mount.join("EFI/BOOT");
    let fallback_efi = fallback_dir.join("BOOTX64.EFI");
    if !preserve_existing_fallback || !fallback_efi.exists() {
        fs::create_dir_all(&fallback_dir)?;
        fs::copy(limine_efi, fallback_efi)?;
    }
    Ok(())
}

pub(crate) fn write_pending_tpm2_reminder(
    root_mount: &Path,
    root_partition: &Path,
    pcrs: &str,
) -> Result<()> {
    let state_dir = root_mount.join("var/lib/conchy");
    fs::create_dir_all(&state_dir)?;
    let marker = state_dir.join("pending-tpm2-enroll");
    fs::write(
        &marker,
        format!("device={}\npcrs={pcrs}\n", root_partition.display()),
    )?;

    let profile_dir = root_mount.join("etc/profile.d");
    fs::create_dir_all(&profile_dir)?;
    let script_path = profile_dir.join("90-conchy-tpm2-reminder.sh");
    let script = format!(
        "# Created by conchy-install when Secure Boot + TPM2 enrollment was deferred to post-reboot.\n\
         if [ -t 1 ] && [ -f /var/lib/conchy/pending-tpm2-enroll ]; then\n\
             printf '\\n[Conchy OS] TPM2 unlock enrollment is pending (deferred until Secure Boot is active).\\n'\n\
             printf '  Run: sudo conchy-system tpm enroll --device %s --pcrs %s\\n' '{}' '{}'\n\
             printf '  Remove /var/lib/conchy/pending-tpm2-enroll once enrolled to hide this reminder.\\n\\n'\n\
         fi\n",
        root_partition.display(),
        pcrs
    );
    fs::write(&script_path, script)?;
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o644))?;
    Ok(())
}

fn is_uefi_secure_boot_active() -> bool {
    let path =
        Path::new("/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c");
    fs::read(path)
        .ok()
        .and_then(|data| data.get(4).copied())
        .is_some_and(|b| b != 0)
}

fn ensure_at_mountpoints(at_dir: &Path) -> Result<()> {
    for rel in [
        "boot",
        "home",
        ".snapshots",
        "var/log",
        "var/cache",
        "swap",
        "dev",
        "proc",
        "sys",
        "tmp",
        "var/tmp",
    ] {
        fs::create_dir_all(at_dir.join(rel))?;
    }
    fs::set_permissions(at_dir.join("tmp"), fs::Permissions::from_mode(0o1777))?;
    fs::set_permissions(at_dir.join("var/tmp"), fs::Permissions::from_mode(0o1777))?;
    Ok(())
}

fn copy_host_xbps_keys(root_mount: &Path) -> Result<()> {
    let keys_dst = root_mount.join("var/db/xbps/keys");
    fs::create_dir_all(&keys_dst)?;
    if let Ok(entries) = fs::read_dir("/var/db/xbps/keys") {
        for e in entries.flatten() {
            if e.path().is_file() {
                let _ = fs::copy(e.path(), keys_dst.join(e.file_name()));
            }
        }
    }
    Ok(())
}

fn query_installed_packages(root_mount: &Path) -> HashSet<String> {
    let mut set = HashSet::new();
    let Ok(out) = Command::new("xbps-query")
        .args(["-r", &root_mount.to_string_lossy(), "-l"])
        .output()
    else {
        return set;
    };
    if !out.status.success() {
        return set;
    }
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(pkgver) = line.split_whitespace().nth(1)
            && let Some(name) = strip_xbps_version(pkgver)
        {
            set.insert(name.to_string());
        }
    }
    set
}

fn strip_xbps_version(pkgver: &str) -> Option<&str> {
    let idx = pkgver.rfind('-')?;
    (idx > 0).then_some(&pkgver[..idx])
}

pub(crate) fn filter_missing_packages(
    requested: &[String],
    installed: &HashSet<String>,
) -> Vec<String> {
    let mut delta = Vec::new();
    for pkg in requested {
        if !installed.contains(pkg) && !delta.contains(pkg) {
            delta.push(pkg.clone());
        }
    }
    delta
}

fn run_xbps_install(
    root_mount: &Path,
    cachedir: Option<&Path>,
    repos: &[String],
    packages: &[String],
    logger: &mut InstallLogger,
) -> Result<()> {
    let mut xbps_args: Vec<String> = vec![
        "-Sy".into(),
        "-r".into(),
        root_mount.to_string_lossy().into_owned(),
    ];
    if let Some(cache) = cachedir {
        xbps_args.push("-c".into());
        xbps_args.push(cache.to_string_lossy().into_owned());
    }
    for r in repos {
        xbps_args.push("-R".into());
        xbps_args.push(r.clone());
    }
    xbps_args.extend(packages.iter().cloned());
    let arg_refs: Vec<&str> = xbps_args.iter().map(String::as_str).collect();
    run_checked("xbps-install", &arg_refs, logger)
}

fn resolve_repositories(
    configured: &[String],
    discovered_local_repo: Option<&Path>,
    allow_online_fallback: bool,
) -> Vec<String> {
    if !configured.is_empty() {
        return configured.to_vec();
    }
    let mut repos = Vec::new();
    if let Some(local) = discovered_local_repo {
        repos.push(local.to_string_lossy().into_owned());
    }
    for local in [
        "/run/initramfs/live/LiveOS/conchy-repo",
        "/var/cache/conchy-repo",
        "/opt/conchy/repo",
        "/run/initramfs/live/conchy-repo",
    ] {
        let s = local.to_string();
        if Path::new(local).is_dir() && !repos.contains(&s) {
            repos.push(s);
        }
    }
    if allow_online_fallback || repos.is_empty() {
        for online in [
            "https://conchy-os.github.io/conchy-packages/x86_64",
            "https://repo-default.voidlinux.org/current",
            "https://repo-default.voidlinux.org/current/nonfree",
        ] {
            let s = online.to_string();
            if !repos.contains(&s) {
                repos.push(s);
            }
        }
    }
    repos
}

/// Returns `false` when the selected locale configuration matches the locales
/// pre-generated in `conchy-root.img` (`en_US.UTF-8` + `ru_RU.UTF-8`).
pub(crate) fn needs_locale_regen(locale: &str, include_russian_locale: bool) -> bool {
    let is_en = locale.starts_with("en_US");
    let is_ru = locale.starts_with("ru_RU");
    if is_ru {
        return false;
    }
    if is_en && include_russian_locale {
        return false;
    }
    true
}

fn configure_libc_locales(
    root_mount: &Path,
    locale: &str,
    include_russian_locale: bool,
) -> Result<()> {
    let locales_file = root_mount.join("etc/default/libc-locales");
    if !locales_file.is_file() {
        return Ok(());
    }
    let base = locale.split('.').next().unwrap_or(locale);
    let keep_ru = include_russian_locale || locale.starts_with("ru_RU");
    let content = fs::read_to_string(&locales_file)?;
    let updated: Vec<String> = content
        .lines()
        .map(|l| {
            let trimmed = l.trim_start_matches('#').trim_start();
            if trimmed.starts_with("en_US.UTF-8")
                || trimmed.starts_with(locale)
                || trimmed.starts_with(base)
            {
                trimmed.to_string()
            } else if trimmed.starts_with("ru_RU.UTF-8") {
                if keep_ru {
                    trimmed.to_string()
                } else {
                    format!("#{trimmed}")
                }
            } else {
                l.to_string()
            }
        })
        .collect();
    fs::write(&locales_file, updated.join("\n") + "\n")?;
    Ok(())
}

/// Compares two Void Linux kernel version strings (e.g. `7.3.0_1`, `6.18.0_1`, `6.9.0_1`)
/// using numeric-aware version comparison instead of lexicographical ordering.
pub(crate) fn compare_kernel_versions(a: &str, b: &str) -> Ordering {
    let (a_ver, a_rev) = a.split_once('_').unwrap_or((a, "0"));
    let (b_ver, b_rev) = b.split_once('_').unwrap_or((b, "0"));

    let mut a_parts = a_ver.split(['.', '-']);
    let mut b_parts = b_ver.split(['.', '-']);
    loop {
        match (a_parts.next(), b_parts.next()) {
            (Some(ap), Some(bp)) => {
                let ord = match (ap.parse::<u64>(), bp.parse::<u64>()) {
                    (Ok(an), Ok(bn)) => an.cmp(&bn),
                    _ => ap.cmp(bp),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => break,
        }
    }

    let rev_ord = match (a_rev.parse::<u64>(), b_rev.parse::<u64>()) {
        (Ok(ar), Ok(br)) => ar.cmp(&br),
        _ => a_rev.cmp(b_rev),
    };
    rev_ord.then_with(|| a.cmp(b))
}

fn discover_installed_kernel_version(target_root: &Path, boot_dir: &Path) -> Result<String> {
    // Prefer kernels installed inside target rootfs (/usr/lib/modules or /lib/modules) so a
    // shared dual-boot ESP with another distro's higher-version vmlinuz-* is never picked.
    let mut root_versions = Vec::new();
    for rel in ["usr/lib/modules", "lib/modules"] {
        let mod_dir = target_root.join(rel);
        if let Ok(entries) = fs::read_dir(&mod_dir) {
            for entry in entries.flatten() {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
                    && let Some(name) = entry.file_name().to_str()
                    && !name.is_empty()
                    && !root_versions.iter().any(|v| v == name)
                {
                    root_versions.push(name.to_string());
                }
            }
        }
        if !root_versions.is_empty() {
            break;
        }
    }
    if !root_versions.is_empty() {
        root_versions.sort_by(|a, b| compare_kernel_versions(a, b));
        if let Some(latest) = root_versions.pop() {
            return Ok(latest);
        }
    }

    let mut versions = Vec::new();
    if let Ok(entries) = fs::read_dir(boot_dir) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && let Some(ver) = name.strip_prefix("vmlinuz-")
            {
                versions.push(ver.to_string());
            }
        }
    }
    versions.sort_by(|a, b| compare_kernel_versions(a, b));
    Ok(versions.pop().unwrap_or_else(|| "6.18.0_1".into()))
}

fn wait_for_device(path: &Path) -> Result<()> {
    for _ in 0..50 {
        if path.exists() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    bail!("timed out waiting for block device {}", path.display())
}

fn blkid_uuid(dev: &Path) -> Result<String> {
    let out = Command::new("blkid")
        .args(["-s", "UUID", "-o", "value"])
        .arg(dev)
        .output()
        .with_context(|| format!("failed to run blkid on {}", dev.display()))?;
    if !out.status.success() {
        bail!("blkid failed for {}", dev.display());
    }
    let uuid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if uuid.is_empty() {
        bail!("blkid returned empty UUID for {}", dev.display());
    }
    Ok(uuid)
}

fn run_cmd(prog: &str, args: &[&str], logger: &mut InstallLogger) -> i32 {
    logger.line(&format!("+ {prog} {}", args.join(" ")));
    let out = Command::new(prog).args(args).output();
    match out {
        Ok(o) => {
            if !o.stdout.is_empty() {
                logger.line(&String::from_utf8_lossy(&o.stdout));
            }
            if !o.stderr.is_empty() {
                logger.line(&String::from_utf8_lossy(&o.stderr));
            }
            o.status.code().unwrap_or(-1)
        }
        Err(e) => {
            logger.line(&format!("spawn error: {e}"));
            -1
        }
    }
}

fn run_checked(prog: &str, args: &[&str], logger: &mut InstallLogger) -> Result<()> {
    let code = run_cmd(prog, args, logger);
    if code != 0 {
        bail!("command failed ({code}): {prog} {}", args.join(" "));
    }
    Ok(())
}

fn run_capture(prog: &str, args: &[&str], logger: &mut InstallLogger) -> Result<String> {
    logger.line(&format!("+ {prog} {}", args.join(" ")));
    let out = Command::new(prog)
        .args(args)
        .output()
        .with_context(|| format!("failed to launch {prog}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.status.success() {
        bail!(
            "command failed: {prog} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(stdout)
}

fn run_with_stdin(
    prog: &str,
    args: &[&str],
    input: &str,
    logger: &mut InstallLogger,
) -> Result<()> {
    logger.line(&format!("+ {prog} {} (stdin redacted)", args.join(" ")));
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn {prog}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "command failed: {prog}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn filters_only_uninstalled_delta_packages() {
        let mut installed = HashSet::new();
        installed.insert("conchy-desktop".to_string());
        installed.insert("limine".to_string());
        installed.insert("linux".to_string());

        let requested = vec![
            "conchy-desktop".into(),
            "intel-ucode".into(),
            "nvidia".into(),
            "intel-ucode".into(),
        ];
        assert_eq!(
            filter_missing_packages(&requested, &installed),
            vec!["intel-ucode".to_string(), "nvidia".to_string()]
        );
    }

    #[test]
    fn strips_xbps_package_versions() {
        assert_eq!(
            strip_xbps_version("conchy-desktop-20261210_1"),
            Some("conchy-desktop")
        );
        assert_eq!(
            strip_xbps_version("nvidia-dkms-565.77_1"),
            Some("nvidia-dkms")
        );
        assert_eq!(strip_xbps_version("linux-6.18_1"), Some("linux"));
    }

    #[test]
    fn skips_locale_regen_for_prebuilt_en_and_ru() {
        assert!(!needs_locale_regen("en_US.UTF-8", true));
        assert!(!needs_locale_regen("ru_RU.UTF-8", true));
        assert!(!needs_locale_regen("ru_RU.UTF-8", false));
        assert!(needs_locale_regen("en_US.UTF-8", false));
        assert!(needs_locale_regen("de_DE.UTF-8", true));
    }

    #[test]
    fn toggles_russian_locale_cleanly() {
        let tmp = tempdir().unwrap();
        let etc_def = tmp.path().join("etc/default");
        fs::create_dir_all(&etc_def).unwrap();
        fs::write(
            etc_def.join("libc-locales"),
            "#en_US.UTF-8 UTF-8\nru_RU.UTF-8 UTF-8\n#de_DE.UTF-8 UTF-8\n",
        )
        .unwrap();

        configure_libc_locales(tmp.path(), "en_US.UTF-8", false).unwrap();
        let after = fs::read_to_string(etc_def.join("libc-locales")).unwrap();
        assert!(after.contains("en_US.UTF-8 UTF-8\n"));
        assert!(after.contains("#ru_RU.UTF-8 UTF-8\n"));
    }

    #[test]
    fn version_aware_kernel_sort_orders_7_3_over_6_18_over_6_9() {
        assert_eq!(
            compare_kernel_versions("7.3.0_1", "6.18.0_1"),
            Ordering::Greater
        );
        assert_eq!(
            compare_kernel_versions("6.18.0_1", "6.9.0_1"),
            Ordering::Greater
        );
        assert_eq!(
            compare_kernel_versions("6.18.0_10", "6.18.0_2"),
            Ordering::Greater
        );

        let empty_root = tempdir().unwrap();
        let tmp = tempdir().unwrap();
        fs::write(tmp.path().join("vmlinuz-6.9.0_1"), b"k1").unwrap();
        fs::write(tmp.path().join("vmlinuz-6.18.0_1"), b"k2").unwrap();
        fs::write(tmp.path().join("vmlinuz-7.3.0_1"), b"k3").unwrap();
        assert_eq!(
            discover_installed_kernel_version(empty_root.path(), tmp.path()).unwrap(),
            "7.3.0_1"
        );

        let tmp2 = tempdir().unwrap();
        fs::write(tmp2.path().join("vmlinuz-6.9.0_1"), b"k1").unwrap();
        fs::write(tmp2.path().join("vmlinuz-6.18.0_1"), b"k2").unwrap();
        assert_eq!(
            discover_installed_kernel_version(empty_root.path(), tmp2.path()).unwrap(),
            "6.18.0_1"
        );

        // Dual-boot shared ESP: target rootfs /usr/lib/modules wins over foreign ESP vmlinuz-*
        let target_root = tempdir().unwrap();
        fs::create_dir_all(target_root.path().join("usr/lib/modules/6.18.0_1")).unwrap();
        assert_eq!(
            discover_installed_kernel_version(target_root.path(), tmp.path()).unwrap(),
            "6.18.0_1"
        );
    }

    #[test]
    fn limine_efi_install_preserves_existing_fallback_in_dual_boot() {
        let tmp = tempdir().unwrap();
        let limine_src = tmp.path().join("limine-BOOTX64.EFI");
        fs::write(&limine_src, b"LIMINE_EFI").unwrap();

        let esp = tmp.path().join("esp");
        fs::create_dir_all(esp.join("EFI/BOOT")).unwrap();
        fs::create_dir_all(esp.join("EFI/Microsoft/Boot")).unwrap();
        fs::write(esp.join("EFI/BOOT/BOOTX64.EFI"), b"WINDOWS_FALLBACK").unwrap();
        fs::write(esp.join("EFI/Microsoft/Boot/bootmgfw.efi"), b"WINDOWS_MGR").unwrap();

        // Dual-boot mode: preserve existing EFI/BOOT/BOOTX64.EFI and EFI/Microsoft
        install_limine_efi(&limine_src, &esp, true).unwrap();
        assert_eq!(
            fs::read(esp.join("EFI/limine/BOOTX64.EFI")).unwrap(),
            b"LIMINE_EFI"
        );
        assert_eq!(
            fs::read(esp.join("EFI/BOOT/BOOTX64.EFI")).unwrap(),
            b"WINDOWS_FALLBACK"
        );
        assert_eq!(
            fs::read(esp.join("EFI/Microsoft/Boot/bootmgfw.efi")).unwrap(),
            b"WINDOWS_MGR"
        );

        // When EFI/BOOT/BOOTX64.EFI does not exist yet, dual-boot mode writes it
        fs::remove_file(esp.join("EFI/BOOT/BOOTX64.EFI")).unwrap();
        install_limine_efi(&limine_src, &esp, true).unwrap();
        assert_eq!(
            fs::read(esp.join("EFI/BOOT/BOOTX64.EFI")).unwrap(),
            b"LIMINE_EFI"
        );
    }

    #[test]
    fn writes_pending_tpm2_reminder_marker_and_profile_script() {
        let tmp = tempdir().unwrap();
        write_pending_tpm2_reminder(tmp.path(), Path::new("/dev/nvme0n1p2"), "7").unwrap();

        let marker =
            fs::read_to_string(tmp.path().join("var/lib/conchy/pending-tpm2-enroll")).unwrap();
        assert!(marker.contains("device=/dev/nvme0n1p2"));
        assert!(marker.contains("pcrs=7"));

        let script =
            fs::read_to_string(tmp.path().join("etc/profile.d/90-conchy-tpm2-reminder.sh"))
                .unwrap();
        assert!(script.contains("/var/lib/conchy/pending-tpm2-enroll"));
        assert!(script.contains("sudo conchy-system tpm enroll"));
        assert!(script.contains("/dev/nvme0n1p2"));
    }

    #[test]
    fn resolves_fish_default_shell_with_bash_fallback() {
        let tmp = tempdir().unwrap();
        assert_eq!(resolve_user_login_shell(tmp.path()), "/bin/bash");

        fs::create_dir_all(tmp.path().join("usr/bin")).unwrap();
        fs::write(tmp.path().join("usr/bin/fish"), b"#!/bin/sh\n").unwrap();
        assert_eq!(resolve_user_login_shell(tmp.path()), "/usr/bin/fish");
    }

    #[test]
    fn filters_user_groups_including_docker_only_when_present() {
        let tmp = tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("etc")).unwrap();
        fs::create_dir_all(tmp.path().join("usr/bin")).unwrap();
        fs::write(tmp.path().join("usr/bin/fish"), b"fish").unwrap();

        // Without docker in /etc/group
        fs::write(
            tmp.path().join("etc/group"),
            "root:x:0:\nwheel:x:10:\nvideo:x:20:\n_seatd:x:99:\n",
        )
        .unwrap();
        let without_docker = filter_existing_user_groups(tmp.path());
        assert_eq!(without_docker, vec!["wheel", "video", "_seatd"]);
        let cmd_without = build_useradd_command(tmp.path(), "alice");
        assert!(cmd_without.contains("-G wheel,video,_seatd"));
        assert!(!cmd_without.contains("docker"));
        assert!(cmd_without.contains("-s /usr/bin/fish alice"));

        // With docker in /etc/group
        fs::write(
            tmp.path().join("etc/group"),
            "wheel:x:10:\nvideo:x:20:\ninput:x:21:\naudio:x:22:\nnetwork:x:23:\nbluetooth:x:24:\n_seatd:x:99:\ndocker:x:990:\n",
        )
        .unwrap();
        let with_docker = filter_existing_user_groups(tmp.path());
        assert_eq!(
            with_docker,
            vec![
                "wheel",
                "video",
                "input",
                "audio",
                "network",
                "bluetooth",
                "_seatd",
                "docker"
            ]
        );
        let cmd_with = build_useradd_command(tmp.path(), "alice");
        assert!(cmd_with.contains("-G wheel,video,input,audio,network,bluetooth,_seatd,docker"));
        assert!(cmd_with.contains("-s /usr/bin/fish alice"));
    }

    #[test]
    fn enables_docker_and_bluetoothd_runit_services_when_present() {
        let tmp = tempdir().unwrap();
        // Neither service present -> nothing enabled
        assert!(
            enable_optional_runit_services(tmp.path())
                .unwrap()
                .is_empty()
        );

        // Only docker present
        fs::create_dir_all(tmp.path().join("etc/sv/docker")).unwrap();
        let enabled = enable_optional_runit_services(tmp.path()).unwrap();
        assert_eq!(enabled, vec!["docker".to_string()]);
        let docker_link = tmp.path().join("etc/runit/runsvdir/default/docker");
        assert_eq!(
            fs::read_link(&docker_link).unwrap(),
            PathBuf::from("/etc/sv/docker")
        );

        // Add bluetoothd and verify idempotency for docker
        fs::create_dir_all(tmp.path().join("etc/sv/bluetoothd")).unwrap();
        let enabled_both = enable_optional_runit_services(tmp.path()).unwrap();
        assert_eq!(
            enabled_both,
            vec!["docker".to_string(), "bluetoothd".to_string()]
        );
        let bt_link = tmp.path().join("etc/runit/runsvdir/default/bluetoothd");
        assert_eq!(
            fs::read_link(&bt_link).unwrap(),
            PathBuf::from("/etc/sv/bluetoothd")
        );
    }

    #[test]
    fn offline_optional_xbps_repos_never_include_remote_urls() {
        let configured = vec![
            "https://repo-default.voidlinux.org/current".to_string(),
            "http://example.invalid/repo".to_string(),
        ];
        let offline = resolve_optional_xbps_repositories(&configured, None, false);
        assert!(
            offline
                .iter()
                .all(|r| !r.starts_with("http://") && !r.starts_with("https://"))
        );

        let online = resolve_optional_xbps_repositories(&configured, None, true);
        assert_eq!(online, configured);
    }

    #[test]
    fn detects_preconfigured_flathub_remote_in_ostree_config() {
        let tmp = tempdir().unwrap();
        assert!(!is_flathub_remote_configured(tmp.path()));

        let repo_dir = tmp.path().join("var/lib/flatpak/repo");
        fs::create_dir_all(&repo_dir).unwrap();
        let cfg = repo_dir.join("config");

        fs::write(&cfg, "[core]\nrepo_version=1\n# [remote \"flathub\"]\n").unwrap();
        assert!(!is_flathub_remote_configured(tmp.path()));

        fs::write(
            &cfg,
            "[core]\nrepo_version=1\n\n[remote \"flathub\"]\nurl=https://dl.flathub.org/repo/\n",
        )
        .unwrap();
        assert!(is_flathub_remote_configured(tmp.path()));
    }

    #[test]
    fn offline_install_with_preconfigured_flathub_and_no_optional_software_skips_finish_apps() {
        use crate::software::{
            FINISH_APPS_FISH_HINT_REL_PATH, FINISH_APPS_PROFILE_HINT_REL_PATH, FINISH_APPS_REL_PATH,
        };

        let tmp = tempdir().unwrap();
        let root = tmp.path().join("root");
        fs::create_dir_all(root.join("usr/bin")).unwrap();
        fs::write(root.join("usr/bin/flatpak"), b"#!/bin/sh\n").unwrap();
        fs::create_dir_all(root.join("var/lib/flatpak/repo")).unwrap();
        fs::write(
            root.join("var/lib/flatpak/repo/config"),
            "[core]\nrepo_version=1\n\n[remote \"flathub\"]\nurl=https://dl.flathub.org/repo/\n",
        )
        .unwrap();

        let answers = InstallAnswers {
            root_mount: root.clone(),
            log_path: tmp.path().join("install.log"),
            optional_software: Vec::new(),
            ..InstallAnswers::default()
        };
        let mut logger = InstallLogger::open(&answers.log_path).unwrap();
        let mut events = Vec::new();
        let note = install_optional_software_best_effort_with_network(
            &answers,
            None,
            false,
            &mut logger,
            &mut |ev| events.push(ev),
        );

        assert!(note.is_none());
        assert!(!root.join(FINISH_APPS_REL_PATH).exists());
        assert!(!root.join(FINISH_APPS_PROFILE_HINT_REL_PATH).exists());
        assert!(!root.join(FINISH_APPS_FISH_HINT_REL_PATH).exists());
    }

    #[test]
    fn offline_install_without_preconfigured_flathub_generates_finish_apps() {
        use crate::software::{
            FINISH_APPS_FISH_HINT_REL_PATH, FINISH_APPS_PROFILE_HINT_REL_PATH, FINISH_APPS_REL_PATH,
        };

        let tmp = tempdir().unwrap();
        let root = tmp.path().join("root");
        fs::create_dir_all(root.join("usr/bin")).unwrap();
        fs::write(root.join("usr/bin/flatpak"), b"#!/bin/sh\n").unwrap();

        let answers = InstallAnswers {
            root_mount: root.clone(),
            log_path: tmp.path().join("install.log"),
            optional_software: Vec::new(),
            ..InstallAnswers::default()
        };
        let mut logger = InstallLogger::open(&answers.log_path).unwrap();
        let note = install_optional_software_best_effort_with_network(
            &answers,
            None,
            false,
            &mut logger,
            &mut |_| {},
        );

        assert!(note.is_some());
        assert!(root.join(FINISH_APPS_REL_PATH).is_file());
        assert!(root.join(FINISH_APPS_PROFILE_HINT_REL_PATH).is_file());
        assert!(root.join(FINISH_APPS_FISH_HINT_REL_PATH).is_file());
    }
}
