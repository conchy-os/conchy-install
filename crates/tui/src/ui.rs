use std::path::PathBuf;

use conchy_install_core::{
    BlockDisk, BlockPartition, HardwarePackageOption, InstallAnswers, MediaVerifyState,
    NetworkStatus, OptionalSoftwareOption, PartitionMode, SoftwareCategory, StreamProgress,
    WifiNetwork, build_install_plan, collect_selected_hardware_packages,
    collect_selected_optional_software_ids, optional_software_catalog,
};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Gauge, List, ListItem, Paragraph, Wrap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardStep {
    Welcome,
    LocaleKeymap,
    DiskSelect,
    StorageOptions,
    HardwareNetwork,
    OptionalSoftware,
    AccountHost,
    Review,
    Installing,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextField {
    Locale,
    Keymap,
    Timezone,
    LuksPassphrase,
    Tpm2Pin,
    ExtraPackages,
    Hostname,
    Username,
    Password,
}

#[derive(Debug, Clone)]
pub struct WizardState {
    pub step: WizardStep,
    pub answers: InstallAnswers,
    pub disks: Vec<BlockDisk>,
    pub selected_disk_idx: usize,
    pub partitions: Vec<BlockPartition>,
    pub use_existing_partitions: bool,
    pub selected_esp_idx: usize,
    pub selected_root_idx: usize,
    pub hw_options: Vec<HardwarePackageOption>,
    pub optional_software_options: Vec<OptionalSoftwareOption>,
    pub extra_packages_input: String,
    pub has_btrfs_image: bool,
    pub media_verify: MediaVerifyState,
    pub network_status: NetworkStatus,
    pub wifi_modal_open: bool,
    pub wifi_networks: Vec<WifiNetwork>,
    pub selected_wifi_idx: usize,
    pub wifi_password: String,
    pub wifi_entering_password: bool,
    pub wifi_scan_requested: bool,
    pub wifi_connect_requested: Option<(String, String)>,
    pub just_try_requested: bool,
    pub active_field_idx: usize,
    pub logs: Vec<String>,
    pub stream_progress: Option<StreamProgress>,
    pub status_error: Option<String>,
    pub start_install_requested: bool,
    pub dry_run: bool,
}

impl WizardState {
    pub fn new(
        disks: Vec<BlockDisk>,
        partitions: Vec<BlockPartition>,
        hw_options: Vec<HardwarePackageOption>,
        has_btrfs_image: bool,
        network_status: NetworkStatus,
        dry_run: bool,
        log_path: Option<PathBuf>,
    ) -> Self {
        let mut answers = InstallAnswers::default();
        if let Some(first) = disks.first() {
            answers.disk = first.path.clone();
        }
        if let Some(p) = log_path {
            answers.log_path = p;
        }
        let selected_esp_idx = partitions
            .iter()
            .position(|p| {
                p.fstype
                    .as_deref()
                    .is_some_and(|f| f.eq_ignore_ascii_case("vfat"))
                    || p.part_num == 1
            })
            .unwrap_or(0);
        let selected_root_idx = partitions
            .iter()
            .enumerate()
            .find(|(i, _)| *i != selected_esp_idx)
            .map(|(i, _)| i)
            .unwrap_or(0);
        Self {
            step: WizardStep::Welcome,
            answers,
            disks,
            selected_disk_idx: 0,
            partitions,
            use_existing_partitions: false,
            selected_esp_idx,
            selected_root_idx,
            hw_options,
            optional_software_options: optional_software_catalog(),
            extra_packages_input: String::new(),
            has_btrfs_image,
            media_verify: MediaVerifyState::NotApplicable,
            network_status,
            wifi_modal_open: false,
            wifi_networks: Vec::new(),
            selected_wifi_idx: 0,
            wifi_password: String::new(),
            wifi_entering_password: false,
            wifi_scan_requested: false,
            wifi_connect_requested: None,
            just_try_requested: false,
            active_field_idx: 0,
            logs: Vec::new(),
            stream_progress: None,
            status_error: None,
            start_install_requested: false,
            dry_run,
        }
    }

    pub fn prepare_answers_for_install(&mut self) {
        let mut extras = collect_selected_hardware_packages(&self.hw_options);
        for tok in self
            .extra_packages_input
            .split(|c: char| c.is_whitespace() || c == ',')
        {
            let pkg = tok.trim();
            if !pkg.is_empty() && !extras.iter().any(|e| e == pkg) {
                extras.push(pkg.to_string());
            }
        }
        self.answers.extra_packages = extras;
        self.answers.optional_software =
            collect_selected_optional_software_ids(&self.optional_software_options);
    }

    fn sync_partition_mode(&mut self) {
        if self.use_existing_partitions {
            if let (Some(esp), Some(root)) = (
                self.partitions.get(self.selected_esp_idx),
                self.partitions.get(self.selected_root_idx),
            ) {
                self.answers.partition_mode = PartitionMode::ExistingPartitions {
                    esp_partition: esp.path.clone(),
                    root_partition: root.path.clone(),
                };
            }
        } else {
            self.answers.partition_mode = PartitionMode::WholeDisk;
        }
    }

    fn toggle_partition_mode(&mut self) {
        if self.use_existing_partitions {
            self.use_existing_partitions = false;
            self.active_field_idx = 0;
            self.sync_partition_mode();
        } else if self.partitions.len() < 2 {
            self.status_error =
                Some("Dual-boot mode requires at least 2 existing partitions (ESP + Root)".into());
        } else {
            self.use_existing_partitions = true;
            self.active_field_idx = 0;
            self.sync_partition_mode();
        }
    }

    fn hw_field_count(&self) -> usize {
        // N hardware options + online repos toggle + extra packages input
        self.hw_options.len() + 2
    }

    fn optional_software_field_count(&self) -> usize {
        // N optional software items + Continue row
        self.optional_software_options.len() + 1
    }

    pub fn active_text_field(&self) -> Option<TextField> {
        let hw_extra_idx = self.hw_options.len() + 1;
        match (self.step, self.active_field_idx) {
            (WizardStep::LocaleKeymap, 0) => Some(TextField::Locale),
            (WizardStep::LocaleKeymap, 2) => Some(TextField::Keymap),
            (WizardStep::LocaleKeymap, 3) => Some(TextField::Timezone),
            (WizardStep::StorageOptions, 3) => Some(TextField::LuksPassphrase),
            (WizardStep::StorageOptions, 6) => Some(TextField::Tpm2Pin),
            (WizardStep::HardwareNetwork, idx) if idx == hw_extra_idx => {
                Some(TextField::ExtraPackages)
            }
            (WizardStep::AccountHost, 0) => Some(TextField::Hostname),
            (WizardStep::AccountHost, 1) => Some(TextField::Username),
            (WizardStep::AccountHost, 2) => Some(TextField::Password),
            _ => None,
        }
    }

    /// Processes keyboard input; returns `true` when the user wants to quit the UI.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if self.wifi_modal_open {
            return self.handle_wifi_modal_key(key);
        }

        if key.code == KeyCode::Esc {
            return true;
        }
        self.status_error = None;

        match self.step {
            WizardStep::Done => return matches!(key.code, KeyCode::Enter | KeyCode::Char('q')),
            WizardStep::Installing => return false,
            WizardStep::Welcome => match key.code {
                KeyCode::Enter | KeyCode::Right => {
                    self.step = WizardStep::LocaleKeymap;
                    self.active_field_idx = 0;
                    return false;
                }
                KeyCode::Char('t') | KeyCode::Char('T') | KeyCode::Char(' ') => {
                    self.just_try_requested = true;
                    return false;
                }
                KeyCode::Char('s') | KeyCode::Char('S') | KeyCode::Char('q') => return true,
                _ => return false,
            },
            _ => {}
        }

        // Quick Russian/English switch on Locale field via Space.
        if self.step == WizardStep::LocaleKeymap
            && self.active_field_idx == 0
            && key.code == KeyCode::Char(' ')
        {
            if self.answers.locale == "en_US.UTF-8" {
                self.answers.locale = "ru_RU.UTF-8".into();
                self.answers.include_russian_locale = true;
            } else {
                self.answers.locale = "en_US.UTF-8".into();
            }
            return false;
        }

        if self.step == WizardStep::HardwareNetwork
            && self.active_text_field().is_none()
            && matches!(key.code, KeyCode::Char('w') | KeyCode::Char('W'))
        {
            self.wifi_scan_requested = true;
            return false;
        }

        if let Some(tf) = self.active_text_field()
            && handle_text_edit(&mut self.answers, &mut self.extra_packages_input, tf, key)
        {
            return false;
        }

        match key.code {
            KeyCode::Char('m') | KeyCode::Char('M') | KeyCode::Char(' ')
                if self.step == WizardStep::DiskSelect =>
            {
                self.toggle_partition_mode();
            }
            KeyCode::Tab if self.step == WizardStep::DiskSelect && self.use_existing_partitions => {
                self.active_field_idx = (self.active_field_idx + 1) % 2;
            }
            KeyCode::BackTab
                if self.step == WizardStep::DiskSelect && self.use_existing_partitions =>
            {
                self.active_field_idx = (self.active_field_idx + 1) % 2;
            }
            KeyCode::Tab | KeyCode::Down => match self.step {
                WizardStep::LocaleKeymap => {
                    self.active_field_idx = (self.active_field_idx + 1) % 4;
                }
                WizardStep::DiskSelect => {
                    if self.use_existing_partitions {
                        if !self.partitions.is_empty() {
                            if self.active_field_idx == 0 {
                                self.selected_esp_idx =
                                    (self.selected_esp_idx + 1) % self.partitions.len();
                            } else {
                                self.selected_root_idx =
                                    (self.selected_root_idx + 1) % self.partitions.len();
                            }
                            self.sync_partition_mode();
                        }
                    } else if !self.disks.is_empty() {
                        self.selected_disk_idx = (self.selected_disk_idx + 1) % self.disks.len();
                        self.answers.disk = self.disks[self.selected_disk_idx].path.clone();
                    }
                }
                WizardStep::StorageOptions => {
                    self.active_field_idx = (self.active_field_idx + 1) % 7;
                }
                WizardStep::HardwareNetwork => {
                    let count = self.hw_field_count();
                    self.active_field_idx = (self.active_field_idx + 1) % count;
                }
                WizardStep::OptionalSoftware => {
                    let count = self.optional_software_field_count();
                    self.active_field_idx = (self.active_field_idx + 1) % count;
                }
                WizardStep::AccountHost => {
                    self.active_field_idx = (self.active_field_idx + 1) % 3;
                }
                _ => {}
            },
            KeyCode::BackTab | KeyCode::Up => match self.step {
                WizardStep::LocaleKeymap => {
                    self.active_field_idx = (self.active_field_idx + 3) % 4;
                }
                WizardStep::DiskSelect => {
                    if self.use_existing_partitions {
                        if !self.partitions.is_empty() {
                            if self.active_field_idx == 0 {
                                self.selected_esp_idx =
                                    (self.selected_esp_idx + self.partitions.len() - 1)
                                        % self.partitions.len();
                            } else {
                                self.selected_root_idx =
                                    (self.selected_root_idx + self.partitions.len() - 1)
                                        % self.partitions.len();
                            }
                            self.sync_partition_mode();
                        }
                    } else if !self.disks.is_empty() {
                        self.selected_disk_idx =
                            (self.selected_disk_idx + self.disks.len() - 1) % self.disks.len();
                        self.answers.disk = self.disks[self.selected_disk_idx].path.clone();
                    }
                }
                WizardStep::StorageOptions => {
                    self.active_field_idx = (self.active_field_idx + 6) % 7;
                }
                WizardStep::HardwareNetwork => {
                    let count = self.hw_field_count();
                    self.active_field_idx = (self.active_field_idx + count - 1) % count;
                }
                WizardStep::OptionalSoftware => {
                    let count = self.optional_software_field_count();
                    self.active_field_idx = (self.active_field_idx + count - 1) % count;
                }
                WizardStep::AccountHost => {
                    self.active_field_idx = (self.active_field_idx + 2) % 3;
                }
                _ => {}
            },
            KeyCode::Char(' ') if self.step == WizardStep::LocaleKeymap => {
                if self.active_field_idx == 1 {
                    self.answers.include_russian_locale = !self.answers.include_russian_locale;
                }
            }
            KeyCode::Char(' ') if self.step == WizardStep::StorageOptions => {
                match self.active_field_idx {
                    0 => {
                        self.answers.encrypt_luks = !self.answers.encrypt_luks;
                        if !self.answers.encrypt_luks {
                            self.answers.enable_tpm2 = false;
                        }
                    }
                    1 => self.answers.enable_home_snapshots = !self.answers.enable_home_snapshots,
                    2 => self.answers.enable_hibernation = !self.answers.enable_hibernation,
                    4 => self.answers.enable_secure_boot = !self.answers.enable_secure_boot,
                    5 => {
                        self.answers.enable_tpm2 = !self.answers.enable_tpm2;
                        if self.answers.enable_tpm2 {
                            self.answers.encrypt_luks = true;
                        }
                    }
                    _ => {}
                }
            }
            KeyCode::Char(' ') if self.step == WizardStep::HardwareNetwork => {
                if self.active_field_idx < self.hw_options.len() {
                    let opt = &mut self.hw_options[self.active_field_idx];
                    opt.enabled = !opt.enabled;
                } else if self.active_field_idx == self.hw_options.len() {
                    self.answers.enable_online_repos = !self.answers.enable_online_repos;
                }
            }
            KeyCode::Char(' ') | KeyCode::Enter if self.step == WizardStep::OptionalSoftware => {
                if self.active_field_idx < self.optional_software_options.len() {
                    let opt = &mut self.optional_software_options[self.active_field_idx];
                    opt.enabled = !opt.enabled;
                } else {
                    self.next_step();
                }
            }
            KeyCode::Left => self.prev_step(),
            KeyCode::Right | KeyCode::Enter => self.next_step(),
            _ => {}
        }
        false
    }

    fn handle_wifi_modal_key(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::Esc {
            self.wifi_modal_open = false;
            self.wifi_entering_password = false;
            self.wifi_password.clear();
            return false;
        }
        if self.wifi_entering_password {
            match key.code {
                KeyCode::Enter => {
                    if let Some(net) = self.wifi_networks.get(self.selected_wifi_idx) {
                        self.wifi_connect_requested =
                            Some((net.ssid.clone(), self.wifi_password.clone()));
                        self.wifi_entering_password = false;
                    }
                }
                KeyCode::Backspace => {
                    self.wifi_password.pop();
                }
                KeyCode::Char(c) => self.wifi_password.push(c),
                _ => {}
            }
            return false;
        }

        match key.code {
            KeyCode::Up => {
                if !self.wifi_networks.is_empty() {
                    self.selected_wifi_idx = (self.selected_wifi_idx + self.wifi_networks.len()
                        - 1)
                        % self.wifi_networks.len();
                }
            }
            KeyCode::Down => {
                if !self.wifi_networks.is_empty() {
                    self.selected_wifi_idx =
                        (self.selected_wifi_idx + 1) % self.wifi_networks.len();
                }
            }
            KeyCode::Enter => {
                if let Some(net) = self.wifi_networks.get(self.selected_wifi_idx) {
                    if net.security.eq_ignore_ascii_case("open") {
                        self.wifi_connect_requested = Some((net.ssid.clone(), String::new()));
                    } else {
                        self.wifi_password.clear();
                        self.wifi_entering_password = true;
                    }
                }
            }
            _ => {}
        }
        false
    }

    fn prev_step(&mut self) {
        self.active_field_idx = 0;
        self.step = match self.step {
            WizardStep::Welcome => WizardStep::Welcome,
            WizardStep::LocaleKeymap => WizardStep::Welcome,
            WizardStep::DiskSelect => WizardStep::LocaleKeymap,
            WizardStep::StorageOptions => WizardStep::DiskSelect,
            WizardStep::HardwareNetwork => WizardStep::StorageOptions,
            WizardStep::OptionalSoftware => WizardStep::HardwareNetwork,
            WizardStep::AccountHost => WizardStep::OptionalSoftware,
            WizardStep::Review => WizardStep::AccountHost,
            other => other,
        };
    }

    fn next_step(&mut self) {
        self.active_field_idx = 0;
        match self.step {
            WizardStep::Welcome => self.step = WizardStep::LocaleKeymap,
            WizardStep::LocaleKeymap => self.step = WizardStep::DiskSelect,
            WizardStep::DiskSelect => {
                if let PartitionMode::ExistingPartitions {
                    esp_partition,
                    root_partition,
                } = &self.answers.partition_mode
                    && esp_partition == root_partition
                {
                    self.status_error = Some("ESP and Root partitions must be different".into());
                    return;
                }
                self.step = WizardStep::StorageOptions;
            }
            WizardStep::StorageOptions => self.step = WizardStep::HardwareNetwork,
            WizardStep::HardwareNetwork => self.step = WizardStep::OptionalSoftware,
            WizardStep::OptionalSoftware => self.step = WizardStep::AccountHost,
            WizardStep::AccountHost => match self.answers.validate() {
                Ok(()) => {
                    self.prepare_answers_for_install();
                    self.step = WizardStep::Review;
                }
                Err(e) => self.status_error = Some(e.to_string()),
            },
            WizardStep::Review => {
                if let MediaVerifyState::Failed(err) = &self.media_verify {
                    self.status_error = Some(err.clone());
                    return;
                }
                self.step = WizardStep::Installing;
                self.start_install_requested = true;
            }
            WizardStep::Installing | WizardStep::Done => {}
        }
    }
}

fn handle_text_edit(
    answers: &mut InstallAnswers,
    extra_packages_input: &mut String,
    field: TextField,
    key: KeyEvent,
) -> bool {
    let target: &mut String = match field {
        TextField::Locale => &mut answers.locale,
        TextField::Keymap => &mut answers.keymap,
        TextField::Timezone => &mut answers.timezone,
        TextField::LuksPassphrase => answers.luks_passphrase.get_or_insert_with(String::new),
        TextField::Tpm2Pin => answers.tpm2_pin.get_or_insert_with(String::new),
        TextField::ExtraPackages => extra_packages_input,
        TextField::Hostname => &mut answers.hostname,
        TextField::Username => &mut answers.username,
        TextField::Password => &mut answers.password,
    };
    match key.code {
        KeyCode::Char(c) if !(c == ' ' && field == TextField::Locale) => {
            target.push(c);
            true
        }
        KeyCode::Backspace => {
            target.pop();
            true
        }
        _ => false,
    }
}

pub fn render(f: &mut Frame<'_>, state: &WizardState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(12),
            Constraint::Length(3),
        ])
        .split(f.area());

    let mode_tag = if state.dry_run {
        " [DRY-RUN]"
    } else if state.has_btrfs_image {
        " [BTRFS OFFLINE IMAGE]"
    } else {
        ""
    };
    let header = Paragraph::new(Line::from(vec![
        Span::styled(
            format!(" Conchy OS Installer{mode_tag} "),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  (Void Linux • Btrfs • Snapper • Limine UEFI)"),
    ]))
    .block(Block::default().borders(Borders::ALL));
    f.render_widget(header, chunks[0]);

    match state.step {
        WizardStep::Welcome => render_welcome(f, chunks[1], state),
        WizardStep::LocaleKeymap => render_locale(f, chunks[1], state),
        WizardStep::DiskSelect => render_disks(f, chunks[1], state),
        WizardStep::StorageOptions => render_storage(f, chunks[1], state),
        WizardStep::HardwareNetwork => render_hardware_network(f, chunks[1], state),
        WizardStep::OptionalSoftware => render_optional_software(f, chunks[1], state),
        WizardStep::AccountHost => render_account(f, chunks[1], state),
        WizardStep::Review => render_review(f, chunks[1], state),
        WizardStep::Installing | WizardStep::Done => render_progress(f, chunks[1], state),
    }

    if state.wifi_modal_open {
        render_wifi_modal(f, f.area(), state);
    }

    let footer_text = if let Some(err) = &state.status_error {
        Line::from(Span::styled(
            format!("Error: {err}"),
            Style::default().fg(Color::Red),
        ))
    } else if state.step == WizardStep::Welcome {
        Line::from(
            "Enter = Install Conchy OS  •  T / Space = Just Try Live Desktop  •  S / Esc = Rescue Shell",
        )
    } else if state.step == WizardStep::DiskSelect {
        Line::from(
            "Up/Down = select  •  M/Space = toggle Whole Disk / Dual Boot  •  Tab = switch ESP/Root  •  Left = back  •  Enter = next",
        )
    } else if state.step == WizardStep::HardwareNetwork {
        Line::from(
            "Up/Down = select  •  Space = toggle  •  W = Wi-Fi  •  Left = back  •  Enter = next",
        )
    } else if state.step == WizardStep::OptionalSoftware {
        Line::from(
            "Up/Down = select  •  Space/Enter = toggle  •  Right = next  •  Left = back  •  Esc = quit",
        )
    } else {
        Line::from(
            "Keys: Up/Down or Tab = select field  •  Space = toggle  •  Left = back  •  Enter/Right = next  •  Esc = quit",
        )
    };
    let footer = Paragraph::new(footer_text).block(Block::default().borders(Borders::ALL));
    f.render_widget(footer, chunks[2]);
}

fn render_welcome(f: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let verify_line = match &state.media_verify {
        MediaVerifyState::NotApplicable => Line::from(Span::styled(
            "Media mode: Package / Repository install",
            Style::default().fg(Color::Gray),
        )),
        MediaVerifyState::Verifying => Line::from(Span::styled(
            "Media check: Verifying SHA-256 checksums & warming RAM cache...",
            Style::default().fg(Color::Yellow),
        )),
        MediaVerifyState::Verified { checked_files } => Line::from(Span::styled(
            format!(
                "Media check: Verified OK ({checked_files} files) — ready for fast offline install"
            ),
            Style::default().fg(Color::Green),
        )),
        MediaVerifyState::Failed(err) => Line::from(Span::styled(
            format!("Media check FAILED: {err}"),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        )),
    };

    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            "   ██████╗ ██████╗ ███╗   ██╗ ██████╗██╗  ██╗██╗   ██╗",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "  ██╔════╝██╔═══██╗████╗  ██║██╔════╝██║  ██║╚██╗ ██╔╝",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "  ██║     ██║   ██║██╔██╗ ██║██║     ███████║ ╚████╔╝ ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "  ╚██████╗╚██████╔╝██║ ╚████║╚██████╗██║  ██║   ██║   ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "  [Enter]  Install Conchy OS (fast offline Btrfs image + hardware detection)",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "  [T]      Just Try Conchy OS Live (launches full desktop without touching disks)",
            Style::default().fg(Color::Yellow),
        )),
        Line::from("  [S]      Drop to Rescue Shell"),
        Line::from(""),
        verify_line,
        Line::from(format!("Network: {}", state.network_status.active_summary)),
    ];

    let p = Paragraph::new(lines).wrap(Wrap { trim: false }).block(
        Block::default()
            .title("Welcome to Conchy OS")
            .borders(Borders::ALL),
    );
    f.render_widget(p, area);
}

fn field_line(label: &str, val: &str, active: bool, masked: bool) -> Line<'static> {
    let shown = if masked {
        "*".repeat(val.len())
    } else {
        val.to_string()
    };
    let style = if active {
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    Line::from(Span::styled(
        format!("{} {label}: {shown}", if active { ">" } else { " " }),
        style,
    ))
}

fn render_locale(f: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let lines = vec![
        field_line(
            "Primary Locale (Space: en_US / ru_RU, or type custom)",
            &state.answers.locale,
            state.active_field_idx == 0,
            false,
        ),
        field_line(
            "Keep native Russian locale (ru_RU.UTF-8)",
            if state.answers.include_russian_locale {
                "[x]"
            } else {
                "[ ]"
            },
            state.active_field_idx == 1,
            false,
        ),
        field_line(
            "Keymap",
            &state.answers.keymap,
            state.active_field_idx == 2,
            false,
        ),
        field_line(
            "Timezone",
            &state.answers.timezone,
            state.active_field_idx == 3,
            false,
        ),
    ];
    let p = Paragraph::new(lines).block(
        Block::default()
            .title("Step 1/7: Language (EN/RU), Keymap & Timezone")
            .borders(Borders::ALL),
    );
    f.render_widget(p, area);
}

fn render_disks(f: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(6)])
        .split(area);

    let mode_text = if state.use_existing_partitions {
        Line::from(vec![
            Span::styled(
                "Mode: Existing Partitions (Dual Boot — ESP preserved, Root formatted)  ",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("[press M/Space for Whole Disk]"),
        ])
    } else {
        Line::from(vec![
            Span::styled(
                "Mode: Whole Disk GPT (default — wipes selected disk)  ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("[press M/Space for Dual Boot / Existing Partitions]"),
        ])
    };
    let mode_bar = Paragraph::new(mode_text).block(
        Block::default()
            .title("Step 2/7: Partitioning Mode")
            .borders(Borders::ALL),
    );
    f.render_widget(mode_bar, chunks[0]);

    if state.use_existing_partitions {
        let panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(chunks[1]);

        let format_part = |p: &BlockPartition| -> String {
            let fs = p.fstype.as_deref().unwrap_or("unknown");
            let lbl = p
                .label
                .as_deref()
                .map(|l| format!(" \"{l}\""))
                .unwrap_or_default();
            format!("{} ({:.1} GiB, {fs}{lbl})", p.path.display(), p.size_gib())
        };

        let esp_items: Vec<ListItem<'_>> = state
            .partitions
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let selected = i == state.selected_esp_idx;
                let active = state.active_field_idx == 0;
                let marker = if selected { ">" } else { " " };
                let style = if selected && active {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else if selected {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default()
                };
                ListItem::new(Span::styled(format!("{marker} {}", format_part(p)), style))
            })
            .collect();
        let esp_title = if state.active_field_idx == 0 {
            "Existing ESP (/boot, NOT formatted) [ACTIVE]"
        } else {
            "Existing ESP (/boot, NOT formatted)"
        };
        f.render_widget(
            List::new(esp_items).block(Block::default().title(esp_title).borders(Borders::ALL)),
            panes[0],
        );

        let root_items: Vec<ListItem<'_>> = state
            .partitions
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let selected = i == state.selected_root_idx;
                let active = state.active_field_idx == 1;
                let marker = if selected { ">" } else { " " };
                let style = if selected && active {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else if selected {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default()
                };
                ListItem::new(Span::styled(format!("{marker} {}", format_part(p)), style))
            })
            .collect();
        let root_title = if state.active_field_idx == 1 {
            "Target Root Partition (WILL BE FORMATTED) [ACTIVE]"
        } else {
            "Target Root Partition (WILL BE FORMATTED)"
        };
        f.render_widget(
            List::new(root_items).block(Block::default().title(root_title).borders(Borders::ALL)),
            panes[1],
        );
        return;
    }

    let items: Vec<ListItem<'_>> = if state.disks.is_empty() {
        vec![ListItem::new(format!(
            "No physical disks detected; using {}",
            state.answers.disk.display()
        ))]
    } else {
        state
            .disks
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let marker = if i == state.selected_disk_idx {
                    ">"
                } else {
                    " "
                };
                let style = if i == state.selected_disk_idx {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                ListItem::new(Span::styled(
                    format!(
                        "{marker} {}  ({:.1} GiB)  {}",
                        d.path.display(),
                        d.size_gib(),
                        d.model
                    ),
                    style,
                ))
            })
            .collect()
    };
    let list = List::new(items).block(
        Block::default()
            .title("Target Disk (Whole Disk GPT)")
            .borders(Borders::ALL),
    );
    f.render_widget(list, chunks[1]);
}

fn render_storage(f: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let pass = state.answers.luks_passphrase.as_deref().unwrap_or("");
    let tpm_pin = state.answers.tpm2_pin.as_deref().unwrap_or("");
    let lines = vec![
        field_line(
            "Encrypt root with LUKS2",
            if state.answers.encrypt_luks {
                "[x]"
            } else {
                "[ ]"
            },
            state.active_field_idx == 0,
            false,
        ),
        field_line(
            "Enable Snapper /home snapshots",
            if state.answers.enable_home_snapshots {
                "[x]"
            } else {
                "[ ]"
            },
            state.active_field_idx == 1,
            false,
        ),
        field_line(
            "Create @swap swapfile for hibernation",
            if state.answers.enable_hibernation {
                "[x]"
            } else {
                "[ ]"
            },
            state.active_field_idx == 2,
            false,
        ),
        field_line(
            "LUKS2 Passphrase (if enabled)",
            pass,
            state.active_field_idx == 3,
            true,
        ),
        field_line(
            "Enable UEFI Secure Boot (sbctl + Limine BLAKE2b)",
            if state.answers.enable_secure_boot {
                "[x]"
            } else {
                "[ ]"
            },
            state.active_field_idx == 4,
            false,
        ),
        field_line(
            "Enable TPM2 + PIN unlock (PCR 7)",
            if state.answers.enable_tpm2 {
                "[x]"
            } else {
                "[ ]"
            },
            state.active_field_idx == 5,
            false,
        ),
        field_line(
            "TPM2 PIN (if TPM2 enabled)",
            tpm_pin,
            state.active_field_idx == 6,
            true,
        ),
    ];
    let p = Paragraph::new(lines).block(
        Block::default()
            .title("Step 3/7: Btrfs, LUKS2, TPM2+PIN & Secure Boot")
            .borders(Borders::ALL),
    );
    f.render_widget(p, area);
}

fn render_hardware_network(f: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled(
        format!(
            "Network: {}  (press W for Wi-Fi)",
            state.network_status.active_summary
        ),
        Style::default().fg(if state.network_status.online {
            Color::Green
        } else {
            Color::Gray
        }),
    )));
    lines.push(Line::from(""));

    for (idx, opt) in state.hw_options.iter().enumerate() {
        let active = state.active_field_idx == idx;
        let check = if opt.enabled { "[x]" } else { "[ ]" };
        let nonfree = if opt.requires_nonfree {
            " [nonfree]"
        } else {
            ""
        };
        let style = if active {
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        lines.push(Line::from(Span::styled(
            format!(
                "{} {check} {}{nonfree} — {} ({})",
                if active { ">" } else { " " },
                opt.label,
                opt.reason,
                opt.packages.join(", ")
            ),
            style,
        )));
    }

    lines.push(Line::from(""));
    let online_idx = hw_online_idx(state);
    lines.push(field_line(
        "Allow online repositories for extra/rare packages",
        if state.answers.enable_online_repos {
            "[x]"
        } else {
            "[ ]"
        },
        state.active_field_idx == online_idx,
        false,
    ));
    lines.push(field_line(
        "Extra packages (space-separated, optional)",
        &state.extra_packages_input,
        state.active_field_idx == online_idx + 1,
        false,
    ));

    let p = Paragraph::new(lines).wrap(Wrap { trim: true }).block(
        Block::default()
            .title("Step 4/7: Detected Hardware Drivers & Optional Network")
            .borders(Borders::ALL),
    );
    f.render_widget(p, area);
}

fn hw_online_idx(state: &WizardState) -> usize {
    state.hw_options.len()
}

fn render_optional_software(f: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let selected_count = state
        .optional_software_options
        .iter()
        .filter(|o| o.enabled)
        .count();
    let net_note = if state.network_status.online {
        "Online: will install best-effort during setup; any blocked/failed item defers to conchy-finish-apps"
    } else {
        "Offline: selected items will be queued in /usr/local/bin/conchy-finish-apps"
    };

    let mut lines: Vec<Line<'_>> = vec![
        Line::from(Span::styled(
            format!("Selected: {selected_count}  •  {net_note}"),
            Style::default().fg(if state.network_status.online {
                Color::Green
            } else {
                Color::Gray
            }),
        )),
        Line::from(""),
    ];

    let mut current_category: Option<SoftwareCategory> = None;
    let mut active_line_idx: usize = 0;

    for (idx, opt) in state.optional_software_options.iter().enumerate() {
        if current_category != Some(opt.category) {
            current_category = Some(opt.category);
            lines.push(Line::from(Span::styled(
                format!(" {} ", opt.category.title()),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )));
        }

        let active = state.active_field_idx == idx;
        if active {
            active_line_idx = lines.len();
        }
        let marker = if active { ">" } else { " " };
        let check = if opt.enabled { "[x]" } else { "[ ]" };
        let row_style = if active {
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
        } else if opt.enabled {
            Style::default().fg(Color::Green)
        } else {
            Style::default()
        };
        let tag_color = if opt.source_tag.starts_with("[XBPS") {
            Color::Green
        } else if opt.source_tag.starts_with("[Flatpak") {
            Color::Magenta
        } else {
            Color::Cyan
        };
        let tag_style = if active {
            row_style
        } else {
            Style::default().fg(tag_color)
        };

        lines.push(Line::from(vec![
            Span::styled(format!(" {marker} {check} {} ", opt.label), row_style),
            Span::styled(opt.source_tag.clone(), tag_style),
        ]));
    }

    lines.push(Line::from(""));
    let continue_active = state.active_field_idx == state.optional_software_options.len();
    if continue_active {
        active_line_idx = lines.len();
    }
    lines.push(Line::from(Span::styled(
        format!(
            " {} [ Continue to User & Hostname -> ]  (or press Right anytime)",
            if continue_active { ">" } else { " " }
        ),
        if continue_active {
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Green)
        },
    )));

    let inner_height = area.height.saturating_sub(2) as usize;
    let max_scroll = lines.len().saturating_sub(inner_height);
    let scroll_y = if inner_height == 0 || active_line_idx + 2 <= inner_height {
        0
    } else {
        (active_line_idx + 2 - inner_height).min(max_scroll)
    };

    let p = Paragraph::new(lines).scroll((scroll_y as u16, 0)).block(
        Block::default()
            .title("Step 5/7: Optional Software & AI Tools (all unchecked by default)")
            .borders(Borders::ALL),
    );
    f.render_widget(p, area);
}

fn render_wifi_modal(f: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let popup = Rect {
        x: area.width / 8,
        y: area.height / 6,
        width: (area.width * 3) / 4,
        height: (area.height * 2) / 3,
    };
    f.render_widget(Clear, popup);

    let mut lines = Vec::new();
    if state.wifi_entering_password {
        let ssid = state
            .wifi_networks
            .get(state.selected_wifi_idx)
            .map(|n| n.ssid.as_str())
            .unwrap_or("");
        lines.push(Line::from(format!("Connect to Wi-Fi: {ssid}")));
        lines.push(Line::from(format!(
            "Password: {}",
            "*".repeat(state.wifi_password.len())
        )));
        lines.push(Line::from(""));
        lines.push(Line::from("Enter = connect  •  Esc = cancel"));
    } else if state.wifi_networks.is_empty() {
        lines.push(Line::from("No Wi-Fi networks found. Press Esc to close."));
    } else {
        for (i, net) in state.wifi_networks.iter().enumerate() {
            let active = i == state.selected_wifi_idx;
            let mark = if active { ">" } else { " " };
            let used = if net.in_use { " [connected]" } else { "" };
            let style = if active {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            lines.push(Line::from(Span::styled(
                format!(
                    "{mark} {:3}%  {:10}  {}{used}",
                    net.signal, net.security, net.ssid
                ),
                style,
            )));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(
            "Up/Down = choose  •  Enter = connect  •  Esc = close",
        ));
    }

    let p = Paragraph::new(lines).block(
        Block::default()
            .title("Wi-Fi Networks (nmcli)")
            .borders(Borders::ALL),
    );
    f.render_widget(p, popup);
}

fn render_account(f: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let lines = vec![
        field_line(
            "Hostname",
            &state.answers.hostname,
            state.active_field_idx == 0,
            false,
        ),
        field_line(
            "Username",
            &state.answers.username,
            state.active_field_idx == 1,
            false,
        ),
        field_line(
            "Password",
            &state.answers.password,
            state.active_field_idx == 2,
            true,
        ),
    ];
    let p = Paragraph::new(lines).block(
        Block::default()
            .title("Step 6/7: User & Hostname")
            .borders(Borders::ALL),
    );
    f.render_widget(p, area);
}

fn render_review(f: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let plan = build_install_plan(&state.answers);
    let subvols: Vec<String> = plan.subvolumes.iter().map(|s| s.name.clone()).collect();
    let hw_pkgs = if state.answers.extra_packages.is_empty() {
        "none (base desktop image only)".to_string()
    } else {
        state.answers.extra_packages.join(", ")
    };
    let opt_sw = if state.answers.optional_software.is_empty() {
        "none (fast pure base desktop)".to_string()
    } else if state.network_status.online {
        state.answers.optional_software.join(", ")
    } else {
        format!(
            "{} (offline: deferred to conchy-finish-apps)",
            state.answers.optional_software.join(", ")
        )
    };
    let (disk_line, confirm_line) = match &plan.partition_mode {
        PartitionMode::WholeDisk => (
            format!(
                "Disk: {} (Whole Disk GPT: ESP={} Root={})",
                state.answers.disk.display(),
                plan.esp_partition.display(),
                plan.root_partition.display()
            ),
            "Press ENTER to wipe target disk and start installation.",
        ),
        PartitionMode::ExistingPartitions {
            esp_partition,
            root_partition,
        } => (
            format!(
                "Dual Boot (Existing Partitions): ESP={} (preserved)  Root={} (formatted)",
                esp_partition.display(),
                root_partition.display()
            ),
            "Press ENTER to format root partition and start installation (ESP preserved).",
        ),
    };
    let lines = vec![
        Line::from(format!(
            "Source: {} (online repos: {})",
            if state.has_btrfs_image {
                "Pre-built Offline Btrfs Image (conchy-root.sfs)"
            } else {
                "XBPS Repository"
            },
            state.answers.enable_online_repos
        )),
        Line::from(disk_line),
        Line::from(format!(
            "Encryption (LUKS2): {}  •  TPM2: {}  •  Secure Boot: {}",
            plan.encrypt_luks, plan.enable_tpm2, plan.enable_secure_boot
        )),
        Line::from(format!("Btrfs Subvolumes: {}", subvols.join(", "))),
        Line::from(format!(
            "Hibernation @swap: {} ({} MiB)",
            plan.enable_hibernation, plan.swap_size_mib
        )),
        Line::from(format!("Hardware / Extra delta packages: {hw_pkgs}")),
        Line::from(format!("Optional software: {opt_sw}")),
        Line::from(format!(
            "User: {}@{}  •  Locale: {} (ru_RU={})  •  TZ: {}",
            state.answers.username,
            state.answers.hostname,
            state.answers.locale,
            state.answers.include_russian_locale,
            state.answers.timezone
        )),
        Line::from(""),
        Line::from(Span::styled(
            confirm_line,
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )),
    ];
    let p = Paragraph::new(lines).wrap(Wrap { trim: true }).block(
        Block::default()
            .title("Step 7/7: Review & Confirm")
            .borders(Borders::ALL),
    );
    f.render_widget(p, area);
}

fn render_progress(f: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let title = if state.step == WizardStep::Done {
        "Installation Complete (press Enter or q to exit)"
    } else {
        "Installing Conchy OS..."
    };

    if let Some(sp) = state.stream_progress {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(6)])
            .split(area);
        let pct = ((sp.bytes_written as f64 / sp.total_bytes.max(1) as f64) * 100.0)
            .clamp(0.0, 100.0) as u16;
        let label = format!(
            "Btrfs Image: {pct}%  ({:.0} / {:.0} MiB • {:.0} MiB/s)",
            sp.bytes_written as f64 / (1024.0 * 1024.0),
            sp.total_bytes as f64 / (1024.0 * 1024.0),
            sp.mib_per_sec
        );
        let gauge = Gauge::default()
            .block(
                Block::default()
                    .title("Streaming Root Image")
                    .borders(Borders::ALL),
            )
            .gauge_style(Style::default().fg(Color::Cyan))
            .percent(pct)
            .label(label);
        f.render_widget(gauge, split[0]);
        render_log_box(f, split[1], title, &state.logs);
    } else {
        render_log_box(f, area, title, &state.logs);
    }
}

fn render_log_box(f: &mut Frame<'_>, area: Rect, title: &str, logs: &[String]) {
    let max_lines = area.height.saturating_sub(2) as usize;
    let tail_start = logs.len().saturating_sub(max_lines.max(1));
    let lines: Vec<Line<'_>> = logs[tail_start..]
        .iter()
        .map(|s| Line::from(s.as_str()))
        .collect();
    let p = Paragraph::new(lines)
        .wrap(Wrap { trim: true })
        .block(Block::default().title(title).borders(Borders::ALL));
    f.render_widget(p, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn tui_wizard_renders_all_screens_without_panicking() {
        let disks = vec![BlockDisk {
            path: "/dev/vda".into(),
            name: "vda".into(),
            size_bytes: 20 * 1024 * 1024 * 1024,
            model: "VirtIO".into(),
        }];
        let mut st = WizardState::new(
            disks,
            Vec::new(),
            vec![HardwarePackageOption {
                id: "intel-ucode".into(),
                label: "Intel CPU Microcode".into(),
                reason: "Intel CPU detected".into(),
                packages: vec!["intel-ucode".into()],
                enabled: true,
                requires_nonfree: true,
            }],
            true,
            NetworkStatus::default(),
            true,
            None,
        );
        st.answers.password = "pw".into();
        let backend = TestBackend::new(100, 28);
        let mut terminal = Terminal::new(backend).unwrap();

        for _ in 0..8 {
            terminal.draw(|f| render(f, &st)).unwrap();
            let advance_key = if st.step == WizardStep::OptionalSoftware {
                KeyCode::Right
            } else {
                KeyCode::Enter
            };
            st.handle_key(KeyEvent::new(advance_key, KeyModifiers::NONE));
        }
        assert_eq!(st.step, WizardStep::Installing);
        assert!(st.start_install_requested);
        assert_eq!(st.answers.extra_packages, vec!["intel-ucode".to_string()]);
        assert!(st.answers.optional_software.is_empty());
    }

    #[test]
    fn tui_optional_software_toggles_with_space_and_enter_and_scrolls() {
        let mut st = WizardState::new(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            true,
            NetworkStatus::default(),
            true,
            None,
        );
        st.answers.password = "pw".into();
        st.step = WizardStep::OptionalSoftware;
        assert!(st.optional_software_options.iter().all(|o| !o.enabled));

        let backend = TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        // Toggle item 0 (libreoffice) with Space
        st.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(st.optional_software_options[0].enabled);

        // Move down to item 1 (onlyoffice) and toggle with Enter
        st.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        st.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(st.optional_software_options[1].enabled);
        assert_eq!(st.step, WizardStep::OptionalSoftware);

        // Navigate down through all remaining items to Continue row and render each
        for _ in 1..st.optional_software_options.len() {
            st.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            terminal.draw(|f| render(f, &st)).unwrap();
        }
        // Now on Continue row (len): Enter advances to AccountHost
        assert_eq!(st.active_field_idx, st.optional_software_options.len());
        st.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(st.step, WizardStep::AccountHost);

        // Advance to Review and check answers.optional_software
        st.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(st.step, WizardStep::Review);
        assert_eq!(
            st.answers.optional_software,
            vec!["libreoffice".to_string(), "onlyoffice".to_string()]
        );
        terminal.draw(|f| render(f, &st)).unwrap();
    }

    #[test]
    fn tui_accepts_spaces_in_luks_passphrase_and_tpm2_pin() {
        let mut st = WizardState::new(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            false,
            NetworkStatus::default(),
            true,
            None,
        );
        st.step = WizardStep::StorageOptions;

        // Field 3 = LuksPassphrase
        st.active_field_idx = 3;
        for c in "correct horse battery".chars() {
            st.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(
            st.answers.luks_passphrase.as_deref(),
            Some("correct horse battery")
        );

        // Field 6 = Tpm2Pin
        st.active_field_idx = 6;
        for c in "12 34 56".chars() {
            st.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(st.answers.tpm2_pin.as_deref(), Some("12 34 56"));
    }

    #[test]
    fn tui_toggles_existing_partitions_dual_boot_mode() {
        let disks = vec![BlockDisk {
            path: "/dev/nvme0n1".into(),
            name: "nvme0n1".into(),
            size_bytes: 500 * 1024 * 1024 * 1024,
            model: "NVMe".into(),
        }];
        let parts = vec![
            BlockPartition {
                path: "/dev/nvme0n1p1".into(),
                name: "nvme0n1p1".into(),
                disk_path: "/dev/nvme0n1".into(),
                part_num: 1,
                size_bytes: 512 * 1024 * 1024,
                fstype: Some("vfat".into()),
                label: Some("EFI".into()),
            },
            BlockPartition {
                path: "/dev/nvme0n1p5".into(),
                name: "nvme0n1p5".into(),
                disk_path: "/dev/nvme0n1".into(),
                part_num: 5,
                size_bytes: 100 * 1024 * 1024 * 1024,
                fstype: Some("btrfs".into()),
                label: Some("Linux".into()),
            },
        ];
        let mut st = WizardState::new(
            disks,
            parts,
            Vec::new(),
            true,
            NetworkStatus::default(),
            true,
            None,
        );
        st.step = WizardStep::DiskSelect;
        assert_eq!(st.answers.partition_mode, PartitionMode::WholeDisk);

        // Toggle to ExistingPartitions via 'm'
        st.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert!(st.use_existing_partitions);
        assert_eq!(
            st.answers.partition_mode,
            PartitionMode::ExistingPartitions {
                esp_partition: "/dev/nvme0n1p1".into(),
                root_partition: "/dev/nvme0n1p5".into(),
            }
        );

        let backend = TestBackend::new(100, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &st)).unwrap();

        // Toggle back to WholeDisk via 'm'
        st.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert!(!st.use_existing_partitions);
        assert_eq!(st.answers.partition_mode, PartitionMode::WholeDisk);
    }
}
