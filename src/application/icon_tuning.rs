//! Resolves the responsiveness tuning of icon fetching (#1374).
//!
//! Resolves the raw values of the `[icons]` section (mode, extensions, timeout) once into a
//! decision that the side that goes to fetch icons can use as is, and hands it out. **It hands out
//! the resolver, not the settings** (the same form as #1375 / #1502): both the normalization of
//! extensions and the clamping run only at startup and on settings change.
//!
//! # Why "simple" makes it faster
//!
//! Normal icon fetching (passing a path to `SHGetFileInfoW`) **goes to look at the entity**. On a
//! cold path across the network, a single item takes seconds (measured on this development
//! machine's NAS: worst 2,984ms / warm 7ms). A simple icon is looked up with
//! `SHGFI_USEFILEATTRIBUTES` = from **only the extension and attributes of the file name**, so it
//! does not touch the file system. It is the very path already used for `is_virtual` (cloud URLs,
//! the WSL share root, inside archives), and what this Issue added is **only the decision, not the
//! means of fetching**.
//!
//! **The price**: a simple icon does not get the shell overlays (the shortcut arrow etc. #898), and
//! an executable becomes the generic EXE icon instead of the embedded icon. That it is a setting
//! that trades off speed is stated in the description of the settings panel and in
//! `docs/dev/specs/operations/configuration.md`.
//!
//! # The decision in one place, the consumption in one place
//!
//! Only this [`IconTuning`] holds the decision, and the consumption is closed into the single
//! [`system_icon::resolve_icon`](crate::infrastructure::system_icon::resolve_icon). The function
//! that passes a real path to the shell (`get_file_icon`) cannot be called from outside the module,
//! so **even if fetch routes are added, this decision cannot be bypassed** (the gatekeeper is
//! enforced by the type. The same form as #1625).

use crate::domain::config::AppConfig;
use crate::domain::file_system::FileType;
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The lower bound of the timeout threshold (milliseconds).
///
/// If shorter than this, a normal local icon fetch (which takes a few ms even when warm) touches
/// the threshold and **even healthy local volumes fall to simple**. It is stopped from below at the
/// minimum value that can be called "slow".
pub const MIN_TIMEOUT_MS: u32 = 50;

/// The upper bound of the timeout threshold (milliseconds). Beyond this the user cannot wait
/// anyway, so it is stopped from above within the range that is meaningful as a threshold.
pub const MAX_TIMEOUT_MS: u32 = 60_000;

/// The icon fetch mode (`[icons] mode`).
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum IconMode {
    /// Resolve the icon by looking at the entity (**the current behavior**, the default).
    #[default]
    Normal,
    /// Make only network paths (UNC and network drives) simple.
    NetworkSimple,
    /// Always make it simple.
    Simple,
}

impl IconMode {
    /// Resolves from the string of config. **An unknown string falls to the default (the current
    /// behavior)** — a setting that is not taking effect is easier to notice than silently making
    /// everything a simple icon through a spelling mistake.
    pub fn from_config_str(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "network-simple" => Self::NetworkSimple,
            "simple" => Self::Simple,
            _ => Self::Normal,
        }
    }

    /// The string written to config (the inverse of [`from_config_str`](Self::from_config_str)).
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::NetworkSimple => "network-simple",
            Self::Simple => "simple",
        }
    }
}

/// Decides whether a path is across the network.
///
/// **The implementation must not involve I/O.** This decision is also called from the UI thread
/// (building the root of the tree, attaching and detaching drives, adding a pin), so firing real
/// I/O here would make the "setting that avoids the network" itself create a wait on the network.
/// The Win32 implementation
/// ([`Win32NetworkPathProbe`](crate::infrastructure::network_path::Win32NetworkPathProbe)) decides
/// UNC by string and, for drive letters, uses `GetDriveTypeW` (mount information only, measured on
/// the NAS at 0.02ms) to decide.
pub trait NetworkPathProbe: Send + Sync {
    fn is_network(&self, path: &Path) -> bool;
}

/// A probe that regards no path as network. Used in tests and in routes that do not need
/// network decisions (the default configuration).
#[derive(Debug, Default)]
pub struct NeverNetwork;

impl NetworkPathProbe for NeverNetwork {
    fn is_network(&self, _path: &Path) -> bool {
        false
    }
}

/// The resolver that decides how the icon fetching takes effect (#1374).
///
/// Made from [`AppConfig`] with [`Self::from_config`] and rebuilt on every settings change. `Clone`
/// is a shallow copy, and **the simplification derived from timeouts (`degraded`) is shared among
/// the copies** — if the list's resolver and the synchronous fetch of the tree learned again
/// separately, the threshold would be paid many times on the same volume.
#[derive(Clone)]
pub struct IconTuning {
    mode: IconMode,
    /// The normalized extensions (lowercase, without the leading dot, with empty elements removed).
    simple_extensions: Vec<String>,
    /// If the fetch of one icon exceeds this, that volume is dropped to simple from then on. `None`
    /// means disabled.
    timeout: Option<Duration>,
    probe: Arc<dyn NetworkPathProbe>,
    /// The volumes (the values of [`volume_key`]) where exceeding the threshold has been observed.
    degraded: Arc<Mutex<HashSet<String>>>,
}

impl std::fmt::Debug for IconTuning {
    /// `probe` is a trait object and has no `Debug`, so only the values derived from the settings
    /// are shown.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IconTuning")
            .field("mode", &self.mode)
            .field("simple_extensions", &self.simple_extensions)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl Default for IconTuning {
    /// The default for a user who writes no settings = the current behavior (normal mode, no
    /// extensions specified, timeout disabled).
    fn default() -> Self {
        Self {
            mode: IconMode::Normal,
            simple_extensions: Vec::new(),
            timeout: None,
            probe: Arc::new(NeverNetwork),
            degraded: Arc::new(Mutex::new(HashSet::new())),
        }
    }
}

/// Equivalence is decided by **only the values derived from the settings** (the probe is the
/// environment, and `degraded` is a result learned at runtime).
///
/// Used to decide whether to resolve the icons again on a settings change (`on_settings_changed`).
/// Icons that have already been drawn stay with the old policy unless they are resolved again, so
/// whether it changed becomes as it is "whether to fetch again".
impl PartialEq for IconTuning {
    fn eq(&self, other: &Self) -> bool {
        self.mode == other.mode
            && self.simple_extensions == other.simple_extensions
            && self.timeout == other.timeout
    }
}

impl Eq for IconTuning {}

/// Normalizes an extension for matching (drop leading and trailing whitespace, remove the leading
/// dot, lowercase).
///
/// It does not make users write `exe`, `.exe` and `EXE` differently. Applied to **both** the
/// settings side and the path side.
fn normalize_extension(text: &str) -> String {
    text.trim().trim_start_matches('.').trim().to_lowercase()
}

/// The unit that records the simplification derived from a timeout = the volume.
///
/// - A drive letter path … `c:` (the first 2 characters, regardless of whether it is the root)
/// - UNC … `\\server\share`
/// - Others (relative paths, shell parsing names `::{GUID}`) … `None` = not recorded
///
/// **It takes a coarser unit than "from then on, simple in that folder" of the body of the Issue.**
/// The cause of slowness is not the folder but the share / volume itself, and if remembered per
/// folder, opening the neighboring folder of the same dead share would pay the threshold again each
/// time. This function alone decides the unit, in case one wants to bring it back to a finer one.
fn volume_key(path: &Path) -> Option<String> {
    let text = path.to_string_lossy().to_lowercase();
    // The direction of the separators is aligned with the UNC decision
    // ([`is_network_path`](crate::infrastructure::network_path::is_network_path)). If only one side
    // recognized `//server/share` as UNC, there would be an inexplicable difference: "it is judged
    // as network and made simple, but not recorded even when slow".
    if let Some(rest) = text.strip_prefix(r"\\").or_else(|| text.strip_prefix("//")) {
        let mut parts = rest.split(['\\', '/']).filter(|c| !c.is_empty());
        let server = parts.next()?;
        let share = parts.next()?;
        return Some(format!(r"\\{server}\{share}"));
    }
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Some(text[..2].to_string());
    }
    None
}

impl IconTuning {
    /// Resolves from the settings. If there is no `[icons]` section, [`Default`] (the current
    /// behavior).
    pub fn from_config(config: &AppConfig, probe: Arc<dyn NetworkPathProbe>) -> Self {
        let Some(icons) = config.icons.as_ref() else {
            return Self {
                probe,
                ..Self::default()
            };
        };
        let mode = icons
            .mode
            .as_deref()
            .map(IconMode::from_config_str)
            .unwrap_or_default();
        let simple_extensions: Vec<String> = icons
            .simple_extensions
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|e| normalize_extension(e))
            .filter(|e| !e.is_empty())
            .collect();
        // `0` is a declaration of "disabled". Both `Option` and `0` can express the same meaning
        // because a user who wants to disable it without deleting it from the TOML would naturally
        // write `timeout_ms = 0`.
        let timeout = icons
            .timeout_ms
            .filter(|ms| *ms > 0)
            .map(|ms| Duration::from_millis(u64::from(ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS))));
        Self {
            mode,
            simple_extensions,
            timeout,
            probe,
            degraded: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// The current mode. For the settings panel and diagnostics.
    pub fn mode(&self) -> IconMode {
        self.mode
    }

    /// The timeout threshold (`None` if disabled).
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// Whether to **settle this one item with a simple icon**. No I/O is involved.
    ///
    /// The order of the decision is "always simple → extension specified → derived from timeout →
    /// network". Each of them can become true independently, so even when the mode is `Normal`, the
    /// extension specification and the simplification derived from a timeout take effect (that,
    /// from the user's view, one can write "the mode stays normal, but only this kind / only this
    /// share is simple" is itself the point of this feature of As/R).
    pub fn simplifies(&self, path: &Path, file_type: FileType, name: &str) -> bool {
        if self.mode == IconMode::Simple {
            return true;
        }
        if self.matches_simple_extension(path, file_type, name) {
            return true;
        }
        if self.is_degraded(path) {
            return true;
        }
        self.mode == IconMode::NetworkSimple && self.probe.is_network(path)
    }

    /// Whether it hits the extension specification. **It does not apply to directories** — this
    /// setting is for "not making the shell read the content of files of that kind", and a folder
    /// has no extension to begin with (it does not drag in a folder with a name like `backup.old`).
    fn matches_simple_extension(&self, path: &Path, file_type: FileType, name: &str) -> bool {
        if self.simple_extensions.is_empty() || file_type.is_dir() {
            return false;
        }
        // Prefer the display name, and if none take it from the end of the path. Virtual-path
        // systems have only `name` as the entity.
        let file_name = if name.is_empty() {
            path.file_name().map(|n| n.to_string_lossy().to_string())
        } else {
            Some(name.to_string())
        };
        let Some(file_name) = file_name else {
            return false;
        };
        let Some((_, ext)) = file_name.rsplit_once('.') else {
            return false;
        };
        let ext = normalize_extension(ext);
        !ext.is_empty() && self.simple_extensions.contains(&ext)
    }

    /// Whether it is a volume where exceeding the timeout has already been observed.
    fn is_degraded(&self, path: &Path) -> bool {
        if self.timeout.is_none() {
            return false;
        }
        let Some(key) = volume_key(path) else {
            return false;
        };
        self.degraded
            .lock()
            .map(|set| set.contains(&key))
            .unwrap_or(false)
    }

    /// Records the time one normal fetch took, and returns `true` **if this volume was dropped to
    /// simple**.
    ///
    /// The fetch that exceeded the threshold **itself** is waited for to the end (`SHGetFileInfoW`
    /// cannot be abandoned midway). What takes effect here is "from the next one", and it stops the
    /// seconds-long waits for the visible range from piling up. If the threshold is disabled,
    /// always `false` (the lock is not even taken).
    pub fn note_elapsed(&self, path: &Path, elapsed: Duration) -> bool {
        let Some(timeout) = self.timeout else {
            return false;
        };
        if elapsed < timeout {
            return false;
        }
        let Some(key) = volume_key(path) else {
            return false;
        };
        self.degraded
            .lock()
            .map(|mut set| set.insert(key))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::IconConfig;
    use std::path::PathBuf;

    /// A probe for tests that regards UNC and the network drive `Z:` as network.
    struct FakeNetwork;

    impl NetworkPathProbe for FakeNetwork {
        fn is_network(&self, path: &Path) -> bool {
            let s = path.to_string_lossy().to_lowercase();
            s.starts_with(r"\\") || s.starts_with("z:")
        }
    }

    fn tuning(icons: IconConfig) -> IconTuning {
        IconTuning::from_config(
            &AppConfig {
                icons: Some(icons),
                ..Default::default()
            },
            Arc::new(FakeNetwork),
        )
    }

    fn with_mode(mode: &str) -> IconTuning {
        tuning(IconConfig {
            mode: Some(mode.to_string()),
            ..Default::default()
        })
    }

    fn simplifies(t: &IconTuning, path: &str) -> bool {
        t.simplifies(&PathBuf::from(path), FileType::File, "")
    }

    /// Settings without an `[icons]` section have the current behavior (normal mode, no
    /// simplification).
    #[test]
    fn missing_section_keeps_current_behavior() {
        let t = IconTuning::from_config(&AppConfig::default(), Arc::new(FakeNetwork));
        assert_eq!(t.mode(), IconMode::Normal);
        assert_eq!(t.timeout(), None);
        for p in [r"C:\work\a.txt", r"\\server\share\a.txt", r"Z:\a.exe"] {
            assert!(!simplifies(&t, p), "{p}");
        }
        assert_eq!(t, IconTuning::default());
    }

    /// "Always simple" does not distinguish local from network.
    #[test]
    fn simple_mode_covers_every_path() {
        let t = with_mode("simple");
        for p in [r"C:\work\a.txt", r"\\server\share\a.txt"] {
            assert!(simplifies(&t, p), "{p}");
        }
    }

    /// "Simple for the network only" lets local through. The decision is left to the probe.
    #[test]
    fn network_simple_mode_only_covers_network_paths() {
        let t = with_mode("network-simple");
        assert!(simplifies(&t, r"\\server\share\a.txt"));
        assert!(simplifies(&t, r"Z:\a.txt"));
        assert!(!simplifies(&t, r"C:\work\a.txt"));
    }

    /// An unknown mode string falls to the default (normal). A setting that is not taking effect is
    /// easier to notice than silently making everything simple through a spelling mistake.
    #[test]
    fn unknown_mode_falls_back_to_normal() {
        for s in ["", "  ", "SIMPLE_ALWAYS", "network"] {
            assert_eq!(IconMode::from_config_str(s), IconMode::Normal, "{s:?}");
        }
        // Tolerate spelling, case, and leading and trailing whitespace.
        assert_eq!(IconMode::from_config_str(" Simple "), IconMode::Simple);
        assert_eq!(
            IconMode::from_config_str("Network-Simple"),
            IconMode::NetworkSimple
        );
    }

    /// The mode string round-trips (a value written by the settings panel can be read again at the
    /// next launch).
    #[test]
    fn mode_strings_round_trip() {
        for mode in [IconMode::Normal, IconMode::NetworkSimple, IconMode::Simple] {
            assert_eq!(IconMode::from_config_str(mode.as_config_str()), mode);
        }
    }

    /// The extension specification takes effect **even when the mode stays normal**. It does not
    /// make users write `.exe` / `exe` / `EXE` differently.
    #[test]
    fn simple_extensions_apply_in_normal_mode() {
        let t = tuning(IconConfig {
            simple_extensions: Some(vec![".EXE".into(), "  dll ".into()]),
            ..Default::default()
        });
        assert_eq!(t.mode(), IconMode::Normal);
        for p in [r"C:\work\a.exe", r"C:\work\a.Exe", r"C:\work\b.dll"] {
            assert!(simplifies(&t, p), "{p}");
        }
        assert!(!simplifies(&t, r"C:\work\a.txt"));
        assert!(!simplifies(&t, r"C:\work\noext"));
    }

    /// The extension specification does not apply to directories. If a folder with a name like
    /// `backup.old` were dragged in, it would deviate from the meaning of the setting "do not make
    /// the shell read files of that kind".
    #[test]
    fn simple_extensions_do_not_apply_to_directories() {
        let t = tuning(IconConfig {
            simple_extensions: Some(vec!["old".into()]),
            ..Default::default()
        });
        let dir = PathBuf::from(r"C:\work\backup.old");
        assert!(!t.simplifies(&dir, FileType::Directory, "backup.old"));
        assert!(t.simplifies(&dir, FileType::File, "backup.old"));
    }

    /// Even virtual-path systems that have only a display name as the entity can be decided by
    /// extension.
    #[test]
    fn simple_extensions_read_the_display_name_when_given() {
        let t = tuning(IconConfig {
            simple_extensions: Some(vec!["exe".into()]),
            ..Default::default()
        });
        assert!(t.simplifies(Path::new("gdrive://abc123"), FileType::File, "tool.exe"));
        assert!(!t.simplifies(Path::new("gdrive://abc123"), FileType::File, "memo.txt"));
    }

    /// A specification of an empty element, only whitespace, or only a dot is skipped. If not
    /// dropped, it could hit all files.
    #[test]
    fn blank_extensions_are_dropped() {
        let t = tuning(IconConfig {
            simple_extensions: Some(vec!["".into(), "   ".into(), ".".into()]),
            ..Default::default()
        });
        assert!(!simplifies(&t, r"C:\work\a.txt"));
        assert_eq!(t, IconTuning::default());
    }

    /// The timeout is clamped above and below. If it went under the lower bound, even a warm local
    /// fetch would touch the threshold and even healthy volumes would fall to simple.
    #[test]
    fn timeout_is_clamped_at_both_ends() {
        let low = tuning(IconConfig {
            timeout_ms: Some(1),
            ..Default::default()
        });
        assert_eq!(
            low.timeout(),
            Some(Duration::from_millis(MIN_TIMEOUT_MS as u64))
        );
        let high = tuning(IconConfig {
            timeout_ms: Some(MAX_TIMEOUT_MS + 1),
            ..Default::default()
        });
        assert_eq!(
            high.timeout(),
            Some(Duration::from_millis(MAX_TIMEOUT_MS as u64))
        );
        let mid = tuning(IconConfig {
            timeout_ms: Some(500),
            ..Default::default()
        });
        assert_eq!(mid.timeout(), Some(Duration::from_millis(500)));
    }

    /// `timeout_ms = 0` means "disabled". It can be disabled without deleting the line from the
    /// TOML.
    #[test]
    fn zero_timeout_means_disabled() {
        let t = tuning(IconConfig {
            timeout_ms: Some(0),
            ..Default::default()
        });
        assert_eq!(t.timeout(), None);
        assert!(!t.note_elapsed(Path::new(r"\\server\share\a"), Duration::from_secs(60)));
        assert!(!simplifies(&t, r"\\server\share\a"));
    }

    /// Records only **when the threshold is exceeded**. The boundary (exactly the threshold) is
    /// included on the exceeded side.
    #[test]
    fn only_a_slow_resolve_degrades_the_volume() {
        let t = tuning(IconConfig {
            timeout_ms: Some(500),
            ..Default::default()
        });
        let path = Path::new(r"\\server\share\deep\a.txt");
        assert!(!t.note_elapsed(path, Duration::from_millis(499)));
        assert!(!simplifies(&t, r"\\server\share\deep\a.txt"));
        assert!(t.note_elapsed(path, Duration::from_millis(500)));
        assert!(simplifies(&t, r"\\server\share\deep\a.txt"));
        // A second recording is not "newly dropped" (so that the caller's re-resolution is not run
        // needlessly).
        assert!(!t.note_elapsed(path, Duration::from_secs(30)));
    }

    /// The simplification is **per volume**. Another folder of the same share does not pay the
    /// threshold again, while another share or another drive is not dragged in.
    #[test]
    fn degradation_covers_the_volume_not_just_the_folder() {
        let t = tuning(IconConfig {
            timeout_ms: Some(100),
            ..Default::default()
        });
        assert!(t.note_elapsed(Path::new(r"\\server\share\a\1.txt"), Duration::from_secs(3)));
        assert!(simplifies(&t, r"\\server\share\b\2.txt"));
        assert!(simplifies(&t, r"\\SERVER\SHARE"));
        assert!(!simplifies(&t, r"\\server\other\1.txt"));
        assert!(!simplifies(&t, r"C:\work\1.txt"));

        assert!(t.note_elapsed(Path::new(r"Z:\a\1.txt"), Duration::from_secs(3)));
        assert!(simplifies(&t, r"Z:\b\2.txt"));
        assert!(simplifies(&t, r"z:\"));
        assert!(!simplifies(&t, r"Y:\1.txt"));
    }

    /// A UNC whose separator is `/` is also recorded as the same volume. The network decision
    /// (`is_network_path`) recognizes `//server/share` as UNC, so if only this side did not
    /// recognize it, there would be an inexplicable difference: "it is made simple but not recorded
    /// even when slow".
    #[test]
    fn forward_slash_unc_shares_the_volume_key() {
        let t = tuning(IconConfig {
            timeout_ms: Some(100),
            ..Default::default()
        });
        assert!(t.note_elapsed(Path::new("//server/share/a"), Duration::from_secs(3)));
        assert!(simplifies(&t, r"\\server\share\b"));
    }

    /// A path whose volume cannot be identified (relative, shell parsing name) is neither recorded
    /// nor looked up. If those that cannot make a key were lumped together, unrelated items would
    /// be dragged in and made simple.
    #[test]
    fn paths_without_a_volume_are_never_degraded() {
        let t = tuning(IconConfig {
            timeout_ms: Some(100),
            ..Default::default()
        });
        for p in [
            r"folder\file.txt",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            r"\\server",
        ] {
            assert!(
                !t.note_elapsed(Path::new(p), Duration::from_secs(30)),
                "{p}"
            );
            assert!(!simplifies(&t, p), "{p}");
        }
    }

    /// Copies see the same learned result. If the list's resolver and the synchronous fetch of the
    /// tree learned again separately, the threshold would be paid many times on the same volume.
    #[test]
    fn degradation_is_shared_across_clones() {
        let t = tuning(IconConfig {
            timeout_ms: Some(100),
            ..Default::default()
        });
        let clone = t.clone();
        assert!(t.note_elapsed(Path::new(r"\\server\share\a"), Duration::from_secs(3)));
        assert!(simplifies(&clone, r"\\server\share\b"));
    }

    /// Equivalence looks only at the values derived from the settings. Notation variation (case,
    /// dot, leading and trailing whitespace) is regarded as the same, and only differences that
    /// change the meaning are made mismatches — this decides whether to fetch the icons again on a
    /// settings change.
    #[test]
    fn equality_follows_the_configured_values() {
        let a = tuning(IconConfig {
            simple_extensions: Some(vec![".EXE".into()]),
            ..Default::default()
        });
        let b = tuning(IconConfig {
            simple_extensions: Some(vec!["exe".into()]),
            ..Default::default()
        });
        assert_eq!(a, b);
        assert_ne!(a, IconTuning::default());
        assert_ne!(with_mode("simple"), with_mode("network-simple"));
        assert_ne!(
            tuning(IconConfig {
                timeout_ms: Some(500),
                ..Default::default()
            }),
            IconTuning::default()
        );
        // The learned result is not included in the identity (it would request a re-fetch with the
        // same settings).
        let learned = tuning(IconConfig {
            timeout_ms: Some(500),
            ..Default::default()
        });
        learned.note_elapsed(Path::new(r"\\server\share\a"), Duration::from_secs(3));
        assert_eq!(
            learned,
            tuning(IconConfig {
                timeout_ms: Some(500),
                ..Default::default()
            })
        );
    }
}
