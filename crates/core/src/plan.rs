use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::answers::InstallAnswers;
use crate::disks::{detect_mem_total_mib, partition_path};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum PartitionMode {
    /// Wipe the entire target disk and create a fresh GPT layout (ESP + root).
    #[default]
    WholeDisk,
    /// Dual-boot / manual mode: preserve existing partition table and ESP,
    /// and format only the designated root partition.
    ExistingPartitions {
        esp_partition: PathBuf,
        root_partition: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubvolumeSpec {
    pub name: String,
    pub mountpoint: String,
    pub options: String,
    pub nocow: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallPlan {
    pub partition_mode: PartitionMode,
    pub esp_partition: PathBuf,
    pub root_partition: PathBuf,
    pub encrypt_luks: bool,
    pub btrfs_device: PathBuf,
    pub subvolumes: Vec<SubvolumeSpec>,
    pub swap_size_mib: u64,
    pub enable_hibernation: bool,
    pub enable_home_snapshots: bool,
    pub enable_tpm2: bool,
    pub tpm2_pcrs: String,
    pub enable_secure_boot: bool,
    pub optional_software: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallConfigFiles {
    pub fstab: String,
    pub crypttab: Option<String>,
    pub dracut_conf: String,
    pub plymouth_conf: Option<String>,
    pub secureboot_conf: Option<String>,
    pub snapper_sysconf: String,
    pub snapper_root_config: String,
    pub snapper_home_config: Option<String>,
    pub greetd_config: String,
    pub rc_conf: String,
    pub locale_conf: String,
    pub limine_conf: String,
}

pub fn default_subvolumes(include_swap: bool) -> Vec<SubvolumeSpec> {
    let mut subs = vec![
        SubvolumeSpec {
            name: "@".into(),
            mountpoint: "/".into(),
            options: "rw,noatime,compress=zstd:3,space_cache=v2".into(),
            nocow: false,
        },
        SubvolumeSpec {
            name: "@home".into(),
            mountpoint: "/home".into(),
            options: "rw,noatime,compress=zstd:3,space_cache=v2".into(),
            nocow: false,
        },
        SubvolumeSpec {
            name: "@snapshots".into(),
            mountpoint: "/.snapshots".into(),
            options: "rw,noatime,compress=zstd:3,space_cache=v2".into(),
            nocow: false,
        },
        SubvolumeSpec {
            name: "@var_log".into(),
            mountpoint: "/var/log".into(),
            options: "rw,noatime,compress=zstd:3,space_cache=v2".into(),
            nocow: false,
        },
        SubvolumeSpec {
            name: "@var_cache".into(),
            mountpoint: "/var/cache".into(),
            options: "rw,noatime,compress=zstd:3,space_cache=v2".into(),
            nocow: false,
        },
    ];
    if include_swap {
        subs.push(SubvolumeSpec {
            name: "@swap".into(),
            mountpoint: "/swap".into(),
            options: "rw,noatime".into(),
            nocow: true,
        });
    }
    subs
}

pub fn build_install_plan(answers: &InstallAnswers) -> InstallPlan {
    let (esp_partition, root_partition) = match &answers.partition_mode {
        PartitionMode::WholeDisk => (
            partition_path(&answers.disk, 1),
            partition_path(&answers.disk, 2),
        ),
        PartitionMode::ExistingPartitions {
            esp_partition,
            root_partition,
        } => (esp_partition.clone(), root_partition.clone()),
    };
    let btrfs_device = if answers.encrypt_luks {
        PathBuf::from("/dev/mapper/cryptroot")
    } else {
        root_partition.clone()
    };
    let swap_size_mib = if answers.enable_hibernation {
        answers.swap_size_mib.unwrap_or_else(detect_mem_total_mib)
    } else {
        0
    };

    InstallPlan {
        partition_mode: answers.partition_mode.clone(),
        esp_partition,
        root_partition,
        encrypt_luks: answers.encrypt_luks,
        btrfs_device,
        subvolumes: default_subvolumes(answers.enable_hibernation),
        swap_size_mib,
        enable_hibernation: answers.enable_hibernation,
        enable_home_snapshots: answers.enable_home_snapshots,
        enable_tpm2: answers.enable_tpm2,
        tpm2_pcrs: answers.tpm2_pcrs.clone(),
        enable_secure_boot: answers.enable_secure_boot,
        optional_software: answers.optional_software.clone(),
    }
}

pub fn render_target_configs(
    answers: &InstallAnswers,
    plan: &InstallPlan,
    esp_uuid: &str,
    btrfs_uuid: &str,
    luks_uuid: Option<&str>,
    resume_offset: Option<u64>,
    kernel_version: &str,
) -> InstallConfigFiles {
    let btrfs_source = if plan.encrypt_luks {
        "/dev/mapper/cryptroot".to_string()
    } else {
        format!("UUID={btrfs_uuid}")
    };

    let mut fstab = String::from("# Generated by conchy-install\n");
    for sub in &plan.subvolumes {
        fstab.push_str(&format!(
            "{btrfs_source}\t{}\tbtrfs\t{},subvol={}\t0\t0\n",
            sub.mountpoint, sub.options, sub.name
        ));
    }
    fstab.push_str(&format!(
        "UUID={esp_uuid}\t/boot\tvfat\tdefaults,umask=0077\t0\t2\n"
    ));
    if plan.enable_hibernation {
        fstab.push_str("/swap/swapfile\tnone\tswap\tdefaults\t0\t0\n");
    }

    let crypttab = luks_uuid.map(|uuid| format!("cryptroot\tUUID={uuid}\tnone\tluks,discard\n"));

    let mut dracut_modules = String::from("btrfs resume crypt dm overlayfs");
    let mut omitted_modules = String::from("network network-legacy nfs cifs iscsi fcoe fcoe-uefi");
    if plan.enable_tpm2 {
        dracut_modules.push_str(" conchy-tpm2 plymouth");
    } else {
        omitted_modules.push_str(" plymouth");
    }
    let dracut_conf = format!(
        "# Generated by conchy-install (optimized host-only zstd initramfs)\n\
         hostonly=\"yes\"\n\
         hostonly_cmdline=\"no\"\n\
         compress=\"zstd\"\n\
         omit_dracutmodules+=\" {omitted_modules} \"\n\
         add_dracutmodules+=\" {dracut_modules} \"\n"
    );
    let plymouth_conf = plan
        .enable_tpm2
        .then(|| "[Daemon]\nTheme=conchy\nShowDelay=0\n".to_string());

    let secureboot_conf = plan.enable_secure_boot.then(|| {
        format!(
            "# Managed by conchy-install / conchy-system secureboot\nenabled=true\nmicrosoft_keys={}\nesp=/boot\n",
            answers.secure_boot_microsoft_keys
        )
    });

    let snapper_configs_val = if plan.enable_home_snapshots {
        "\"root home\""
    } else {
        "\"root\""
    };
    let snapper_sysconf = format!("SNAPPER_CONFIGS={snapper_configs_val}\n");
    let snapper_root_config = render_snapper_config("/");
    let snapper_home_config = plan
        .enable_home_snapshots
        .then(|| render_snapper_config("/home"));

    let greetd_config = "[terminal]\nvt = 7\n\n[default_session]\ncommand = \"conchy-wm --greeter -- conchy-greet\"\nuser = \"_greeter\"\n".to_string();
    let rc_conf = format!(
        "HOSTNAME=\"{}\"\nKEYMAP=\"{}\"\nTIMEZONE=\"{}\"\n",
        answers.hostname, answers.keymap, answers.timezone
    );
    let locale_conf = format!("LANG={}\nLC_COLLATE=C\n", answers.locale);

    let mut cmdline_parts = Vec::new();
    if let Some(luuid) = luks_uuid {
        cmdline_parts.push(format!("rd.luks.uuid={luuid}"));
        cmdline_parts.push(format!("rd.luks.name={luuid}=cryptroot"));
        cmdline_parts.push("rd.luks.allow-discards".to_string());
        cmdline_parts.push("rd.luks.options=discard".to_string());
        cmdline_parts.push("root=/dev/mapper/cryptroot".to_string());
        if plan.enable_hibernation {
            cmdline_parts.push("resume=/dev/mapper/cryptroot".to_string());
        }
    } else {
        cmdline_parts.push(format!("root=UUID={btrfs_uuid}"));
        if plan.enable_hibernation {
            cmdline_parts.push(format!("resume=UUID={btrfs_uuid}"));
        }
    }
    if let Some(offset) = resume_offset
        && plan.enable_hibernation
    {
        cmdline_parts.push(format!("resume_offset={offset}"));
    }
    cmdline_parts.push("rootflags=subvol=@,compress=zstd:3".to_string());
    cmdline_parts.push("rw".to_string());
    cmdline_parts.push("quiet".to_string());
    cmdline_parts.push("loglevel=3".to_string());
    cmdline_parts.push("rd.udev.log_level=3".to_string());
    if plan.enable_tpm2 {
        cmdline_parts.push("splash".to_string());
    }

    let limine_conf = format!(
        "timeout: 1\nquiet: yes\n\n/Conchy OS\n    protocol: linux\n    path: boot():/vmlinuz-{kernel_version}\n    module_path: boot():/initramfs-{kernel_version}.img\n    cmdline: {}\n",
        cmdline_parts.join(" ")
    );

    InstallConfigFiles {
        fstab,
        crypttab,
        dracut_conf,
        plymouth_conf,
        secureboot_conf,
        snapper_sysconf,
        snapper_root_config,
        snapper_home_config,
        greetd_config,
        rc_conf,
        locale_conf,
        limine_conf,
    }
}

fn render_snapper_config(subvolume: &str) -> String {
    format!(
        "SUBVOLUME=\"{subvolume}\"\nFSTYPE=\"btrfs\"\nQGROUP=\"\"\nSPACE_LIMIT=\"0.5\"\nFREE_LIMIT=\"0.2\"\nALLOW_USERS=\"\"\nALLOW_GROUPS=\"wheel\"\nSYNC_ACL=\"yes\"\nBACKGROUND_COMPARISON=\"yes\"\nNUMBER_CLEANUP=\"yes\"\nNUMBER_MIN_AGE=\"3600\"\nNUMBER_LIMIT=\"30\"\nNUMBER_LIMIT_IMPORTANT=\"10\"\nTIMELINE_CREATE=\"yes\"\nTIMELINE_CLEANUP=\"yes\"\nTIMELINE_MIN_AGE=\"3600\"\nTIMELINE_LIMIT_HOURLY=\"6\"\nTIMELINE_LIMIT_DAILY=\"7\"\nTIMELINE_LIMIT_WEEKLY=\"2\"\nTIMELINE_LIMIT_MONTHLY=\"0\"\nTIMELINE_LIMIT_YEARLY=\"0\"\nEMPTY_PRE_POST_CLEANUP=\"yes\"\nEMPTY_PRE_POST_MIN_AGE=\"1800\"\n"
    )
}
