use std::fs;

use conchy_install_core::plan::render_target_configs;
use conchy_install_core::{
    InstallAnswers, build_install_plan, execute_install, list_block_disks_from, partition_path,
};
use tempfile::TempDir;

#[test]
fn partition_paths_handle_nvme_and_virtio_disks() {
    assert_eq!(
        partition_path(std::path::Path::new("/dev/vda"), 1).to_string_lossy(),
        "/dev/vda1"
    );
    assert_eq!(
        partition_path(std::path::Path::new("/dev/nvme0n1"), 2).to_string_lossy(),
        "/dev/nvme0n1p2"
    );
}

#[test]
fn plan_and_rendered_configs_cover_btrfs_luks2_hibernation_and_snapper() {
    let answers = InstallAnswers {
        locale: "en_US.UTF-8".into(),
        keymap: "us".into(),
        timezone: "UTC".into(),
        disk: "/dev/vda".into(),
        encrypt_luks: true,
        luks_passphrase: Some("secret123".into()),
        enable_home_snapshots: true,
        enable_hibernation: true,
        swap_size_mib: Some(4096),
        hostname: "thinkpad".into(),
        username: "alice".into(),
        user_full_name: "Alice".into(),
        password: "pw".into(),
        ..Default::default()
    };
    answers.validate().unwrap();

    let plan = build_install_plan(&answers);
    assert_eq!(plan.subvolumes.len(), 6);
    assert_eq!(plan.btrfs_device.to_string_lossy(), "/dev/mapper/cryptroot");
    assert_eq!(plan.swap_size_mib, 4096);

    let cfgs = render_target_configs(
        &answers,
        &plan,
        "ABCD-1234",
        "btrfs-uuid-999",
        Some("luks-uuid-111"),
        Some(61888),
        "6.18.67_1",
    );
    assert!(cfgs.fstab.contains("subvol=@var_log"));
    assert!(cfgs.fstab.contains("subvol=@snapshots"));
    assert!(cfgs.fstab.contains("/swap/swapfile\tnone\tswap"));
    assert!(cfgs.crypttab.unwrap().contains("luks-uuid-111"));
    assert!(
        cfgs.dracut_conf
            .contains("70overlayfs".trim_start_matches("70"))
    );
    assert!(cfgs.snapper_sysconf.contains("\"root home\""));
    assert!(cfgs.limine_conf.contains("rd.luks.uuid=luks-uuid-111"));
    assert!(cfgs.limine_conf.contains("resume=/dev/mapper/cryptroot"));
    assert!(cfgs.limine_conf.contains("resume_offset=61888"));
    assert!(cfgs.limine_conf.contains("rootflags=subvol=@"));
}

#[test]
fn dry_run_install_and_sysfs_disk_listing_work() {
    let tmp = TempDir::new().unwrap();
    let sys_block = tmp.path().join("sys_block");
    fs::create_dir_all(sys_block.join("vda/device")).unwrap();
    fs::write(sys_block.join("vda/size"), "41943040\n").unwrap();
    fs::write(sys_block.join("vda/device/model"), "VirtIO Disk\n").unwrap();
    fs::create_dir_all(sys_block.join("loop0")).unwrap();
    fs::write(sys_block.join("loop0/size"), "1024\n").unwrap();

    let disks = list_block_disks_from(&sys_block);
    assert_eq!(disks.len(), 1);
    assert_eq!(disks[0].name, "vda");
    assert_eq!(disks[0].size_bytes, 41_943_040 * 512);

    let log_path = tmp.path().join("var/log/conchy-install.log");
    let answers = InstallAnswers {
        password: "pw".into(),
        log_path: log_path.clone(),
        ..Default::default()
    };
    let mut events = Vec::new();
    let plan = execute_install(&answers, true, |s| events.push(s.to_string())).unwrap();
    assert!(!plan.encrypt_luks);
    assert!(events.iter().any(|e| e.contains("Dry-run completed")));
    let log = fs::read_to_string(&log_path).unwrap();
    assert!(log.contains("Dry-run enabled"));
}
