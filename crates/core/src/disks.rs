use std::fs;
use std::path::{Path, PathBuf};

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
