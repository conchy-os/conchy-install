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
use crate::plan::{InstallPlan, PartitionMode, build_install_plan, render_target_configs};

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

    let user_cmd = format!(
        "PATH=/usr/sbin:/usr/bin:/sbin:/bin; \
         if ! id -u {u} >/dev/null 2>&1; then \
           gs=''; for g in wheel video input audio network _seatd; do \
             grep -q \"^$g:\" /etc/group && gs=\"${{gs:+$gs,}}$g\"; \
           done; \
           if [ -n \"$gs\" ]; then useradd -m -G \"$gs\" -s /bin/bash {u}; else useradd -m -s /bin/bash {u}; fi; \
         fi",
        u = answers.username
    );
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
    step!("Conchy OS installation finished cleanly.");
    Ok(plan)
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
}
