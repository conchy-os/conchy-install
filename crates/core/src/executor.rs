use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use chrono::Utc;

use crate::answers::InstallAnswers;
use crate::plan::{InstallPlan, build_install_plan, render_target_configs};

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
    answers.validate()?;
    let plan = build_install_plan(answers);
    let mut logger = InstallLogger::open(&answers.log_path)?;

    macro_rules! step {
        ($msg:expr) => {{
            let msg_s: &str = $msg;
            logger.line(msg_s);
            progress(msg_s);
        }};
    }

    step!(&format!(
        "Starting Conchy OS installation on {} (LUKS2={}, hibernation={} MiB, home_snap={})",
        answers.disk.display(),
        plan.encrypt_luks,
        plan.swap_size_mib,
        plan.enable_home_snapshots
    ));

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

    if !answers.disk.exists() {
        bail!("target block device {} not found", answers.disk.display());
    }

    let mut guard = CleanupGuard {
        mount_points: Vec::new(),
        luks_opened: false,
    };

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
    let btrfs_uuid = blkid_uuid(&plan.btrfs_device)?;
    let esp_uuid = blkid_uuid(&plan.esp_partition)?;

    let top_mount = PathBuf::from("/tmp/conchy-btrfs-top");
    fs::create_dir_all(&top_mount)?;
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

    // Create mountpoint dirs inside @ so mounting child subvolumes works immediately.
    let at_dir = top_mount.join("@");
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
    run_checked("umount", &[&top_mount.to_string_lossy()], &mut logger)?;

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

    step!("Installing packages via xbps-install into target root");
    let keys_dst = answers.root_mount.join("var/db/xbps/keys");
    fs::create_dir_all(&keys_dst)?;
    if let Ok(entries) = fs::read_dir("/var/db/xbps/keys") {
        for e in entries.flatten() {
            if e.path().is_file() {
                let _ = fs::copy(e.path(), keys_dst.join(e.file_name()));
            }
        }
    }

    let repos = resolve_repositories(&answers.repositories);
    let mut xbps_args: Vec<String> = vec![
        "-Sy".into(),
        "-r".into(),
        answers.root_mount.to_string_lossy().into_owned(),
    ];
    if let Some(cache) = &answers.xbps_cachedir {
        xbps_args.push("-c".into());
        xbps_args.push(cache.to_string_lossy().into_owned());
    }
    for r in &repos {
        xbps_args.push("-R".into());
        xbps_args.push(r.clone());
    }
    xbps_args.extend(answers.packages.iter().cloned());
    let arg_refs: Vec<&str> = xbps_args.iter().map(String::as_str).collect();
    run_checked("xbps-install", &arg_refs, &mut logger)?;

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

    let kernel_version = discover_installed_kernel_version(&boot_mount)?;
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

    enable_libc_locale(&answers.root_mount, &answers.locale)?;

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
    fs::write(boot_mount.join("limine.conf"), &configs.limine_conf)?;

    step!("Installing Limine UEFI bootloader");
    let limine_efi = answers.root_mount.join("usr/share/limine/BOOTX64.EFI");
    if !limine_efi.exists() {
        bail!(
            "Limine EFI binary missing inside target rootfs at {}",
            limine_efi.display()
        );
    }
    for rel_dir in ["EFI/BOOT", "EFI/limine"] {
        let dir = boot_mount.join(rel_dir);
        fs::create_dir_all(&dir)?;
        fs::copy(&limine_efi, dir.join("BOOTX64.EFI"))?;
    }
    let _ = run_cmd(
        "efibootmgr",
        &[
            "--create",
            "--disk",
            &answers.disk.to_string_lossy(),
            "--part",
            "1",
            "--label",
            "Conchy OS",
            "--loader",
            "\\EFI\\limine\\BOOTX64.EFI",
        ],
        &mut logger,
    );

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
                 After booting with Secure Boot active, run: conchy-system tpm enroll --device {} --pcrs {}",
                plan.root_partition.display(),
                plan.tpm2_pcrs
            ));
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

fn is_uefi_secure_boot_active() -> bool {
    let path =
        Path::new("/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c");
    fs::read(path)
        .ok()
        .and_then(|data| data.get(4).copied())
        .is_some_and(|b| b != 0)
}

fn resolve_repositories(configured: &[String]) -> Vec<String> {
    if !configured.is_empty() {
        return configured.to_vec();
    }
    let mut repos = Vec::new();
    for local in [
        "/var/cache/conchy-repo",
        "/opt/conchy/repo",
        "/run/initramfs/live/conchy-repo",
    ] {
        if Path::new(local).is_dir() {
            repos.push(local.to_string());
        }
    }
    if repos.is_empty() {
        repos.push("https://conchy-os.github.io/conchy-packages/x86_64".into());
        repos.push("https://repo-default.voidlinux.org/current".into());
    }
    repos
}

fn enable_libc_locale(root_mount: &Path, locale: &str) -> Result<()> {
    let locales_file = root_mount.join("etc/default/libc-locales");
    if !locales_file.is_file() {
        return Ok(());
    }
    let base = locale.split('.').next().unwrap_or(locale);
    let content = fs::read_to_string(&locales_file)?;
    let updated: Vec<String> = content
        .lines()
        .map(|l| {
            let trimmed = l.trim_start_matches('#').trim_start();
            if trimmed.starts_with(locale) || trimmed.starts_with(base) {
                trimmed.to_string()
            } else {
                l.to_string()
            }
        })
        .collect();
    fs::write(&locales_file, updated.join("\n") + "\n")?;
    Ok(())
}

fn discover_installed_kernel_version(boot_dir: &Path) -> Result<String> {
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
    versions.sort();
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
