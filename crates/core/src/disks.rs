use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockDisk {
    pub path: PathBuf,
    pub name: String,
    pub size_bytes: u64,
    pub model: String,
}

impl BlockDisk {
    pub fn size_gib(&self) -> f64 {
        self.size_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockPartition {
    pub path: PathBuf,
    pub name: String,
    pub disk_path: PathBuf,
    pub part_num: u32,
    pub size_bytes: u64,
    pub fstype: Option<String>,
    pub label: Option<String>,
}

impl BlockPartition {
    pub fn size_gib(&self) -> f64 {
        self.size_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    }
}

/// Computes GPT partition device path (`nvme0n1` -> `nvme0n1p1`, `vda` -> `vda1`).
pub fn partition_path(disk: &Path, part_num: u32) -> PathBuf {
    let raw = disk.to_string_lossy();
    let needs_p = raw.chars().last().is_some_and(|c| c.is_ascii_digit());
    if needs_p {
        PathBuf::from(format!("{raw}p{part_num}"))
    } else {
        PathBuf::from(format!("{raw}{part_num}"))
    }
}

/// Splits a partition device path into `(parent_disk, partition_number)`
/// (e.g. `/dev/nvme0n1p1` -> `("/dev/nvme0n1", 1)`, `/dev/sda3` -> `("/dev/sda", 3)`).
pub fn split_partition_device(part_path: &Path) -> Option<(PathBuf, u32)> {
    let raw = part_path.to_str()?;
    let digit_start = raw
        .rfind(|c: char| !c.is_ascii_digit())
        .map(|i| i + 1)
        .unwrap_or(0);
    if digit_start == 0 || digit_start >= raw.len() {
        return None;
    }
    let part_num: u32 = raw[digit_start..].parse().ok()?;
    let prefix = &raw[..digit_start];
    let disk = if let Some(stripped) = prefix.strip_suffix('p')
        && stripped.chars().last().is_some_and(|c| c.is_ascii_digit())
    {
        stripped
    } else {
        prefix
    };
    if disk.is_empty() {
        return None;
    }
    Some((PathBuf::from(disk), part_num))
}

/// Enumerates non-virtual physical disks from `/sys/block`.
pub fn list_block_disks() -> Vec<BlockDisk> {
    list_block_disks_from(Path::new("/sys/block"))
}

pub fn list_block_disks_from(sys_block: &Path) -> Vec<BlockDisk> {
    let mut disks = Vec::new();
    let Ok(entries) = fs::read_dir(sys_block) else {
        return disks;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("loop")
            || name.starts_with("ram")
            || name.starts_with("zram")
            || name.starts_with("dm-")
            || name.starts_with("sr")
        {
            continue;
        }
        let dev_sys = entry.path();
        let sectors: u64 = fs::read_to_string(dev_sys.join("size"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        if sectors == 0 {
            continue;
        }
        let model = fs::read_to_string(dev_sys.join("device/model"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "Disk".into());
        disks.push(BlockDisk {
            path: PathBuf::from(format!("/dev/{name}")),
            name,
            size_bytes: sectors.saturating_mul(512),
            model,
        });
    }
    disks.sort_by(|a, b| a.name.cmp(&b.name));
    disks
}

/// Enumerates partitions on physical disks from `/sys/block`, enriched with `blkid` metadata.
pub fn list_block_partitions() -> Vec<BlockPartition> {
    let mut parts = list_block_partitions_from(Path::new("/sys/block"));
    for part in &mut parts {
        part.fstype = blkid_tag(&part.path, "TYPE");
        part.label = blkid_tag(&part.path, "PARTLABEL").or_else(|| blkid_tag(&part.path, "LABEL"));
    }
    parts
}

pub fn list_block_partitions_from(sys_block: &Path) -> Vec<BlockPartition> {
    let mut parts = Vec::new();
    let Ok(disks) = fs::read_dir(sys_block) else {
        return parts;
    };
    for disk_entry in disks.flatten() {
        let disk_name = disk_entry.file_name().to_string_lossy().to_string();
        if disk_name.starts_with("loop")
            || disk_name.starts_with("ram")
            || disk_name.starts_with("zram")
            || disk_name.starts_with("dm-")
            || disk_name.starts_with("sr")
        {
            continue;
        }
        let disk_path = PathBuf::from(format!("/dev/{disk_name}"));
        let Ok(children) = fs::read_dir(disk_entry.path()) else {
            continue;
        };
        for child in children.flatten() {
            let child_dir = child.path();
            if !child_dir.is_dir() {
                continue;
            }
            let Some(part_num) = fs::read_to_string(child_dir.join("partition"))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
            else {
                continue;
            };
            let sectors: u64 = fs::read_to_string(child_dir.join("size"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0);
            if sectors == 0 {
                continue;
            }
            let name = child.file_name().to_string_lossy().to_string();
            parts.push(BlockPartition {
                path: PathBuf::from(format!("/dev/{name}")),
                name,
                disk_path: disk_path.clone(),
                part_num,
                size_bytes: sectors.saturating_mul(512),
                fstype: None,
                label: None,
            });
        }
    }
    parts.sort_by(|a, b| a.name.cmp(&b.name));
    parts
}

fn blkid_tag(dev: &Path, tag: &str) -> Option<String> {
    let out = Command::new("blkid")
        .args(["-s", tag, "-o", "value"])
        .arg(dev)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!val.is_empty()).then_some(val)
}

/// Reads system RAM from `/proc/meminfo` in MiB (minimum 1024 MiB).
pub fn detect_mem_total_mib() -> u64 {
    let kb = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix("MemTotal:")?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
        })
        .unwrap_or(2048 * 1024);
    (kb / 1024).max(1024)
}
