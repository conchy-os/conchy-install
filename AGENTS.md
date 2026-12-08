# Agent Guide for conchy-install

`conchy-install` is the Rust installer for Conchy OS (`conchy-install-core` library + `conchy-install` `ratatui` TUI & unattended `--answers` CLI).

## Architecture
- `crates/core` (`conchy-install-core`): reusable installation planner, disk discovery, Btrfs subvolume (`@`, `@home`, `@snapshots`, `@var_log`, `@var_cache`, `@swap`) + LUKS2 + `btrfs filesystem mkswapfile` + Limine UEFI + `snapper` + `conchy-system apply` executor.
- `crates/tui` (`conchy-install`): `ratatui` terminal wizard and `--answers <file>` unattended mode for CI / automated VM installs.

## Rules
- All code, comments, documentation, and commit messages in this repository are in **English**.
- Installation logs go to `/var/log/conchy-install.log` (configurable via `--log`) and are copied into `/mnt/var/log/conchy-install.log`.
- Validate formatting, clippy, and tests before committing:
  `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
