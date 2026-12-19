use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::plan::PartitionMode;

pub fn default_base_packages() -> Vec<String> {
    [
        "conchy-base",
        "conchy-desktop",
        "limine",
        "snapper",
        "snooze",
        "btrfs-progs",
        "cryptsetup",
        "e2fsprogs",
        "dosfstools",
        "efibootmgr",
        "dracut",
        "tpm2-tools",
        "sbctl",
        "NetworkManager",
        "sudo",
        "chrony",
        "linux",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallSource {
    /// Use pre-built Btrfs image (`conchy-root.sfs`) if present on ISO, else fall back to `xbps-install`.
    #[default]
    Auto,
    /// Require pre-built Btrfs image (`conchy-root.sfs`) deployment.
    Image,
    /// Force traditional full `xbps-install` from repositories.
    Xbps,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallAnswers {
    pub locale: String,
    #[serde(default = "default_true")]
    pub include_russian_locale: bool,
    pub keymap: String,
    pub timezone: String,
    pub disk: PathBuf,
    #[serde(default)]
    pub partition_mode: PartitionMode,
    pub encrypt_luks: bool,
    #[serde(default)]
    pub luks_passphrase: Option<String>,
    #[serde(default)]
    pub enable_tpm2: bool,
    #[serde(default)]
    pub tpm2_pin: Option<String>,
    #[serde(default = "default_tpm2_pcrs")]
    pub tpm2_pcrs: String,
    #[serde(default)]
    pub enable_secure_boot: bool,
    #[serde(default = "default_true")]
    pub secure_boot_microsoft_keys: bool,
    pub enable_home_snapshots: bool,
    pub enable_hibernation: bool,
    #[serde(default)]
    pub swap_size_mib: Option<u64>,
    pub hostname: String,
    pub username: String,
    #[serde(default)]
    pub user_full_name: String,
    pub password: String,
    #[serde(default = "default_base_packages")]
    pub packages: Vec<String>,
    #[serde(default)]
    pub extra_packages: Vec<String>,
    #[serde(default)]
    pub optional_software: Vec<String>,
    #[serde(default)]
    pub install_source: InstallSource,
    #[serde(default)]
    pub enable_online_repos: bool,
    #[serde(default)]
    pub skip_media_verify: bool,
    #[serde(default)]
    pub repositories: Vec<String>,
    #[serde(default)]
    pub xbps_cachedir: Option<PathBuf>,
    #[serde(default = "default_root_mount")]
    pub root_mount: PathBuf,
    #[serde(default = "default_log_path")]
    pub log_path: PathBuf,
}

fn default_root_mount() -> PathBuf {
    PathBuf::from("/mnt")
}

fn default_log_path() -> PathBuf {
    PathBuf::from("/var/log/conchy-install.log")
}

fn default_tpm2_pcrs() -> String {
    "7".into()
}

fn default_true() -> bool {
    true
}

impl Default for InstallAnswers {
    fn default() -> Self {
        Self {
            locale: "en_US.UTF-8".into(),
            include_russian_locale: true,
            keymap: "us".into(),
            timezone: "UTC".into(),
            disk: PathBuf::from("/dev/vda"),
            partition_mode: PartitionMode::WholeDisk,
            encrypt_luks: false,
            luks_passphrase: None,
            enable_tpm2: false,
            tpm2_pin: None,
            tpm2_pcrs: default_tpm2_pcrs(),
            enable_secure_boot: false,
            secure_boot_microsoft_keys: true,
            enable_home_snapshots: false,
            enable_hibernation: true,
            swap_size_mib: None,
            hostname: "conchy".into(),
            username: "conchy".into(),
            user_full_name: "Conchy User".into(),
            password: String::new(),
            packages: default_base_packages(),
            extra_packages: Vec::new(),
            optional_software: Vec::new(),
            install_source: InstallSource::Auto,
            enable_online_repos: false,
            skip_media_verify: false,
            repositories: Vec::new(),
            xbps_cachedir: None,
            root_mount: default_root_mount(),
            log_path: default_log_path(),
        }
    }
}

impl InstallAnswers {
    pub fn from_file(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read answers file {}", path.display()))?;
        serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse answers file {}", path.display()))
    }

    pub fn validate(&self) -> Result<()> {
        match &self.partition_mode {
            PartitionMode::WholeDisk => {
                if self.disk.as_os_str().is_empty() {
                    bail!("target disk path cannot be empty");
                }
            }
            PartitionMode::ExistingPartitions {
                esp_partition,
                root_partition,
            } => {
                if esp_partition.as_os_str().is_empty() {
                    bail!("ESP partition path cannot be empty");
                }
                if root_partition.as_os_str().is_empty() {
                    bail!("root partition path cannot be empty");
                }
                if esp_partition == root_partition {
                    bail!("ESP and root partitions must be different");
                }
            }
        }
        if self.hostname.is_empty()
            || !self
                .hostname
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            bail!("invalid hostname '{}'", self.hostname);
        }
        if self.username.is_empty()
            || !self
                .username
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        {
            bail!("invalid POSIX username '{}'", self.username);
        }
        if self.password.is_empty() {
            bail!("user password cannot be empty");
        }
        if self.encrypt_luks
            && self
                .luks_passphrase
                .as_deref()
                .unwrap_or_default()
                .is_empty()
        {
            bail!("luks_passphrase must be provided when encrypt_luks is true");
        }
        if self.enable_tpm2 {
            if !self.encrypt_luks {
                bail!("enable_tpm2 requires encrypt_luks to be true");
            }
            if self.tpm2_pin.as_deref().unwrap_or_default().is_empty() {
                bail!("tpm2_pin must be provided when enable_tpm2 is true");
            }
        }
        if self.packages.is_empty() {
            bail!("package list cannot be empty");
        }
        for id in &self.optional_software {
            if crate::software::find_optional_software(id).is_none() {
                bail!("unknown optional_software id '{id}'");
            }
        }
        Ok(())
    }
}
