use std::path::PathBuf;

use conchy_install_core::{BlockDisk, InstallAnswers, build_install_plan};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardStep {
    LocaleKeymap,
    DiskSelect,
    StorageOptions,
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
    pub active_field_idx: usize,
    pub logs: Vec<String>,
    pub status_error: Option<String>,
    pub start_install_requested: bool,
    pub dry_run: bool,
}

impl WizardState {
    pub fn new(disks: Vec<BlockDisk>, dry_run: bool, log_path: Option<PathBuf>) -> Self {
        let mut answers = InstallAnswers::default();
        if let Some(first) = disks.first() {
            answers.disk = first.path.clone();
        }
        if let Some(p) = log_path {
            answers.log_path = p;
        }
        Self {
            step: WizardStep::LocaleKeymap,
            answers,
            disks,
            selected_disk_idx: 0,
            active_field_idx: 0,
            logs: Vec::new(),
            status_error: None,
            start_install_requested: false,
            dry_run,
        }
    }

    pub fn active_text_field(&self) -> Option<TextField> {
        match (self.step, self.active_field_idx) {
            (WizardStep::LocaleKeymap, 0) => Some(TextField::Locale),
            (WizardStep::LocaleKeymap, 1) => Some(TextField::Keymap),
            (WizardStep::LocaleKeymap, 2) => Some(TextField::Timezone),
            (WizardStep::StorageOptions, 3) => Some(TextField::LuksPassphrase),
            (WizardStep::StorageOptions, 6) => Some(TextField::Tpm2Pin),
            (WizardStep::AccountHost, 0) => Some(TextField::Hostname),
            (WizardStep::AccountHost, 1) => Some(TextField::Username),
            (WizardStep::AccountHost, 2) => Some(TextField::Password),
            _ => None,
        }
    }

    /// Processes keyboard input; returns `true` when the user wants to quit the UI.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::Esc {
            return true;
        }
        self.status_error = None;

        match self.step {
            WizardStep::Done => return matches!(key.code, KeyCode::Enter | KeyCode::Char('q')),
            WizardStep::Installing => return false,
            _ => {}
        }

        if let Some(tf) = self.active_text_field()
            && handle_text_edit(&mut self.answers, tf, key)
        {
            return false;
        }

        match key.code {
            KeyCode::Tab | KeyCode::Down => match self.step {
                WizardStep::LocaleKeymap => {
                    self.active_field_idx = (self.active_field_idx + 1) % 3;
                }
                WizardStep::DiskSelect => {
                    if !self.disks.is_empty() {
                        self.selected_disk_idx = (self.selected_disk_idx + 1) % self.disks.len();
                        self.answers.disk = self.disks[self.selected_disk_idx].path.clone();
                    }
                }
                WizardStep::StorageOptions => {
                    self.active_field_idx = (self.active_field_idx + 1) % 7;
                }
                WizardStep::AccountHost => {
                    self.active_field_idx = (self.active_field_idx + 1) % 3;
                }
                _ => {}
            },
            KeyCode::BackTab | KeyCode::Up => match self.step {
                WizardStep::LocaleKeymap => {
                    self.active_field_idx = (self.active_field_idx + 2) % 3;
                }
                WizardStep::DiskSelect => {
                    if !self.disks.is_empty() {
                        self.selected_disk_idx =
                            (self.selected_disk_idx + self.disks.len() - 1) % self.disks.len();
                        self.answers.disk = self.disks[self.selected_disk_idx].path.clone();
                    }
                }
                WizardStep::StorageOptions => {
                    self.active_field_idx = (self.active_field_idx + 6) % 7;
                }
                WizardStep::AccountHost => {
                    self.active_field_idx = (self.active_field_idx + 2) % 3;
                }
                _ => {}
            },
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
            KeyCode::Left => self.prev_step(),
            KeyCode::Right | KeyCode::Enter => self.next_step(),
            _ => {}
        }
        false
    }

    fn prev_step(&mut self) {
        self.active_field_idx = 0;
        self.step = match self.step {
            WizardStep::LocaleKeymap => WizardStep::LocaleKeymap,
            WizardStep::DiskSelect => WizardStep::LocaleKeymap,
            WizardStep::StorageOptions => WizardStep::DiskSelect,
            WizardStep::AccountHost => WizardStep::StorageOptions,
            WizardStep::Review => WizardStep::AccountHost,
            other => other,
        };
    }

    fn next_step(&mut self) {
        self.active_field_idx = 0;
        match self.step {
            WizardStep::LocaleKeymap => self.step = WizardStep::DiskSelect,
            WizardStep::DiskSelect => self.step = WizardStep::StorageOptions,
            WizardStep::StorageOptions => self.step = WizardStep::AccountHost,
            WizardStep::AccountHost => match self.answers.validate() {
                Ok(()) => self.step = WizardStep::Review,
                Err(e) => self.status_error = Some(e.to_string()),
            },
            WizardStep::Review => {
                self.step = WizardStep::Installing;
                self.start_install_requested = true;
            }
            WizardStep::Installing | WizardStep::Done => {}
        }
    }
}

fn handle_text_edit(answers: &mut InstallAnswers, field: TextField, key: KeyEvent) -> bool {
    let target: &mut String = match field {
        TextField::Locale => &mut answers.locale,
        TextField::Keymap => &mut answers.keymap,
        TextField::Timezone => &mut answers.timezone,
        TextField::LuksPassphrase => answers.luks_passphrase.get_or_insert_with(String::new),
        TextField::Tpm2Pin => answers.tpm2_pin.get_or_insert_with(String::new),
        TextField::Hostname => &mut answers.hostname,
        TextField::Username => &mut answers.username,
        TextField::Password => &mut answers.password,
    };
    match key.code {
        KeyCode::Char(c)
            if !(c == ' ' && matches!(field, TextField::LuksPassphrase | TextField::Tpm2Pin)) =>
        {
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
            Constraint::Min(10),
            Constraint::Length(3),
        ])
        .split(f.area());

    let mode_tag = if state.dry_run { " [DRY-RUN]" } else { "" };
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
        WizardStep::LocaleKeymap => render_locale(f, chunks[1], state),
        WizardStep::DiskSelect => render_disks(f, chunks[1], state),
        WizardStep::StorageOptions => render_storage(f, chunks[1], state),
        WizardStep::AccountHost => render_account(f, chunks[1], state),
        WizardStep::Review => render_review(f, chunks[1], state),
        WizardStep::Installing | WizardStep::Done => render_progress(f, chunks[1], state),
    }

    let footer_text = if let Some(err) = &state.status_error {
        Line::from(Span::styled(
            format!("Error: {err}"),
            Style::default().fg(Color::Red),
        ))
    } else {
        Line::from(
            "Keys: Up/Down or Tab = select field  •  Space = toggle  •  Left = back  •  Enter/Right = next  •  Esc = quit",
        )
    };
    let footer = Paragraph::new(footer_text).block(Block::default().borders(Borders::ALL));
    f.render_widget(footer, chunks[2]);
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

fn render_locale(f: &mut Frame<'_>, area: ratatui::layout::Rect, state: &WizardState) {
    let lines = vec![
        field_line(
            "Locale",
            &state.answers.locale,
            state.active_field_idx == 0,
            false,
        ),
        field_line(
            "Keymap",
            &state.answers.keymap,
            state.active_field_idx == 1,
            false,
        ),
        field_line(
            "Timezone",
            &state.answers.timezone,
            state.active_field_idx == 2,
            false,
        ),
    ];
    let p = Paragraph::new(lines).block(
        Block::default()
            .title("Step 1/5: Language, Keymap & Timezone")
            .borders(Borders::ALL),
    );
    f.render_widget(p, area);
}

fn render_disks(f: &mut Frame<'_>, area: ratatui::layout::Rect, state: &WizardState) {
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
            .title("Step 2/5: Target Disk (Whole Disk GPT)")
            .borders(Borders::ALL),
    );
    f.render_widget(list, area);
}

fn render_storage(f: &mut Frame<'_>, area: ratatui::layout::Rect, state: &WizardState) {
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
            .title("Step 3/5: Btrfs, LUKS2, TPM2+PIN & Secure Boot")
            .borders(Borders::ALL),
    );
    f.render_widget(p, area);
}

fn render_account(f: &mut Frame<'_>, area: ratatui::layout::Rect, state: &WizardState) {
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
            .title("Step 4/5: User & Hostname")
            .borders(Borders::ALL),
    );
    f.render_widget(p, area);
}

fn render_review(f: &mut Frame<'_>, area: ratatui::layout::Rect, state: &WizardState) {
    let plan = build_install_plan(&state.answers);
    let subvols: Vec<String> = plan.subvolumes.iter().map(|s| s.name.clone()).collect();
    let lines = vec![
        Line::from(format!(
            "Disk: {} (ESP={} Root={})",
            state.answers.disk.display(),
            plan.esp_partition.display(),
            plan.root_partition.display()
        )),
        Line::from(format!("Encryption (LUKS2): {}", plan.encrypt_luks)),
        Line::from(format!("Btrfs Subvolumes: {}", subvols.join(", "))),
        Line::from(format!(
            "Hibernation @swap: {} ({} MiB)",
            plan.enable_hibernation, plan.swap_size_mib
        )),
        Line::from(format!(
            "Snapper configs: root{}",
            if plan.enable_home_snapshots {
                " + home"
            } else {
                ""
            }
        )),
        Line::from("Bootloader: Limine UEFI (/boot/EFI/limine)"),
        Line::from(format!(
            "User: {}@{}  Locale: {}  TZ: {}",
            state.answers.username,
            state.answers.hostname,
            state.answers.locale,
            state.answers.timezone
        )),
        Line::from(""),
        Line::from(Span::styled(
            "Press ENTER to wipe target disk and start installation.",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )),
    ];
    let p = Paragraph::new(lines).wrap(Wrap { trim: true }).block(
        Block::default()
            .title("Step 5/5: Review & Confirm")
            .borders(Borders::ALL),
    );
    f.render_widget(p, area);
}

fn render_progress(f: &mut Frame<'_>, area: ratatui::layout::Rect, state: &WizardState) {
    let title = if state.step == WizardStep::Done {
        "Installation Complete (press Enter or q to exit)"
    } else {
        "Installing Conchy OS..."
    };
    let tail_start = state.logs.len().saturating_sub(18);
    let lines: Vec<Line<'_>> = state.logs[tail_start..]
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
        let mut st = WizardState::new(disks, true, None);
        st.answers.password = "pw".into();
        let backend = TestBackend::new(90, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        for _ in 0..5 {
            terminal.draw(|f| render(f, &st)).unwrap();
            st.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        }
        assert_eq!(st.step, WizardStep::Installing);
        assert!(st.start_install_requested);
    }
}
