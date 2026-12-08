mod ui;

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use conchy_install_core::{InstallAnswers, execute_install, list_block_disks};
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
    let mut state = WizardState::new(disks, dry_run, log_path);

    loop {
        terminal.draw(|f| render(f, &state))?;

        if state.start_install_requested {
            state.start_install_requested = false;
            let answers = state.answers.clone();
            let mut logs = Vec::new();
            let result = execute_install(&answers, state.dry_run, |msg| {
                logs.push(msg.to_string());
            });
            state.logs.extend(logs);
            if let Err(err) = result {
                state.status_error = Some(err.to_string());
                state.logs.push(format!("FAILED: {err}"));
            } else {
                state
                    .logs
                    .push("Installation finished cleanly. Reboot when ready.".into());
            }
            state.step = WizardStep::Done;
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
