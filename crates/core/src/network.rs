use std::process::Command;

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkStatus {
    pub online: bool,
    pub active_summary: String,
    pub nmcli_available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    pub in_use: bool,
    pub signal: u8,
    pub security: String,
    pub ssid: String,
}

/// Inspects active NetworkManager connectivity via `nmcli`.
pub fn check_network_status() -> NetworkStatus {
    let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "TYPE,STATE,CONNECTION", "device", "status"])
        .output()
    else {
        return NetworkStatus {
            online: false,
            active_summary: "nmcli unavailable (offline mode)".into(),
            nmcli_available: false,
        };
    };
    if !out.status.success() {
        return NetworkStatus {
            online: false,
            active_summary: "Offline".into(),
            nmcli_available: true,
        };
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let mut connected = Vec::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, ':');
        let dev_type = parts.next().unwrap_or("");
        let state = parts.next().unwrap_or("");
        let conn = parts.next().unwrap_or("");
        if state == "connected" && dev_type != "loopback" {
            connected.push(format!("{dev_type}: {conn}"));
        }
    }

    if connected.is_empty() {
        NetworkStatus {
            online: false,
            active_summary: "Offline (optional — full desktop image is bundled)".into(),
            nmcli_available: true,
        }
    } else {
        NetworkStatus {
            online: true,
            active_summary: format!("Connected ({})", connected.join(", ")),
            nmcli_available: true,
        }
    }
}

/// Scans nearby Wi-Fi networks using `nmcli`.
pub fn scan_wifi_networks() -> Result<Vec<WifiNetwork>> {
    let out = Command::new("nmcli")
        .args([
            "-t",
            "-f",
            "IN-USE,SIGNAL,SECURITY,SSID",
            "device",
            "wifi",
            "list",
            "--rescan",
            "auto",
        ])
        .output()
        .context("failed to run nmcli device wifi list")?;
    if !out.status.success() {
        bail!(
            "nmcli wifi scan failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(parse_wifi_list(&String::from_utf8_lossy(&out.stdout)))
}

pub fn parse_wifi_list(raw: &str) -> Vec<WifiNetwork> {
    let mut nets: Vec<WifiNetwork> = Vec::new();
    for line in raw.lines() {
        let mut parts = line.splitn(4, ':');
        let in_use = parts.next().unwrap_or("").trim() == "*";
        let signal = parts
            .next()
            .unwrap_or("0")
            .trim()
            .parse::<u8>()
            .unwrap_or(0);
        let security = parts.next().unwrap_or("").trim().to_string();
        let ssid = parts.next().unwrap_or("").trim().to_string();
        if ssid.is_empty() {
            continue;
        }
        if let Some(existing) = nets.iter_mut().find(|n| n.ssid == ssid) {
            if signal > existing.signal {
                existing.signal = signal;
            }
            existing.in_use |= in_use;
        } else {
            nets.push(WifiNetwork {
                in_use,
                signal,
                security: if security.is_empty() {
                    "open".into()
                } else {
                    security
                },
                ssid,
            });
        }
    }
    nets.sort_by(|a, b| b.in_use.cmp(&a.in_use).then(b.signal.cmp(&a.signal)));
    nets
}

/// Connects to a Wi-Fi SSID using `nmcli`.
pub fn connect_wifi(ssid: &str, password: &str) -> Result<()> {
    let mut cmd = Command::new("nmcli");
    cmd.args(["device", "wifi", "connect", ssid]);
    if !password.is_empty() {
        cmd.args(["password", password]);
    }
    let out = cmd.output().context("failed to execute nmcli connect")?;
    if !out.status.success() {
        bail!(
            "Wi-Fi connection failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_deduplicates_nmcli_wifi_list() {
        let raw = " :42:WPA2:HomeNet\n*:88:WPA2:Office5G\n :75:WPA2:HomeNet\n :60::GuestOpen\n :50:WPA2:\n";
        let parsed = parse_wifi_list(raw);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].ssid, "Office5G");
        assert!(parsed[0].in_use);
        assert_eq!(parsed[1].ssid, "HomeNet");
        assert_eq!(parsed[1].signal, 75);
        assert_eq!(parsed[2].ssid, "GuestOpen");
        assert_eq!(parsed[2].security, "open");
    }
}
