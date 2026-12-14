//! File names Luma uses as root (Homebrew Channel exec) or in `/tmp`. They live
//! outside the app's own `/media/developer/<app id>` directory, so every name
//! carries the per-app suffix below and two builds with different app IDs
//! (upstream `com.denisefremov.luma`, this fork) never share a boot hook, flag,
//! PID file or log.
//!
//! The legacy upstream names (`71-luma-wake`, `luma-autostart-disabled`,
//! `luma-wake.pid`, `luma-pad-watch.pid`, `luma-pad-watch.log`,
//! `luma-ha-view.log`) must never be read, written, killed or removed here.
//! The suffix is a compile-time literal, so it is safe inside root shell
//! commands. `tv/luma-wake.sh` repeats the same names; a test keeps them equal.

macro_rules! slug {
    () => {
        "philippfreese"
    };
}

/// Boot hook that watches for TV wake (written by Settings › Root features).
pub const WAKE_SCRIPT: &str = concat!("/var/lib/webosbrew/init.d/71-luma-", slug!(), "-wake");
/// Flag file: its presence switches the wake hook off.
pub const WAKE_OFF: &str = concat!("/var/lib/webosbrew/luma-", slug!(), "-autostart-disabled");
pub const WAKE_PID: &str = concat!("/tmp/luma-", slug!(), "-wake.pid");
pub const PAD_WATCH_PID: &str = concat!("/tmp/luma-", slug!(), "-pad-watch.pid");
pub const PAD_WATCH_LOG: &str = concat!("/tmp/luma-", slug!(), "-pad-watch.log");
pub const HA_VIEW_LOG: &str = concat!("/tmp/luma-", slug!(), "-ha-view.log");
/// The wake hook's own log is written by `tv/luma-wake.sh` only.
#[cfg(test)]
const WAKE_LOG: &str = concat!("/tmp/luma-", slug!(), "-wake.log");

#[cfg(test)]
mod tests {
    use super::*;

    const SLUG: &str = slug!();
    const LEGACY: [&str; 7] = [
        "/var/lib/webosbrew/init.d/71-luma-wake",
        "/var/lib/webosbrew/luma-autostart-disabled",
        "/tmp/luma-wake.pid",
        "/tmp/luma-wake.log",
        "/tmp/luma-pad-watch.pid",
        "/tmp/luma-pad-watch.log",
        "/tmp/luma-ha-view.log",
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
    fn slug_matches_app_id() {
        assert_eq!(crate::platform::APP_ID, format!("com.{SLUG}.luma"));
        assert!(SLUG.chars().all(|c| c.is_ascii_lowercase()));
    }

    #[test]
    fn root_paths_are_namespaced_and_never_legacy() {
        for path in all() {
            assert!(path.contains(&format!("luma-{SLUG}-")), "{path}");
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
