//! File names Foyer uses as root (Homebrew Channel exec) or in `/tmp`. They live
//! outside the app's own `/media/developer/<app id>` directory, so every name
//! carries the `foyer-` prefix, so builds with other app IDs (upstream
//! `com.denisefremov.luma` and the earlier build of this fork) never share a
//! boot hook, flag, PID file or log with this one.
//!
//! The legacy names of both (`71-luma-wake`, `luma-autostart-disabled`,
//! `luma-wake.pid`, `luma-pad-watch.pid`, `luma-pad-watch.log`,
//! `luma-ha-view.log` and the `luma-philippfreese-*` variants) must never be
//! read, written, killed or removed here. All names are compile-time literals,
//! so they are safe inside root shell commands. `tv/luma-wake.sh` repeats the
//! same names; a test keeps them equal.

/// Boot hook that watches for TV wake (written by Settings › Root features).
pub const WAKE_SCRIPT: &str = "/var/lib/webosbrew/init.d/71-foyer-wake";
/// Flag file: its presence switches the wake hook off.
pub const WAKE_OFF: &str = "/var/lib/webosbrew/foyer-autostart-disabled";
pub const WAKE_PID: &str = "/tmp/foyer-wake.pid";
pub const PAD_WATCH_PID: &str = "/tmp/foyer-pad-watch.pid";
pub const PAD_WATCH_LOG: &str = "/tmp/foyer-pad-watch.log";
pub const HA_VIEW_LOG: &str = "/tmp/foyer-ha-view.log";
/// The wake hook's own log is written by `tv/luma-wake.sh` only.
#[cfg(test)]
const WAKE_LOG: &str = "/tmp/foyer-wake.log";

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY: [&str; 14] = [
        // Upstream Luma (com.denisefremov.luma).
        "/var/lib/webosbrew/init.d/71-luma-wake",
        "/var/lib/webosbrew/luma-autostart-disabled",
        "/tmp/luma-wake.pid",
        "/tmp/luma-wake.log",
        "/tmp/luma-pad-watch.pid",
        "/tmp/luma-pad-watch.log",
        "/tmp/luma-ha-view.log",
        // Earlier build of this fork.
        "/var/lib/webosbrew/init.d/71-luma-philippfreese-wake",
        "/var/lib/webosbrew/luma-philippfreese-autostart-disabled",
        "/tmp/luma-philippfreese-wake.pid",
        "/tmp/luma-philippfreese-wake.log",
        "/tmp/luma-philippfreese-pad-watch.pid",
        "/tmp/luma-philippfreese-pad-watch.log",
        "/tmp/luma-philippfreese-ha-view.log",
    ];

    fn all() -> [&'static str; 7] {
        [
            WAKE_SCRIPT,
            WAKE_OFF,
            WAKE_PID,
            WAKE_LOG,
            PAD_WATCH_PID,
            PAD_WATCH_LOG,
            HA_VIEW_LOG,
        ]
    }

    #[test]
    fn root_paths_belong_to_the_app_id() {
        assert_eq!(crate::platform::APP_ID, "com.philippfreese.foyer");
        assert_eq!(
            crate::platform::WEB_PLAYER_ID,
            "com.philippfreese.foyer.player"
        );
    }

    #[test]
    fn root_paths_are_namespaced_and_never_legacy() {
        for path in all() {
            assert!(path.contains("foyer-"), "{path}");
            assert!(!LEGACY.contains(&path), "{path}");
        }
    }

    #[test]
    fn root_paths_are_distinct() {
        let mut paths = all().to_vec();
        paths.sort_unstable();
        paths.dedup();
        assert_eq!(paths.len(), all().len());
    }

    #[test]
    fn wake_hook_uses_only_the_namespaced_names() {
        let script = include_str!("../tv/luma-wake.sh");
        for path in [WAKE_OFF, WAKE_PID, WAKE_LOG] {
            assert!(script.contains(path), "{path}");
        }
        for legacy in LEGACY {
            assert!(!script.contains(legacy), "{legacy}");
        }
        // Every absolute /tmp or /var/lib path in the hook is one of ours.
        for word in script.split(|c: char| c.is_whitespace() || "\"'>".contains(c)) {
            if word.starts_with("/tmp/") || word.starts_with("/var/lib/") {
                assert!(all().contains(&word), "{word}");
            }
        }
        assert!(script.contains(&format!("applications/{}/", crate::platform::APP_ID)));
    }

    #[test]
    fn root_features_command_references_only_namespaced_names() {
        let command = crate::platform::root_features_command(None);
        for path in [WAKE_SCRIPT, WAKE_OFF, PAD_WATCH_PID, PAD_WATCH_LOG] {
            assert!(command.contains(path), "{path}");
        }
        for legacy in LEGACY {
            assert!(!command.contains(legacy), "{legacy}");
        }
        let enable =
            crate::platform::root_features_command(Some(crate::platform::RootSet::Wake(true)));
        assert!(enable.contains(WAKE_PID) && enable.contains(WAKE_LOG));
        let disable =
            crate::platform::root_features_command(Some(crate::platform::RootSet::Wake(false)));
        for command in [&enable, &disable] {
            for legacy in LEGACY {
                assert!(!command.contains(legacy), "{legacy}");
            }
        }
    }
}
