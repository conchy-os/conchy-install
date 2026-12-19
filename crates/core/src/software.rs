use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

pub const FLATHUB_REPO_URL: &str = "https://dl.flathub.org/repo/flathub.flatpakrepo";
pub const ONLYOFFICE_FLATPAK_ID: &str = "org.onlyoffice.desktopeditors";
pub const ONLYOFFICE_HIDPI_OVERRIDE_ARGS: &[&str] = &[
    "override",
    "--system",
    "--env=QT_QPA_PLATFORM=xcb",
    "--env=QT_AUTO_SCREEN_SCALE_FACTOR=1",
    "--env=QT_SCALE_FACTOR_ROUNDING_POLICY=PassThrough",
    ONLYOFFICE_FLATPAK_ID,
];
pub const ZCODE_DEB_URL: &str =
    "https://cdn-zcode.z.ai/zcode/electron/releases/4.2.1/linux-x64/ZCode-4.2.1-linux-x64.deb";

pub const FINISH_APPS_REL_PATH: &str = "usr/local/bin/conchy-finish-apps";
pub const FINISH_APPS_PROFILE_HINT_REL_PATH: &str = "etc/profile.d/conchy-finish-apps-hint.sh";
pub const FINISH_APPS_FISH_HINT_REL_PATH: &str = "etc/fish/conf.d/conchy-finish-apps-hint.fish";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SoftwareCategory {
    Office,
    StreamingRecording,
    SocialGaming,
    DevelopmentTools,
    AiAgentsCoding,
}

impl SoftwareCategory {
    pub fn title(self) -> &'static str {
        match self {
            Self::Office => "Office",
            Self::StreamingRecording => "Streaming & Recording",
            Self::SocialGaming => "Social & Gaming",
            Self::DevelopmentTools => "Development & Tools",
            Self::AiAgentsCoding => "AI Agents & Coding Tools",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SoftwareInstallMethod {
    Xbps {
        packages: Vec<String>,
    },
    Flatpak {
        app_id: String,
        system_override_args: Vec<String>,
    },
    OnlineScript {
        binary_name: String,
        command: String,
    },
    ZCodeDeb {
        url: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionalSoftwareOption {
    pub id: String,
    pub category: SoftwareCategory,
    pub label: String,
    pub source_tag: String,
    pub method: SoftwareInstallMethod,
    pub enabled: bool,
}

impl OptionalSoftwareOption {
    pub fn display_label(&self) -> String {
        format!("{} {}", self.label, self.source_tag)
    }
}

/// Returns the default categorized catalog of optional software (all unchecked by default).
pub fn optional_software_catalog() -> Vec<OptionalSoftwareOption> {
    vec![
        // Office
        OptionalSoftwareOption {
            id: "libreoffice".into(),
            category: SoftwareCategory::Office,
            label: "LibreOffice Suite".into(),
            source_tag: "[XBPS]".into(),
            method: SoftwareInstallMethod::Xbps {
                packages: vec!["libreoffice".into()],
            },
            enabled: false,
        },
        OptionalSoftwareOption {
            id: "onlyoffice".into(),
            category: SoftwareCategory::Office,
            label: "OnlyOffice Desktop Editors".into(),
            source_tag: "[Flatpak + HiDPI fix]".into(),
            method: SoftwareInstallMethod::Flatpak {
                app_id: ONLYOFFICE_FLATPAK_ID.into(),
                system_override_args: ONLYOFFICE_HIDPI_OVERRIDE_ARGS
                    .iter()
                    .map(|s| (*s).into())
                    .collect(),
            },
            enabled: false,
        },
        // Streaming & Recording
        OptionalSoftwareOption {
            id: "obs".into(),
            category: SoftwareCategory::StreamingRecording,
            label: "OBS Studio".into(),
            source_tag: "[XBPS]".into(),
            method: SoftwareInstallMethod::Xbps {
                packages: vec!["obs".into()],
            },
            enabled: false,
        },
        // Social & Gaming
        OptionalSoftwareOption {
            id: "steam".into(),
            category: SoftwareCategory::SocialGaming,
            label: "Steam & Gaming Stack (conchy-gaming)".into(),
            source_tag: "[XBPS]".into(),
            method: SoftwareInstallMethod::Xbps {
                packages: vec!["conchy-gaming".into()],
            },
            enabled: false,
        },
        OptionalSoftwareOption {
            id: "telegram".into(),
            category: SoftwareCategory::SocialGaming,
            label: "Telegram Desktop".into(),
            source_tag: "[XBPS]".into(),
            method: SoftwareInstallMethod::Xbps {
                packages: vec!["telegram-desktop".into()],
            },
            enabled: false,
        },
        OptionalSoftwareOption {
            id: "discord".into(),
            category: SoftwareCategory::SocialGaming,
            label: "Discord".into(),
            source_tag: "[Flatpak]".into(),
            method: SoftwareInstallMethod::Flatpak {
                app_id: "com.discordapp.Discord".into(),
                system_override_args: Vec::new(),
            },
            enabled: false,
        },
        // Development & Tools
        OptionalSoftwareOption {
            id: "zed".into(),
            category: SoftwareCategory::DevelopmentTools,
            label: "Zed Editor (Native)".into(),
            source_tag: "[XBPS]".into(),
            method: SoftwareInstallMethod::Xbps {
                packages: vec!["zed".into()],
            },
            enabled: false,
        },
        OptionalSoftwareOption {
            id: "drawio".into(),
            category: SoftwareCategory::DevelopmentTools,
            label: "draw.io Diagrams".into(),
            source_tag: "[Flatpak]".into(),
            method: SoftwareInstallMethod::Flatpak {
                app_id: "com.jgraph.drawio.desktop".into(),
                system_override_args: Vec::new(),
            },
            enabled: false,
        },
        OptionalSoftwareOption {
            id: "unityhub".into(),
            category: SoftwareCategory::DevelopmentTools,
            label: "Unity Hub".into(),
            source_tag: "[Flatpak]".into(),
            method: SoftwareInstallMethod::Flatpak {
                app_id: "com.unity.UnityHub".into(),
                system_override_args: Vec::new(),
            },
            enabled: false,
        },
        // AI Agents & Coding Tools
        OptionalSoftwareOption {
            id: "claude-code".into(),
            category: SoftwareCategory::AiAgentsCoding,
            label: "Claude Code CLI (claude)".into(),
            source_tag: "[Online]".into(),
            method: SoftwareInstallMethod::OnlineScript {
                binary_name: "claude".into(),
                command: "curl -fsSL https://claude.ai/install.sh | bash".into(),
            },
            enabled: false,
        },
        OptionalSoftwareOption {
            id: "codex".into(),
            category: SoftwareCategory::AiAgentsCoding,
            label: "OpenAI Codex CLI (codex)".into(),
            source_tag: "[Online]".into(),
            method: SoftwareInstallMethod::OnlineScript {
                binary_name: "codex".into(),
                command: "curl -fsSL https://chatgpt.com/codex/install.sh | sh".into(),
            },
            enabled: false,
        },
        OptionalSoftwareOption {
            id: "opencode".into(),
            category: SoftwareCategory::AiAgentsCoding,
            label: "OpenCode CLI (opencode)".into(),
            source_tag: "[Online]".into(),
            method: SoftwareInstallMethod::OnlineScript {
                binary_name: "opencode".into(),
                command: "curl -fsSL https://opencode.ai/v2/install | bash".into(),
            },
            enabled: false,
        },
        OptionalSoftwareOption {
            id: "antigravity-cli".into(),
            category: SoftwareCategory::AiAgentsCoding,
            label: "Antigravity CLI (agy)".into(),
            source_tag: "[Online]".into(),
            method: SoftwareInstallMethod::OnlineScript {
                binary_name: "agy".into(),
                command: "curl -fsSL https://antigravity.google/cli/install.sh | bash".into(),
            },
            enabled: false,
        },
        OptionalSoftwareOption {
            id: "zcode".into(),
            category: SoftwareCategory::AiAgentsCoding,
            label: "ZCode AI Editor (zcode)".into(),
            source_tag: "[Online]".into(),
            method: SoftwareInstallMethod::ZCodeDeb {
                url: ZCODE_DEB_URL.into(),
            },
            enabled: false,
        },
    ]
}

/// Looks up an optional software item in the catalog by ID.
pub fn find_optional_software(id: &str) -> Option<OptionalSoftwareOption> {
    optional_software_catalog()
        .into_iter()
        .find(|opt| opt.id == id)
}

/// Collects enabled optional software IDs in catalog order.
pub fn collect_selected_optional_software_ids(options: &[OptionalSoftwareOption]) -> Vec<String> {
    let mut out = Vec::new();
    for opt in options.iter().filter(|o| o.enabled) {
        if !out.contains(&opt.id) {
            out.push(opt.id.clone());
        }
    }
    out
}

/// Resolves a list of optional software IDs into deduplicated catalog entries.
pub fn resolve_optional_software(ids: &[String]) -> Vec<OptionalSoftwareOption> {
    let catalog = optional_software_catalog();
    let mut resolved = Vec::new();
    for id in ids {
        if let Some(opt) = catalog.iter().find(|c| &c.id == id)
            && !resolved
                .iter()
                .any(|existing: &OptionalSoftwareOption| existing.id == opt.id)
        {
            resolved.push(opt.clone());
        }
    }
    resolved
}

/// Formats the OnlyOffice system Flatpak HiDPI override command.
pub fn onlyoffice_hidpi_override_command() -> String {
    format!("flatpak {}", ONLYOFFICE_HIDPI_OVERRIDE_ARGS.join(" "))
}

/// Returns a self-contained POSIX/bash script that downloads and extracts the ZCode `.deb`
/// into `$HOME/.local/share/zcode`, links `$HOME/.local/bin/zcode`, and writes a `.desktop` entry
/// with zero Debian/dpkg dependency.
pub fn render_zcode_install_script(url: &str) -> String {
    format!(
        r#"set -euo pipefail
url="{url}"
install_dir="$HOME/.local/share/zcode"
bin_dir="$HOME/.local/bin"
apps_dir="$HOME/.local/share/applications"
icons_dir="$HOME/.local/share/icons"
tmp_dir="$(mktemp -d)"

cleanup() {{
    rm -rf "$tmp_dir"
}}
trap cleanup EXIT

curl -fsSL --retry 2 -o "$tmp_dir/zcode.deb" "$url"
if [ ! -s "$tmp_dir/zcode.deb" ] || ! head -c 8 "$tmp_dir/zcode.deb" | grep -q '^!<arch>'; then
    echo "zcode: downloaded file is not a valid Debian .deb archive" >&2
    exit 1
fi

mkdir -p "$tmp_dir/deb" "$tmp_dir/root"
if command -v bsdtar >/dev/null 2>&1; then
    bsdtar -xf "$tmp_dir/zcode.deb" -C "$tmp_dir/deb"
elif command -v ar >/dev/null 2>&1; then
    (cd "$tmp_dir/deb" && ar x "$tmp_dir/zcode.deb")
else
    echo "zcode: neither bsdtar nor ar is available to extract .deb" >&2
    exit 1
fi

data_tar="$(find "$tmp_dir/deb" -maxdepth 1 -name 'data.tar*' -print -quit)"
if [ -z "$data_tar" ]; then
    echo "zcode: data.tar.* not found inside .deb archive" >&2
    exit 1
fi

if command -v bsdtar >/dev/null 2>&1; then
    bsdtar -xf "$data_tar" -C "$tmp_dir/root"
else
    tar -xf "$data_tar" -C "$tmp_dir/root"
fi

src_app=""
if [ -d "$tmp_dir/root/opt" ]; then
    src_app="$(find "$tmp_dir/root/opt" -mindepth 1 -maxdepth 1 -type d -print -quit)"
fi
if [ -z "$src_app" ] && [ -d "$tmp_dir/root/usr/lib" ]; then
    src_app="$(find "$tmp_dir/root/usr/lib" -mindepth 1 -maxdepth 1 -type d -print -quit)"
fi
if [ -z "$src_app" ]; then
    echo "zcode: could not locate extracted application payload" >&2
    exit 1
fi

rm -rf "$install_dir"
mkdir -p "$install_dir" "$bin_dir" "$apps_dir"
cp -a "$src_app"/. "$install_dir"/

zcode_bin=""
for candidate in "$install_dir/zcode" "$install_dir/ZCode" "$install_dir/bin/zcode"; do
    if [ -f "$candidate" ]; then
        zcode_bin="$candidate"
        break
    fi
done
if [ -z "$zcode_bin" ]; then
    zcode_bin="$(find "$install_dir" -maxdepth 2 -type f -iname '*zcode*' -perm -u+x -print -quit)"
fi
if [ -z "$zcode_bin" ]; then
    echo "zcode: could not locate zcode executable in $install_dir" >&2
    exit 1
fi

chmod +x "$zcode_bin"
ln -sf "$zcode_bin" "$bin_dir/zcode"

if [ -d "$tmp_dir/root/usr/share/icons" ]; then
    mkdir -p "$icons_dir"
    cp -a "$tmp_dir/root/usr/share/icons"/. "$icons_dir"/ || true
fi

icon_name="zcode"
extracted_desktop="$(find "$tmp_dir/root/usr/share/applications" -maxdepth 1 -name '*.desktop' -print -quit 2>/dev/null || true)"
if [ -n "$extracted_desktop" ]; then
    parsed_icon="$(grep -m1 '^Icon=' "$extracted_desktop" | cut -d= -f2- || true)"
    if [ -n "$parsed_icon" ]; then
        icon_name="$parsed_icon"
    fi
fi

cat > "$apps_dir/zcode.desktop" <<DESKTOP
[Desktop Entry]
Name=ZCode
Comment=ZCode AI Editor
Exec=$bin_dir/zcode %U
Icon=$icon_name
Terminal=false
Type=Application
Categories=Development;IDE;
StartupNotify=true
DESKTOP
"#
    )
}

#[derive(Debug, Clone)]
pub struct FinishAppsConfig<'a> {
    pub username: &'a str,
    pub configure_flathub: bool,
    pub pending_items: &'a [OptionalSoftwareOption],
    pub onlyoffice_selected: bool,
}

/// Renders the idempotent `/usr/local/bin/conchy-finish-apps` script for any pending optional
/// software items or deferred Flathub setup.
pub fn render_finish_apps_script(cfg: &FinishAppsConfig<'_>) -> String {
    let mut s = format!(
        r#"#!/usr/bin/env bash
# Generated by conchy-install to finish installing selected optional software.
set -uo pipefail

TARGET_USER="{username}"
TARGET_HOME="/home/{username}"
USER_EXTRA_PATH="$TARGET_HOME/.local/bin:$TARGET_HOME/.opencode/bin:$TARGET_HOME/.antigravity/bin"
FAILED=0
FAILED_ITEMS=()

run_root() {{
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    else
        sudo "$@"
    fi
}}

run_as_user() {{
    local cmd="$1"
    if [ "$(id -u)" -eq 0 ]; then
        local script_tmp
        script_tmp="$(mktemp /tmp/conchy-app-XXXXXX.sh)" || return 1
        printf '#!/usr/bin/env bash\nexport HOME=%q USER=%q LOGNAME=%q PATH=%q\n%s\n' \
            "$TARGET_HOME" "$TARGET_USER" "$TARGET_USER" "$USER_EXTRA_PATH:$PATH" "$cmd" \
            > "$script_tmp"
        chmod 0644 "$script_tmp"
        su -s /bin/bash "$TARGET_USER" -c "bash '$script_tmp'"
        local rc=$?
        rm -f "$script_tmp"
        return "$rc"
    else
        HOME="$TARGET_HOME" PATH="$USER_EXTRA_PATH:$PATH" bash -c "$cmd"
    fi
}}

"#,
        username = cfg.username
    );

    let has_pending_flatpak = cfg
        .pending_items
        .iter()
        .any(|item| matches!(item.method, SoftwareInstallMethod::Flatpak { .. }));

    if cfg.configure_flathub || has_pending_flatpak {
        s.push_str(&format!(
            r#"if command -v flatpak >/dev/null 2>&1; then
    echo "==> Ensuring Flathub remote is configured..."
    if ! run_root flatpak remote-add --if-not-exists flathub {FLATHUB_REPO_URL}; then
        echo "WARNING: Failed to configure Flathub remote." >&2
        FAILED=1
        FAILED_ITEMS+=("flathub")
    fi
else
    echo "WARNING: flatpak binary not found; skipping Flathub remote setup." >&2
fi

"#
        ));
    }

    let mut onlyoffice_handled = false;

    for item in cfg.pending_items {
        if item.id == "onlyoffice" {
            onlyoffice_handled = true;
        }
        match &item.method {
            SoftwareInstallMethod::Xbps { packages } => {
                let pkg_list = packages.join(" ");
                let check_expr = packages
                    .iter()
                    .map(|p| format!("xbps-query {p} >/dev/null 2>&1"))
                    .collect::<Vec<_>>()
                    .join(" && ");
                s.push_str(&format!(
                    r#"echo "==> [{id}] {label}..."
if {check_expr}; then
    echo "    Already installed."
else
    if ! run_root xbps-install -Sy {pkg_list}; then
        echo "WARNING: Failed to install {id} ({pkg_list})." >&2
        FAILED=1
        FAILED_ITEMS+=("{id}")
    fi
fi

"#,
                    id = item.id,
                    label = item.display_label(),
                ));
            }
            SoftwareInstallMethod::Flatpak {
                app_id,
                system_override_args,
            } => {
                let override_section = if system_override_args.is_empty() {
                    String::new()
                } else {
                    let args_str = system_override_args.join(" ");
                    format!(
                        r#"
    if [ "$app_ok" -eq 1 ]; then
        echo "    Applying system Flatpak override for {app_id}..."
        if ! run_root flatpak {args_str}; then
            echo "WARNING: Failed to apply Flatpak override for {app_id}." >&2
            FAILED=1
            FAILED_ITEMS+=("{id}-override")
        fi
    fi"#,
                        id = item.id
                    )
                };
                s.push_str(&format!(
                    r#"echo "==> [{id}] {label}..."
if ! command -v flatpak >/dev/null 2>&1; then
    echo "WARNING: flatpak not installed; cannot install {app_id}." >&2
    FAILED=1
    FAILED_ITEMS+=("{id}")
else
    app_ok=1
    if flatpak info {app_id} >/dev/null 2>&1; then
        echo "    Already installed."
    else
        if ! run_root flatpak install -y --noninteractive flathub {app_id}; then
            echo "WARNING: Failed to install Flatpak {app_id}." >&2
            FAILED=1
            FAILED_ITEMS+=("{id}")
            app_ok=0
        fi
    fi{override_section}
fi

"#,
                    id = item.id,
                    label = item.display_label(),
                ));
            }
            SoftwareInstallMethod::OnlineScript {
                binary_name,
                command,
            } => {
                let escaped_cmd = command.replace('\'', "'\\''");
                s.push_str(&format!(
                    r#"echo "==> [{id}] {label}..."
if run_as_user 'command -v {binary_name} >/dev/null 2>&1'; then
    echo "    Already installed ({binary_name})."
else
    if ! run_as_user '{escaped_cmd}'; then
        echo "WARNING: Failed to install {id}." >&2
        FAILED=1
        FAILED_ITEMS+=("{id}")
    fi
fi

"#,
                    id = item.id,
                    label = item.display_label(),
                ));
            }
            SoftwareInstallMethod::ZCodeDeb { url } => {
                let script = render_zcode_install_script(url);
                s.push_str(&format!(
                    r#"echo "==> [{id}] {label}..."
if [ -x "$TARGET_HOME/.local/bin/zcode" ]; then
    echo "    Already installed ($TARGET_HOME/.local/bin/zcode)."
else
    zcode_script="$(cat <<'CONCHY_ZCODE_EOF'
{script}
CONCHY_ZCODE_EOF
)"
    if ! run_as_user "$zcode_script"; then
        echo "WARNING: Failed to install ZCode." >&2
        FAILED=1
        FAILED_ITEMS+=("zcode")
    fi
fi

"#,
                    id = item.id,
                    label = item.display_label(),
                ));
            }
        }
    }

    if cfg.onlyoffice_selected && !onlyoffice_handled {
        let override_cmd = onlyoffice_hidpi_override_command();
        s.push_str(&format!(
            r#"if command -v flatpak >/dev/null 2>&1; then
    echo "==> Ensuring OnlyOffice HiDPI Flatpak override..."
    if ! run_root {override_cmd}; then
        echo "WARNING: Failed to apply OnlyOffice HiDPI override." >&2
        FAILED=1
        FAILED_ITEMS+=("onlyoffice-override")
    fi
fi

"#
        ));
    }

    s.push_str(&format!(
        r#"if [ "$FAILED" -eq 0 ]; then
    echo ""
    echo "Conchy OS optional software setup completed cleanly!"
    run_root rm -f /{FINISH_APPS_PROFILE_HINT_REL_PATH} /{FINISH_APPS_FISH_HINT_REL_PATH}
    exit 0
else
    echo ""
    echo "Some items could not be installed yet: ${{FAILED_ITEMS[*]}}" >&2
    echo "Check your network connection (or enable VPNx with ';vpnx' for geo-blocked AI tools) and re-run: conchy-finish-apps" >&2
    exit 1
fi
"#
    ));

    s
}

/// Renders the POSIX `/etc/profile.d/conchy-finish-apps-hint.sh` login reminder.
pub fn render_finish_apps_profile_hint() -> String {
    "# Created by conchy-install for pending optional software installation.\n\
     if [ -t 1 ] && [ -x /usr/local/bin/conchy-finish-apps ]; then\n\
         printf '\\n[Conchy OS] Pending optional software setup is available.\\n'\n\
         printf '  Connect to the internet (or enable VPNx with ;vpnx for geo-blocked AI tools) and run:\\n'\n\
         printf '    conchy-finish-apps\\n\\n'\n\
     fi\n"
    .to_string()
}

/// Renders the Fish `/etc/fish/conf.d/conchy-finish-apps-hint.fish` login reminder.
pub fn render_finish_apps_fish_hint() -> String {
    "# Created by conchy-install for pending optional software installation.\n\
     if status is-interactive; and test -x /usr/local/bin/conchy-finish-apps\n\
         printf '\\n[Conchy OS] Pending optional software setup is available.\\n'\n\
         printf '  Connect to the internet (or enable VPNx with ;vpnx for geo-blocked AI tools) and run:\\n'\n\
         printf '    conchy-finish-apps\\n\\n'\n\
     end\n"
    .to_string()
}

/// Writes `/usr/local/bin/conchy-finish-apps` (0755) and login hint scripts into `root_mount`.
pub fn write_finish_apps_artifacts(root_mount: &Path, cfg: &FinishAppsConfig<'_>) -> Result<()> {
    let bin_path = root_mount.join(FINISH_APPS_REL_PATH);
    if let Some(parent) = bin_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&bin_path, render_finish_apps_script(cfg))?;
    fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755))?;

    let profile_hint = root_mount.join(FINISH_APPS_PROFILE_HINT_REL_PATH);
    if let Some(parent) = profile_hint.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&profile_hint, render_finish_apps_profile_hint())?;
    fs::set_permissions(&profile_hint, fs::Permissions::from_mode(0o644))?;

    let fish_hint = root_mount.join(FINISH_APPS_FISH_HINT_REL_PATH);
    if let Some(parent) = fish_hint.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&fish_hint, render_finish_apps_fish_hint())?;
    fs::set_permissions(&fish_hint, fs::Permissions::from_mode(0o644))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn catalog_contains_all_expected_categories_and_defaults_unchecked() {
        let catalog = optional_software_catalog();
        assert_eq!(catalog.len(), 14);
        assert!(catalog.iter().all(|o| !o.enabled));

        let ids: Vec<&str> = catalog.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "libreoffice",
                "onlyoffice",
                "obs",
                "steam",
                "telegram",
                "discord",
                "zed",
                "drawio",
                "unityhub",
                "claude-code",
                "codex",
                "opencode",
                "antigravity-cli",
                "zcode",
            ]
        );

        assert_eq!(
            find_optional_software("steam").unwrap().method,
            SoftwareInstallMethod::Xbps {
                packages: vec!["conchy-gaming".into()]
            }
        );
        assert_eq!(
            find_optional_software("telegram").unwrap().method,
            SoftwareInstallMethod::Xbps {
                packages: vec!["telegram-desktop".into()]
            }
        );
        assert_eq!(
            find_optional_software("discord").unwrap().method,
            SoftwareInstallMethod::Flatpak {
                app_id: "com.discordapp.Discord".into(),
                system_override_args: Vec::new()
            }
        );
        assert_eq!(
            find_optional_software("drawio").unwrap().method,
            SoftwareInstallMethod::Flatpak {
                app_id: "com.jgraph.drawio.desktop".into(),
                system_override_args: Vec::new()
            }
        );
        assert_eq!(
            find_optional_software("unityhub").unwrap().method,
            SoftwareInstallMethod::Flatpak {
                app_id: "com.unity.UnityHub".into(),
                system_override_args: Vec::new()
            }
        );
    }

    #[test]
    fn onlyoffice_hidpi_override_command_matches_exact_flags() {
        assert_eq!(
            onlyoffice_hidpi_override_command(),
            "flatpak override --system --env=QT_QPA_PLATFORM=xcb --env=QT_AUTO_SCREEN_SCALE_FACTOR=1 --env=QT_SCALE_FACTOR_ROUNDING_POLICY=PassThrough org.onlyoffice.desktopeditors"
        );
    }

    #[test]
    fn finish_apps_script_covers_xbps_flatpak_onlyoffice_ai_and_zcode() {
        let pending = resolve_optional_software(&[
            "libreoffice".into(),
            "onlyoffice".into(),
            "steam".into(),
            "discord".into(),
            "claude-code".into(),
            "codex".into(),
            "opencode".into(),
            "antigravity-cli".into(),
            "zcode".into(),
        ]);
        let script = render_finish_apps_script(&FinishAppsConfig {
            username: "alice",
            configure_flathub: true,
            pending_items: &pending,
            onlyoffice_selected: true,
        });

        assert!(script.starts_with("#!/usr/bin/env bash"));
        assert!(script.contains("TARGET_USER=\"alice\""));
        assert!(script.contains("TARGET_HOME=\"/home/alice\""));
        assert!(script.contains(
            "flatpak remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo"
        ));
        assert!(script.contains("xbps-install -Sy libreoffice"));
        assert!(script.contains("xbps-install -Sy conchy-gaming"));
        assert!(
            script.contains(
                "flatpak install -y --noninteractive flathub org.onlyoffice.desktopeditors"
            )
        );
        assert!(script.contains(
            "flatpak override --system --env=QT_QPA_PLATFORM=xcb --env=QT_AUTO_SCREEN_SCALE_FACTOR=1 --env=QT_SCALE_FACTOR_ROUNDING_POLICY=PassThrough org.onlyoffice.desktopeditors"
        ));
        assert!(
            script.contains("flatpak install -y --noninteractive flathub com.discordapp.Discord")
        );
        assert!(script.contains("curl -fsSL https://claude.ai/install.sh | bash"));
        assert!(script.contains("curl -fsSL https://chatgpt.com/codex/install.sh | sh"));
        assert!(script.contains("curl -fsSL https://opencode.ai/v2/install | bash"));
        assert!(script.contains("curl -fsSL https://antigravity.google/cli/install.sh | bash"));
        assert!(script.contains(ZCODE_DEB_URL));
        assert!(script.contains("bsdtar"));
        assert!(script.contains("ar x"));
        assert!(script.contains("zcode.desktop"));
        assert!(script.contains("rm -f /etc/profile.d/conchy-finish-apps-hint.sh /etc/fish/conf.d/conchy-finish-apps-hint.fish"));
    }

    #[test]
    fn finish_apps_keeps_onlyoffice_hidpi_override_even_when_only_other_apps_pending() {
        let pending = resolve_optional_software(&["claude-code".into()]);
        let script = render_finish_apps_script(&FinishAppsConfig {
            username: "bob",
            configure_flathub: false,
            pending_items: &pending,
            onlyoffice_selected: true,
        });
        assert!(script.contains("Ensuring OnlyOffice HiDPI Flatpak override"));
        assert!(script.contains(&onlyoffice_hidpi_override_command()));
    }

    #[test]
    fn writes_executable_finish_apps_script_and_hints() {
        let tmp = tempdir().unwrap();
        let pending = resolve_optional_software(&["obs".into(), "zed".into()]);
        write_finish_apps_artifacts(
            tmp.path(),
            &FinishAppsConfig {
                username: "conchy",
                configure_flathub: true,
                pending_items: &pending,
                onlyoffice_selected: false,
            },
        )
        .unwrap();

        let bin = tmp.path().join(FINISH_APPS_REL_PATH);
        assert!(bin.is_file());
        let mode = fs::metadata(&bin).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);

        let profile_hint =
            fs::read_to_string(tmp.path().join(FINISH_APPS_PROFILE_HINT_REL_PATH)).unwrap();
        assert!(profile_hint.contains("conchy-finish-apps"));

        let fish_hint =
            fs::read_to_string(tmp.path().join(FINISH_APPS_FISH_HINT_REL_PATH)).unwrap();
        assert!(fish_hint.contains("conchy-finish-apps"));
    }

    #[test]
    fn generated_finish_apps_script_passes_bash_syntax_check() {
        let all = optional_software_catalog();
        let script = render_finish_apps_script(&FinishAppsConfig {
            username: "alice",
            configure_flathub: true,
            pending_items: &all,
            onlyoffice_selected: true,
        });
        let tmp = tempdir().unwrap();
        let script_path = tmp.path().join("conchy-finish-apps");
        fs::write(&script_path, &script).unwrap();

        let out = std::process::Command::new("bash")
            .args(["-n", &script_path.to_string_lossy()])
            .output()
            .expect("bash -n should execute");
        assert!(
            out.status.success(),
            "generated script failed bash -n: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn zcode_install_script_avoids_sigpipe_under_pipefail() {
        let script = render_zcode_install_script(ZCODE_DEB_URL);
        assert!(
            !script.contains("| head -n 1"),
            "find | head -n 1 triggers SIGPIPE/141 under set -euo pipefail"
        );
        assert!(script.contains(
            r#"find "$install_dir" -maxdepth 2 -type f -iname '*zcode*' -perm -u+x -print -quit"#
        ));

        // Verify the find -print -quit lookup succeeds under set -euo pipefail even when
        // hundreds of matching executables exist (where `| head -n 1` would die with SIGPIPE).
        let tmp = tempdir().unwrap();
        let install_dir = tmp.path().join("zcode-app");
        fs::create_dir_all(install_dir.join("sub")).unwrap();
        for i in 0..200 {
            let p = install_dir.join(format!("sub/zcode-helper-{i:03}"));
            fs::write(&p, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let out = std::process::Command::new("bash")
            .args([
                "-c",
                r#"set -euo pipefail; install_dir="$1"; zcode_bin="$(find "$install_dir" -maxdepth 2 -type f -iname '*zcode*' -perm -u+x -print -quit)"; [ -n "$zcode_bin" ]"#,
                "--",
                &install_dir.to_string_lossy(),
            ])
            .output()
            .expect("bash should execute");
        assert!(
            out.status.success(),
            "find -print -quit failed under pipefail: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
