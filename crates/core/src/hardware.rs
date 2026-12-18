use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwarePackageOption {
    pub id: String,
    pub label: String,
    pub reason: String,
    pub packages: Vec<String>,
    pub enabled: bool,
    pub requires_nonfree: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HardwareProbe {
    pub cpu_vendor: Option<String>,
    pub has_intel_gpu: bool,
    pub has_intel_arc_xe: bool,
    pub has_intel_panther_lake: bool,
    pub has_intel_audio: bool,
    pub intel_gpu_device_id: Option<String>,
    pub has_amd_gpu: bool,
    pub has_nvidia_gpu: bool,
    pub nvidia_gpu_device_id: Option<String>,
    pub has_broadcom_wifi: bool,
    pub is_qemu_vm: bool,
    pub is_xiaomi_tm2424: bool,
    pub has_battery: bool,
}

/// Probes the running system's CPU, PCI GPUs/Wi-Fi, DMI VM signature, and battery.
pub fn probe_hardware() -> HardwareProbe {
    probe_hardware_from(
        Path::new("/proc/cpuinfo"),
        Path::new("/sys/bus/pci/devices"),
        Path::new("/sys/class/dmi/id"),
        Path::new("/sys/class/power_supply"),
    )
}

pub fn probe_hardware_from(
    cpuinfo_path: &Path,
    pci_devices_dir: &Path,
    dmi_dir: &Path,
    power_supply_dir: &Path,
) -> HardwareProbe {
    let mut probe = HardwareProbe::default();

    if let Ok(cpuinfo) = fs::read_to_string(cpuinfo_path) {
        for line in cpuinfo.lines() {
            if let Some(rest) = line.strip_prefix("vendor_id")
                && let Some((_, val)) = rest.split_once(':')
            {
                let v = val.trim();
                if !v.is_empty() {
                    probe.cpu_vendor = Some(v.to_string());
                    break;
                }
            }
        }
    }

    if let Ok(entries) = fs::read_dir(pci_devices_dir) {
        for entry in entries.flatten() {
            let dir = entry.path();
            let class = read_trimmed(&dir.join("class")).unwrap_or_default();
            let vendor = read_trimmed(&dir.join("vendor")).unwrap_or_default();
            let device = read_trimmed(&dir.join("device")).unwrap_or_default();

            let class_lc = class.to_ascii_lowercase();
            let vendor_lc = vendor.to_ascii_lowercase();
            let device_lc = device.to_ascii_lowercase();

            // Display controller: PCI base class 0x03xxxx
            if class_lc.starts_with("0x03") {
                match vendor_lc.as_str() {
                    "0x10de" => {
                        probe.has_nvidia_gpu = true;
                        if probe.nvidia_gpu_device_id.is_none() && !device_lc.is_empty() {
                            probe.nvidia_gpu_device_id = Some(device_lc.clone());
                        }
                    }
                    "0x1002" => {
                        probe.has_amd_gpu = true;
                    }
                    "0x8086" => {
                        probe.has_intel_gpu = true;
                        if probe.intel_gpu_device_id.is_none() && !device_lc.is_empty() {
                            probe.intel_gpu_device_id = Some(device_lc.clone());
                        }
                        if is_intel_arc_or_xe_device(&device_lc) {
                            probe.has_intel_arc_xe = true;
                        }
                        if is_intel_panther_lake_device(&device_lc) {
                            probe.has_intel_panther_lake = true;
                        }
                    }
                    _ => {}
                }
            }

            // Multimedia / Audio controller (PCI base class 0x04xxxx) with Intel vendor 0x8086
            if class_lc.starts_with("0x04") && vendor_lc == "0x8086" {
                probe.has_intel_audio = true;
            }

            // Network controller (0x0280xx = wireless) with Broadcom vendor 0x14e4
            if class_lc.starts_with("0x0280") && vendor_lc == "0x14e4" {
                probe.has_broadcom_wifi = true;
            }
        }
    }

    let sys_vendor = read_trimmed(&dmi_dir.join("sys_vendor"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let product_name = read_trimmed(&dmi_dir.join("product_name"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let board_name = read_trimmed(&dmi_dir.join("board_name"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    if sys_vendor.contains("qemu")
        || product_name.contains("qemu")
        || product_name.contains("kvm")
        || product_name.contains("standard pc")
    {
        probe.is_qemu_vm = true;
    }
    if product_name.contains("tm2424") || board_name.contains("tm2424") {
        probe.is_xiaomi_tm2424 = true;
    }

    if let Ok(entries) = fs::read_dir(power_supply_dir) {
        for entry in entries.flatten() {
            if let Some(kind) = read_trimmed(&entry.path().join("type"))
                && kind.eq_ignore_ascii_case("Battery")
            {
                probe.has_battery = true;
                break;
            }
        }
    }

    probe
}

/// Checks whether an Intel PCI GPU device ID belongs to Arc (Alchemist / Battlemage)
/// or modern Xe-capable integrated GPUs (Meteor Lake / Lunar Lake / Arrow Lake / Panther Lake).
pub fn is_intel_arc_or_xe_device(device_hex: &str) -> bool {
    let clean = device_hex.trim().trim_start_matches("0x");
    let Ok(id) = u16::from_str_radix(clean, 16) else {
        return false;
    };
    matches!(
        id,
        0x4f80..=0x4f88 // DG2 / Arc Pro
            | 0x5690..=0x56c2 // Arc Alchemist (DG2)
            | 0x6420..=0x64b0 // Lunar Lake (Xe2)
            | 0x7d40..=0x7ddf // Meteor Lake / Arrow Lake (Xe-LPG)
            | 0xb080..=0xb0ff // Panther Lake (Xe3 / Arc B390)
            | 0xe202..=0xe223 // Arc Battlemage (Xe2-HPG)
    )
}

/// Checks whether an Intel PCI GPU device ID belongs to Panther Lake (`0xb080..=0xb0ff`).
pub fn is_intel_panther_lake_device(device_hex: &str) -> bool {
    let clean = device_hex.trim().trim_start_matches("0x");
    let Ok(id) = u16::from_str_radix(clean, 16) else {
        return false;
    };
    matches!(id, 0xb080..=0xb0ff)
}

/// Builds the list of hardware-specific package recommendations from a probe result.
pub fn recommended_hardware_options(probe: &HardwareProbe) -> Vec<HardwarePackageOption> {
    let mut opts = Vec::new();

    let is_intel_cpu = probe
        .cpu_vendor
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("GenuineIntel"));
    opts.push(HardwarePackageOption {
        id: "intel-ucode".into(),
        label: "Intel CPU Microcode".into(),
        reason: if is_intel_cpu {
            "Intel CPU detected".into()
        } else {
            "Not detected (Intel CPU only)".into()
        },
        packages: vec!["void-repo-nonfree".into(), "intel-ucode".into()],
        enabled: is_intel_cpu,
        requires_nonfree: true,
    });

    if probe.has_intel_gpu || probe.has_intel_arc_xe {
        let dev_note = probe
            .intel_gpu_device_id
            .as_deref()
            .map(|d| format!(" (PCI 8086:{})", d.trim_start_matches("0x")))
            .unwrap_or_default();
        opts.push(HardwarePackageOption {
            id: "intel-gpu".into(),
            label: if probe.has_intel_arc_xe {
                "Intel Arc / Xe GPU Stack".into()
            } else {
                "Intel GPU Stack (Vulkan + VA-API)".into()
            },
            reason: if probe.has_intel_arc_xe {
                format!("Intel Arc / Xe GPU detected{dev_note}")
            } else {
                format!("Intel GPU detected{dev_note}")
            },
            packages: vec![
                "linux-firmware-intel".into(),
                "mesa-vulkan-intel".into(),
                "intel-media-driver".into(),
            ],
            enabled: true,
            requires_nonfree: false,
        });
    }

    if probe.has_amd_gpu {
        opts.push(HardwarePackageOption {
            id: "amd-gpu".into(),
            label: "AMD Radeon GPU Stack (Vulkan + VA-API)".into(),
            reason: "AMD GPU detected".into(),
            packages: vec![
                "linux-firmware-amd".into(),
                "mesa-vulkan-radeon".into(),
                "mesa-vaapi".into(),
            ],
            enabled: true,
            requires_nonfree: false,
        });
    }

    let nvidia_note = probe
        .nvidia_gpu_device_id
        .as_deref()
        .map(|d| format!(" (PCI 10de:{})", d.trim_start_matches("0x")))
        .unwrap_or_default();
    opts.push(HardwarePackageOption {
        id: "nvidia".into(),
        label: "NVIDIA Proprietary Driver (DKMS)".into(),
        reason: if probe.has_nvidia_gpu {
            format!("NVIDIA GPU detected{nvidia_note}")
        } else {
            "Not detected (NVIDIA GPU only)".into()
        },
        packages: vec![
            "void-repo-nonfree".into(),
            "linux-headers".into(),
            "dkms".into(),
            "nvidia".into(),
        ],
        enabled: probe.has_nvidia_gpu,
        requires_nonfree: true,
    });

    if probe.has_broadcom_wifi {
        opts.push(HardwarePackageOption {
            id: "broadcom-wl".into(),
            label: "Broadcom Proprietary Wi-Fi (DKMS)".into(),
            reason: "Broadcom wireless controller detected".into(),
            packages: vec![
                "void-repo-nonfree".into(),
                "linux-headers".into(),
                "dkms".into(),
                "broadcom-wl-dkms".into(),
            ],
            enabled: true,
            requires_nonfree: true,
        });
    }

    if probe.is_qemu_vm {
        opts.push(HardwarePackageOption {
            id: "qemu-guest".into(),
            label: "QEMU / SPICE Guest Agents".into(),
            reason: "QEMU/KVM virtual machine detected".into(),
            packages: vec!["qemu-ga".into(), "spice-vdagent".into()],
            enabled: true,
            requires_nonfree: false,
        });
    }

    if probe.has_intel_audio || probe.has_intel_gpu || probe.has_battery {
        let reason = if probe.has_intel_audio {
            "Intel audio controller detected"
        } else if probe.has_intel_gpu {
            "Intel platform detected"
        } else {
            "Laptop hardware detected"
        };
        opts.push(HardwarePackageOption {
            id: "sof-firmware".into(),
            label: "Sound Open Firmware (SOF Audio)".into(),
            reason: reason.into(),
            packages: vec!["sof-firmware".into()],
            enabled: true,
            requires_nonfree: false,
        });
    }

    if probe.has_intel_panther_lake || probe.is_xiaomi_tm2424 {
        let reason = match (probe.has_intel_panther_lake, probe.is_xiaomi_tm2424) {
            (true, true) => {
                "Intel Panther Lake + Xiaomi TM2424 detected (requires Linux 7.3+ for audio/WMI/touchscreen)"
            }
            (true, false) => {
                "Intel Panther Lake GPU detected (requires Linux 7.3+ for audio/GPU/touchscreen support)"
            }
            (false, true) => {
                "Xiaomi TM2424 detected (requires Linux 7.3+ for audio/WMI/touchscreen)"
            }
            (false, false) => unreachable!(),
        };
        opts.push(HardwarePackageOption {
            id: "linux-mainline".into(),
            label: "Linux Mainline Kernel (7.3+) + Intel THC Touchscreen".into(),
            reason: reason.into(),
            packages: vec![
                "linux-mainline".into(),
                "linux-mainline-headers".into(),
                "intel-thc-hid-dkms".into(),
            ],
            enabled: true,
            requires_nonfree: false,
        });
    }

    if probe.is_xiaomi_tm2424 {
        opts.push(HardwarePackageOption {
            id: "xiaomi-tm2424-fprint".into(),
            label: "Goodix MOC 27c6:6890 Fingerprint Driver".into(),
            reason: "Xiaomi TM2424 detected (patched libfprint for Goodix 27c6:6890)".into(),
            packages: vec!["libfprint-goodix-27c6".into()],
            enabled: true,
            requires_nonfree: false,
        });
    }

    if probe.has_battery {
        opts.push(HardwarePackageOption {
            id: "conchy-laptop".into(),
            label: "Conchy Laptop Power Profile".into(),
            reason: "Battery detected".into(),
            packages: vec!["conchy-laptop".into()],
            enabled: true,
            requires_nonfree: false,
        });
    }

    opts
}

/// Collects a deduplicated list of packages from all enabled hardware options.
pub fn collect_selected_hardware_packages(options: &[HardwarePackageOption]) -> Vec<String> {
    let mut out = Vec::new();
    for opt in options.iter().filter(|o| o.enabled) {
        for pkg in &opt.packages {
            if !out.contains(pkg) {
                out.push(pkg.clone());
            }
        }
    }
    out
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn detects_intel_arc_nvidia_and_battery() {
        let tmp = tempdir().unwrap();
        let cpuinfo = tmp.path().join("cpuinfo");
        fs::write(&cpuinfo, "processor\t: 0\nvendor_id\t: GenuineIntel\n").unwrap();

        let pci = tmp.path().join("pci");
        let arc = pci.join("0000:03:00.0");
        fs::create_dir_all(&arc).unwrap();
        fs::write(arc.join("class"), "0x030000\n").unwrap();
        fs::write(arc.join("vendor"), "0x8086\n").unwrap();
        fs::write(arc.join("device"), "0x56a0\n").unwrap();

        let nv = pci.join("0000:01:00.0");
        fs::create_dir_all(&nv).unwrap();
        fs::write(nv.join("class"), "0x030200\n").unwrap();
        fs::write(nv.join("vendor"), "0x10de\n").unwrap();
        fs::write(nv.join("device"), "0x2684\n").unwrap();

        let dmi = tmp.path().join("dmi");
        fs::create_dir_all(&dmi).unwrap();
        fs::write(dmi.join("sys_vendor"), "LENOVO\n").unwrap();

        let ps = tmp.path().join("power_supply");
        let bat = ps.join("BAT0");
        fs::create_dir_all(&bat).unwrap();
        fs::write(bat.join("type"), "Battery\n").unwrap();

        let probe = probe_hardware_from(&cpuinfo, &pci, &dmi, &ps);
        assert_eq!(probe.cpu_vendor.as_deref(), Some("GenuineIntel"));
        assert!(probe.has_intel_gpu);
        assert!(probe.has_intel_arc_xe);
        assert!(probe.has_nvidia_gpu);
        assert!(probe.has_battery);
        assert!(!probe.is_qemu_vm);

        let opts = recommended_hardware_options(&probe);
        let pkgs = collect_selected_hardware_packages(&opts);
        assert!(pkgs.contains(&"intel-ucode".to_string()));
        assert!(pkgs.contains(&"mesa-vulkan-intel".to_string()));
        assert!(pkgs.contains(&"nvidia".to_string()));
        assert!(pkgs.contains(&"conchy-laptop".to_string()));
        assert!(pkgs.contains(&"sof-firmware".to_string()));
        assert!(!pkgs.contains(&"qemu-ga".to_string()));
        assert!(!pkgs.contains(&"linux-mainline".to_string()));
    }

    #[test]
    fn detects_panther_lake_b090_sof_firmware_and_linux_mainline() {
        assert!(is_intel_arc_or_xe_device("0xb090"));
        assert!(is_intel_panther_lake_device("0xb090"));
        assert!(is_intel_arc_or_xe_device("0xb080"));
        assert!(is_intel_arc_or_xe_device("0xb0ff"));
        assert!(!is_intel_panther_lake_device("0x56a0"));

        let tmp = tempdir().unwrap();
        let cpuinfo = tmp.path().join("cpuinfo");
        fs::write(&cpuinfo, "processor\t: 0\nvendor_id\t: GenuineIntel\n").unwrap();

        let pci = tmp.path().join("pci");
        let ptl = pci.join("0000:00:02.0");
        fs::create_dir_all(&ptl).unwrap();
        fs::write(ptl.join("class"), "0x030000\n").unwrap();
        fs::write(ptl.join("vendor"), "0x8086\n").unwrap();
        fs::write(ptl.join("device"), "0xb090\n").unwrap();

        let audio = pci.join("0000:00:1f.3");
        fs::create_dir_all(&audio).unwrap();
        fs::write(audio.join("class"), "0x040100\n").unwrap();
        fs::write(audio.join("vendor"), "0x8086\n").unwrap();
        fs::write(audio.join("device"), "0xe428\n").unwrap();

        let dmi = tmp.path().join("dmi");
        fs::create_dir_all(&dmi).unwrap();
        fs::write(dmi.join("sys_vendor"), "Xiaomi\n").unwrap();
        fs::write(dmi.join("product_name"), "TM2424\n").unwrap();

        let ps = tmp.path().join("power_supply");
        let bat = ps.join("BAT0");
        fs::create_dir_all(&bat).unwrap();
        fs::write(bat.join("type"), "Battery\n").unwrap();

        let probe = probe_hardware_from(&cpuinfo, &pci, &dmi, &ps);
        assert!(probe.has_intel_gpu);
        assert!(probe.has_intel_arc_xe);
        assert!(probe.has_intel_panther_lake);
        assert!(probe.has_intel_audio);
        assert!(probe.is_xiaomi_tm2424);

        let opts = recommended_hardware_options(&probe);
        let pkgs = collect_selected_hardware_packages(&opts);
        assert!(pkgs.contains(&"mesa-vulkan-intel".to_string()));
        assert!(pkgs.contains(&"sof-firmware".to_string()));
        assert!(pkgs.contains(&"linux-mainline".to_string()));
        assert!(pkgs.contains(&"linux-mainline-headers".to_string()));
        assert!(pkgs.contains(&"intel-thc-hid-dkms".to_string()));
        assert!(pkgs.contains(&"libfprint-goodix-27c6".to_string()));
    }

    #[test]
    fn detects_xiaomi_tm2424_dmi_and_recommends_linux_mainline() {
        let tmp = tempdir().unwrap();
        let cpuinfo = tmp.path().join("cpuinfo");
        fs::write(&cpuinfo, "vendor_id\t: GenuineIntel\n").unwrap();
        let pci = tmp.path().join("pci");
        fs::create_dir_all(&pci).unwrap();
        let dmi = tmp.path().join("dmi");
        fs::create_dir_all(&dmi).unwrap();
        fs::write(dmi.join("product_name"), "Xiaomi Book Pro TM2424\n").unwrap();
        let ps = tmp.path().join("power_supply");
        fs::create_dir_all(&ps).unwrap();

        let probe = probe_hardware_from(&cpuinfo, &pci, &dmi, &ps);
        assert!(probe.is_xiaomi_tm2424);
        assert!(!probe.has_intel_panther_lake);

        let opts = recommended_hardware_options(&probe);
        let pkgs = collect_selected_hardware_packages(&opts);
        assert!(pkgs.contains(&"linux-mainline".to_string()));
        assert!(pkgs.contains(&"intel-thc-hid-dkms".to_string()));
        assert!(pkgs.contains(&"libfprint-goodix-27c6".to_string()));
    }
}
