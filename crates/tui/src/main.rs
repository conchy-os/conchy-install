mod ui;

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use conchy_install_core::{
    InstallAnswers, InstallEvent, MediaVerifyState, check_network_status, connect_wifi,
    discover_live_media, execute_install, list_block_disks, list_block_partitions, probe_hardware,
    recommended_hardware_options, scan_wifi_networks, trigger_kexec_just_try, verify_live_media,
};
use crossterm::event::{self, Event};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::ui::{WizardState, WizardStep, render};

#[derive(Debug, Parser)]
#[command(
    name = "conchy-install",
    version,
    about = "Conchy OS installer (ratatui TUI & unattended --answers CLI)"
)]
struct Cli {
    /// Path to JSON answers file for unattended installation
    #[arg(long)]
    answers: Option<PathBuf>,
    /// Simulate installation plan without partitioning disks
    #[arg(long)]
    dry_run: bool,
    /// Print default answers JSON template to stdout and exit
    #[arg(long)]
    dump_default_answers: bool,
    /// Override installation log output file
    #[arg(long)]
    log: Option<PathBuf>,
}

enum WorkerMsg {
    Event(InstallEvent),
    Finished(Result<(), String>),
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    if cli.dump_default_answers {
        let defaults = InstallAnswers {
            password: "changeme".into(),
            ..InstallAnswers::default()
        };
        println!("{}", serde_json::to_string_pretty(&defaults)?);
        return Ok(());
    }

    if let Some(answers_path) = cli.answers {
        let mut answers = InstallAnswers::from_file(&answers_path)?;
        if let Some(log_path) = cli.log {
            answers.log_path = log_path;
        }
        execute_install(&answers, cli.dry_run, |msg| println!("==> {msg}"))?;
        return Ok(());
    }

    run_tui(cli.dry_run, cli.log)
}

fn run_tui(dry_run: bool, log_path: Option<PathBuf>) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run_tui_loop(&mut terminal, dry_run, log_path);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    res
}

fn run_tui_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    dry_run: bool,
    log_path: Option<PathBuf>,
) -> Result<()> {
    let disks = list_block_disks();
    let partitions = list_block_partitions();
    let probe = probe_hardware();
    let hw_options = recommended_hardware_options(&probe);
    let live_media = discover_live_media();
    let net_status = check_network_status();

    let mut state = WizardState::new(
        disks,
        partitions,
        hw_options,
        live_media.is_some(),
        net_status,
        dry_run,
        log_path,
    );

    // Spawn background media SHA-256 verification (also warms page cache while user navigates).
    let verify_rx: Option<Receiver<MediaVerifyState>> =
        if let Some(media) = live_media.filter(|m| m.sha256sums.is_some()) {
            state.media_verify = MediaVerifyState::Verifying;
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let verdict = verify_live_media(&media);
                let _ = tx.send(verdict);
            });
            Some(rx)
        } else {
            None
        };

    let mut install_rx: Option<Receiver<WorkerMsg>> = None;

    loop {
        if let Some(rx) = &verify_rx
            && let Ok(verdict) = rx.try_recv()
        {
            state.media_verify = verdict;
        }

        if let Some(rx) = &install_rx {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    WorkerMsg::Event(InstallEvent::Step(line)) => {
                        state.logs.push(line);
                    }
                    WorkerMsg::Event(InstallEvent::StreamProgress(sp)) => {
                        state.stream_progress = Some(sp);
                    }
                    WorkerMsg::Finished(Ok(())) => {
                        state
                            .logs
                            .push("Installation finished cleanly. Reboot when ready.".into());
                        state.step = WizardStep::Done;
                    }
                    WorkerMsg::Finished(Err(err)) => {
                        state.status_error = Some(err.clone());
                        state.logs.push(format!("FAILED: {err}"));
                        state.step = WizardStep::Done;
                    }
                }
            }
            if state.step == WizardStep::Done {
                install_rx = None;
            }
        }

        terminal.draw(|f| render(f, &state))?;

        if state.just_try_requested {
            state.just_try_requested = false;
            disable_raw_mode()?;
            execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
            terminal.show_cursor()?;
            match trigger_kexec_just_try() {
                Ok(()) => return Ok(()),
                Err(err) => {
                    enable_raw_mode()?;
                    execute!(terminal.backend_mut(), EnterAlternateScreen)?;
                    state.status_error = Some(format!(
                        "Just Try (kexec) failed — use GRUB menu 'Try Conchy OS Live': {err}"
                    ));
                }
            }
        }

        if state.wifi_scan_requested {
            state.wifi_scan_requested = false;
            match scan_wifi_networks() {
                Ok(nets) => {
                    state.wifi_networks = nets;
                    state.selected_wifi_idx = 0;
                    state.wifi_modal_open = true;
                    state.status_error = None;
                }
                Err(err) => {
                    state.status_error = Some(err.to_string());
                }
            }
        }

        if let Some((ssid, pass)) = state.wifi_connect_requested.take() {
            match connect_wifi(&ssid, &pass) {
                Ok(()) => {
                    state.network_status = check_network_status();
                    state.wifi_modal_open = false;
                    state.wifi_password.clear();
                    state.status_error = None;
                }
                Err(err) => {
                    state.status_error = Some(err.to_string());
                }
            }
        }

        if state.start_install_requested {
            state.start_install_requested = false;
            state.prepare_answers_for_install();
            let mut answers = state.answers.clone();
            // Skip duplicate verification if background thread already verified cleanly.
            if matches!(state.media_verify, MediaVerifyState::Verified { .. }) {
                answers.skip_media_verify = true;
            }
            let dry = state.dry_run;
            let (tx, rx) = mpsc::channel();
            install_rx = Some(rx);
            thread::spawn(move || {
                let res = conchy_install_core::execute_install_with_events(&answers, dry, |ev| {
                    let _ = tx.send(WorkerMsg::Event(ev));
                });
                let _ = tx.send(WorkerMsg::Finished(
                    res.map(|_| ()).map_err(|e| e.to_string()),
                ));
            });
            continue;
        }

        if event::poll(Duration::from_millis(100))?
            && let Event::Key(key) = event::read()?
            && state.handle_key(key)
        {
            break;
        }
    }
    Ok(())
}
