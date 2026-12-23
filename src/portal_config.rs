use std::path::PathBuf;

const SCREENCAST_KEY: &str = "org.freedesktop.impl.portal.ScreenCast";
pub const BACKEND_ID: &str = "mango";

fn config_home() -> PathBuf {
    if let Some(path) = std::env::var_os("XDG_CONFIG_HOME").filter(|p| !p.is_empty()) {
        return PathBuf::from(path);
    }
    let home = std::env::var_os("HOME").unwrap_or_else(|| "/root".into());
    PathBuf::from(home).join(".config")
}

/// Check whether the user explicitly routed ScreenCast to this backend.
///
/// This backend deliberately never writes portal configuration. Other desktop
/// sessions and other portal backends must keep their existing selection.
pub fn screencast_preference_configured() -> bool {
    let dir = config_home().join("xdg-desktop-portal");
    let candidates: Vec<PathBuf> = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|desktop| !desktop.is_empty())
        .map(|desktop| dir.join(format!("{}-portals.conf", desktop.to_ascii_lowercase())))
        .chain(std::iter::once(dir.join("portals.conf")))
        .collect();

    candidates.into_iter().any(|path| {
        std::fs::read_to_string(path)
            .map(|content| has_mango_screencast_preference(&content))
            .unwrap_or(false)
    })
}

fn has_mango_screencast_preference(content: &str) -> bool {
    content.lines().any(|line| {
        let Some((key, value)) = line.trim().split_once('=') else {
            return false;
        };
        key.trim() == SCREENCAST_KEY
            && value
                .split(';')
                .map(str::trim)
                .any(|backend| backend == BACKEND_ID)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_mango_in_preferred_screencast_list() {
        assert!(has_mango_screencast_preference(
            "[preferred]\norg.freedesktop.impl.portal.ScreenCast=mango;luminous\n"
        ));
        assert!(has_mango_screencast_preference(
            "org.freedesktop.impl.portal.ScreenCast = mango\n"
        ));
    }

    #[test]
    fn ignores_other_interfaces_and_missing_backend() {
        assert!(!has_mango_screencast_preference(
            "[preferred]\ndefault=gtk\norg.freedesktop.impl.portal.ScreenCast=luminous;wlr\n"
        ));
        assert!(!has_mango_screencast_preference(
            "[preferred]\norg.freedesktop.impl.portal.FileChooser=mango\n"
        ));
    }
}
