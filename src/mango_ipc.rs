use std::path::Path;
use std::process::Command;

use serde::Deserialize;

#[derive(Clone)]
#[cfg_attr(not(feature = "picker"), allow(dead_code))]
pub struct Size {
    pub width: i32,
    pub height: i32,
}

#[derive(Clone)]
#[cfg_attr(not(feature = "picker"), allow(dead_code))]
pub struct MangoOutput {
    pub name: String,
    pub logical: Size,
}

#[derive(Clone)]
#[cfg_attr(not(feature = "picker"), allow(dead_code))]
pub struct MangoWindow {
    pub id: u64,
    pub foreign_toplevel_id: String,
    pub title: String,
    pub app_id: String,
    pub size: Size,
}

fn mmsg_command() -> Command {
    Command::new(mmsg_bin())
}

pub fn mmsg_bin() -> String {
    if let Ok(path) = std::env::var("MANGO_MMSG_BIN") {
        return path;
    }
    const CANDIDATES: &[&str] = &["/run/current-system/sw/bin/mmsg", "/usr/bin/mmsg"];
    for candidate in CANDIDATES {
        if Path::new(candidate).is_file() {
            return candidate.to_string();
        }
    }
    "mmsg".to_string()
}

fn run_mmsg(args: &[&str]) -> anyhow::Result<String> {
    let out = mmsg_command().args(args).output()?;
    if !out.status.success() {
        anyhow::bail!(
            "mmsg {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(String::from_utf8(out.stdout)?)
}

pub fn list_outputs() -> anyhow::Result<Vec<MangoOutput>> {
    let raw = run_mmsg(&["get", "all-monitors"])?;
    parse_outputs(&raw)
}

pub fn list_windows() -> anyhow::Result<Vec<MangoWindow>> {
    let raw = run_mmsg(&["get", "all-clients"])?;
    parse_windows(&raw)
}

pub fn focused_output_name() -> anyhow::Result<String> {
    let raw = run_mmsg(&["get", "cursorpos"])?;
    #[derive(Deserialize)]
    struct CursorPos {
        monitor: Option<String>,
    }
    let pos: CursorPos = serde_json::from_str(&raw)?;
    pos.monitor
        .filter(|name| !name.is_empty())
        .ok_or_else(|| anyhow::anyhow!("no focused monitor in cursorpos reply"))
}

fn parse_outputs(raw: &str) -> anyhow::Result<Vec<MangoOutput>> {
    #[derive(Deserialize)]
    struct Response {
        monitors: Option<Vec<MonitorRaw>>,
    }
    #[derive(Deserialize)]
    struct MonitorRaw {
        name: Option<String>,
        width: Option<i32>,
        height: Option<i32>,
        #[serde(default)]
        active: Option<bool>,
    }
    let response: Response = serde_json::from_str(raw)?;
    let mut monitors: Vec<(bool, MangoOutput)> = response
        .monitors
        .unwrap_or_default()
        .into_iter()
        .filter_map(|monitor| {
            let name = monitor.name.filter(|name| !name.is_empty())?;
            let width = monitor.width?;
            let height = monitor.height?;
            (width > 0 && height > 0).then_some((
                monitor.active == Some(true),
                MangoOutput {
                    name,
                    logical: Size { width, height },
                },
            ))
        })
        .collect();
    // mmsg marks only the focused monitor as active. Keep every connected
    // monitor, but list the focused one first.
    monitors.sort_by_key(|(active, _)| !*active);
    Ok(monitors.into_iter().map(|(_, output)| output).collect())
}

fn parse_windows(raw: &str) -> anyhow::Result<Vec<MangoWindow>> {
    #[derive(Deserialize)]
    struct Response {
        clients: Option<Vec<ClientRaw>>,
    }
    #[derive(Deserialize)]
    struct ClientRaw {
        id: Option<u64>,
        foreign_toplevel_id: Option<String>,
        title: Option<String>,
        appid: Option<String>,
        width: Option<i32>,
        height: Option<i32>,
    }
    let response: Response = serde_json::from_str(raw)?;
    Ok(response
        .clients
        .unwrap_or_default()
        .into_iter()
        .filter_map(|client| {
            let id = client.id?;
            let foreign_toplevel_id = client
                .foreign_toplevel_id
                .filter(|identifier| !identifier.is_empty())?;
            let width = client.width.unwrap_or(0);
            let height = client.height.unwrap_or(0);
            Some(MangoWindow {
                id,
                foreign_toplevel_id,
                title: client.title.unwrap_or_default(),
                app_id: client.appid.unwrap_or_default(),
                size: Size { width, height },
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_connected_monitors_and_prefers_focused() {
        let raw = r#"{"monitors":[
            {"name":"HDMI-A-1","width":1920,"height":1080,"active":false},
            {"name":"DP-1","width":2560,"height":1440,"active":true},
            {"name":"","width":1920,"height":1080,"active":true},
            {"name":"BAD","width":0,"height":1080,"active":true}
        ]}"#;
        let outputs = parse_outputs(raw).unwrap();
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0].name, "DP-1");
        assert_eq!(outputs[0].logical.width, 2560);
        assert_eq!(outputs[1].name, "HDMI-A-1");
        assert_eq!(outputs[1].logical.height, 1080);
    }

    #[test]
    fn parses_mango_clients_with_toplevel_identifiers() {
        let raw = r#"{"clients":[
            {"id":9,"foreign_toplevel_id":"abc123","title":"Terminal","appid":"Alacritty","width":900,"height":700},
            {"id":10,"title":"No identifier","appid":"x","width":10,"height":10}
        ]}"#;
        let windows = parse_windows(raw).unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].id, 9);
        assert_eq!(windows[0].foreign_toplevel_id, "abc123");
        assert_eq!(windows[0].app_id, "Alacritty");
        assert_eq!(windows[0].size.width, 900);
    }
}
