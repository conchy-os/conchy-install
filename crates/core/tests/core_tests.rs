use std::fs;

use conchy_install_core::plan::render_target_configs;
use conchy_install_core::{
    InstallAnswers, PartitionMode, build_install_plan, execute_install, list_block_disks_from,
    list_block_partitions_from, partition_path, split_partition_device,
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
    // Btrfs root (and all Btrfs subvolumes) must use fsck pass 0
    let root_fstab_line = cfgs
        .fstab
        .lines()
        .find(|l| l.contains("\t/\tbtrfs\t"))
        .expect("root fstab entry");
    assert!(
        root_fstab_line.ends_with("\t0\t0"),
        "expected Btrfs / fsck pass 0, got: {root_fstab_line}"
    );
    let crypttab = cfgs.crypttab.unwrap();
    assert!(crypttab.contains("luks-uuid-111"));
    assert!(crypttab.contains("luks,discard"));
    assert!(
        cfgs.dracut_conf
            .contains("70overlayfs".trim_start_matches("70"))
    );
    assert!(cfgs.snapper_sysconf.contains("\"root home\""));
    assert!(cfgs.limine_conf.contains("rd.luks.uuid=luks-uuid-111"));
    assert!(cfgs.limine_conf.contains("rd.luks.options=discard"));
    assert!(cfgs.limine_conf.contains("resume=/dev/mapper/cryptroot"));
    assert!(cfgs.limine_conf.contains("resume_offset=61888"));
    assert!(cfgs.limine_conf.contains("rootflags=subvol=@"));
    assert!(cfgs.limine_conf.starts_with("timeout: 1\nquiet: yes\n"));
    assert!(
        cfgs.limine_conf
            .contains("quiet loglevel=3 rd.udev.log_level=3")
    );
    assert!(cfgs.plymouth_conf.is_none());
    assert!(!cfgs.limine_conf.contains(" splash"));
}

#[test]
fn tpm2_installs_use_graphical_pin_prompt() {
    let answers = InstallAnswers {
        disk: "/dev/nvme0n1".into(),
        password: "pw".into(),
        encrypt_luks: true,
        luks_passphrase: Some("recovery".into()),
        enable_tpm2: true,
        tpm2_pin: Some("123456".into()),
        ..Default::default()
    };
    let plan = build_install_plan(&answers);
    let cfgs = render_target_configs(
        &answers,
        &plan,
        "ABCD-1234",
        "btrfs-uuid",
        Some("luks-uuid"),
        None,
        "6.18.67_1",
    );
    assert!(cfgs.dracut_conf.contains("conchy-tpm2 plymouth"));
    assert!(!cfgs.dracut_conf.contains("fcoe-uefi plymouth"));
    assert!(cfgs.limine_conf.contains(" splash"));
    assert!(cfgs.plymouth_conf.unwrap().contains("Theme=conchy"));
}

#[test]
fn partition_mode_whole_disk_vs_existing_partitions_plan_and_validation() {
    let whole_answers = InstallAnswers {
        disk: "/dev/nvme0n1".into(),
        password: "pw".into(),
        ..Default::default()
    };
    assert_eq!(whole_answers.partition_mode, PartitionMode::WholeDisk);
    whole_answers.validate().unwrap();
    let whole_plan = build_install_plan(&whole_answers);
    assert_eq!(whole_plan.partition_mode, PartitionMode::WholeDisk);
    assert_eq!(whole_plan.esp_partition.to_string_lossy(), "/dev/nvme0n1p1");
    assert_eq!(
        whole_plan.root_partition.to_string_lossy(),
        "/dev/nvme0n1p2"
    );

    let dual_answers = InstallAnswers {
        disk: "/dev/nvme0n1".into(),
        partition_mode: PartitionMode::ExistingPartitions {
            esp_partition: "/dev/nvme0n1p1".into(),
            root_partition: "/dev/nvme0n1p5".into(),
        },
        password: "pw".into(),
        ..Default::default()
    };
    dual_answers.validate().unwrap();
    let dual_plan = build_install_plan(&dual_answers);
    assert!(matches!(
        dual_plan.partition_mode,
        PartitionMode::ExistingPartitions { .. }
    ));
    assert_eq!(dual_plan.esp_partition.to_string_lossy(), "/dev/nvme0n1p1");
    assert_eq!(dual_plan.root_partition.to_string_lossy(), "/dev/nvme0n1p5");
    assert_eq!(dual_plan.btrfs_device.to_string_lossy(), "/dev/nvme0n1p5");

    // Reject identical ESP and Root in ExistingPartitions mode
    let invalid = InstallAnswers {
        partition_mode: PartitionMode::ExistingPartitions {
            esp_partition: "/dev/nvme0n1p1".into(),
            root_partition: "/dev/nvme0n1p1".into(),
        },
        password: "pw".into(),
        ..Default::default()
    };
    assert!(invalid.validate().is_err());
}

#[test]
fn split_partition_device_and_sysfs_partition_listing() {
    assert_eq!(
        split_partition_device(std::path::Path::new("/dev/nvme0n1p1")),
        Some((std::path::PathBuf::from("/dev/nvme0n1"), 1))
    );
    assert_eq!(
        split_partition_device(std::path::Path::new("/dev/sda3")),
        Some((std::path::PathBuf::from("/dev/sda"), 3))
    );

    let tmp = TempDir::new().unwrap();
    let sys_block = tmp.path().join("sys_block");
    fs::create_dir_all(sys_block.join("nvme0n1/nvme0n1p1")).unwrap();
    fs::write(sys_block.join("nvme0n1/nvme0n1p1/partition"), "1\n").unwrap();
    fs::write(sys_block.join("nvme0n1/nvme0n1p1/size"), "1048576\n").unwrap();
    fs::create_dir_all(sys_block.join("nvme0n1/nvme0n1p5")).unwrap();
    fs::write(sys_block.join("nvme0n1/nvme0n1p5/partition"), "5\n").unwrap();
    fs::write(sys_block.join("nvme0n1/nvme0n1p5/size"), "209715200\n").unwrap();

    let parts = list_block_partitions_from(&sys_block);
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].path.to_string_lossy(), "/dev/nvme0n1p1");
    assert_eq!(parts[0].part_num, 1);
    assert_eq!(parts[1].path.to_string_lossy(), "/dev/nvme0n1p5");
    assert_eq!(parts[1].part_num, 5);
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

#[test]
fn optional_software_answers_validate_and_dry_run_logs_selection() {
    let tmp = TempDir::new().unwrap();
    let log_path = tmp.path().join("var/log/conchy-install.log");

    let valid = InstallAnswers {
        password: "pw".into(),
        log_path: log_path.clone(),
        optional_software: vec![
            "libreoffice".into(),
            "onlyoffice".into(),
            "claude-code".into(),
            "zcode".into(),
        ],
        ..Default::default()
    };
    valid.validate().unwrap();
    let mut events = Vec::new();
    let plan = execute_install(&valid, true, |s| events.push(s.to_string())).unwrap();
    assert_eq!(plan.optional_software, valid.optional_software);
    assert!(
        events
            .iter()
            .any(|e| e.contains("Selected optional software (4)") && e.contains("onlyoffice"))
    );

    let invalid = InstallAnswers {
        password: "pw".into(),
        optional_software: vec!["nonexistent-app".into()],
        ..Default::default()
    };
    assert!(invalid.validate().is_err());
}
