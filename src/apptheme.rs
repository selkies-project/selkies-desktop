//! The light or dark preference applications are given, taken from the
//! interface colors so programs started on the desktop match the bar and the
//! popups.  Each toolkit reads it in its own place.  libadwaita, Qt 6,
//! Chromium and Firefox follow the settings portal at once, which the desktop
//! serves itself where the session has none ([`crate::portal`]).  GTK 3, and
//! Chromium and Firefox through it when no portal answers, read
//! `gtk-application-prefer-dark-theme` from `gtk-3.0/settings.ini` as they
//! start, and GTK 3 keeps the dark variant it asks for until it exits.  The
//! GSettings key `org.gnome.desktop.interface color-scheme` is what the GTK
//! and GNOME backends of an installed xdg-desktop-portal serve as
//! `org.freedesktop.appearance color-scheme`; libadwaita reads the key itself
//! only with `ADW_DISABLE_PORTAL` set.  The `gtk-theme` key is moved between
//! Adwaita and Adwaita-dark when it names one of them, which GTK 3 follows at
//! once under Wayland; GTK 3 has no Adwaita-dark of its own and falls back to
//! the light Adwaita for a theme it cannot find, so the dark name is only set
//! where a theme of that name is
//! installed.  The keys are set with the `gsettings` tool, so they reach
//! whatever backend GLib is configured with, on a thread of their own, since
//! a session without a bus makes GLib start one through the X display.

use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};

use crate::config::{self, Config};
use crate::portal::{Appearance, Portal};
use crate::ui::{self, Theme};

/// The GSettings schema of the interface preferences.
const INTERFACE: &str = "org.gnome.desktop.interface";
/// The GTK 3 setting that selects a theme's dark variant.
const PREFER_DARK: &str = "gtk-application-prefer-dark-theme";
/// The group of a GTK `settings.ini` that holds the settings.
const SETTINGS_GROUP: &str = "[Settings]";
/// The light GTK theme, built into GTK.
const LIGHT_THEME: &str = "Adwaita";
/// The dark form of the light theme, a separate theme for GTK 3.
const DARK_THEME: &str = "Adwaita-dark";
/// No scheme asked for yet.
const UNSET: u8 = 0;
/// The light scheme.
const LIGHT: u8 = 1;
/// The dark scheme.
const DARK: u8 = 2;

/// The scheme the GSettings keys were last asked to follow.
static WANTED: AtomicU8 = AtomicU8::new(UNSET);
/// The scheme the GSettings keys were last set to, held while a thread sets
/// them.
static APPLIED: Mutex<u8> = Mutex::new(UNSET);
/// Where the thread that serves the settings portal takes the appearance.
static PORTAL: OnceLock<Sender<Appearance>> = OnceLock::new();

/// Whether the interface colors make a dark scheme: text lighter than the
/// menus and windows it sits on.
///
/// # Arguments
/// * `theme` - The interface colors.
pub fn is_dark(theme: Theme) -> bool {
    ui::luminance(theme.text) > ui::luminance(theme.popup)
}

/// The value of the `color-scheme` key for a scheme.
///
/// # Arguments
/// * `dark` - Whether the scheme is dark.
pub fn color_scheme(dark: bool) -> &'static str {
    if dark { "prefer-dark" } else { "prefer-light" }
}

/// A GTK `settings.ini` with its dark variant setting set for a scheme,
/// every other line kept, and the settings group added when it is missing.
///
/// # Arguments
/// * `text` - The file's text, empty when there is no file.
/// * `dark` - Whether the scheme is dark.
pub fn settings_ini(text: &str, dark: bool) -> String {
    let line = format!("{PREFER_DARK}={}", u8::from(dark));
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut in_group = false;
    let mut group_end = None;
    let mut found = false;
    for (index, current) in lines.iter_mut().enumerate() {
        let trimmed = current.trim();
        if trimmed.starts_with('[') {
            in_group = trimmed == SETTINGS_GROUP;
            if in_group {
                group_end = Some(index + 1);
            }
            continue;
        }
        if !in_group {
            continue;
        }
        let is_key = trimmed
            .split_once('=')
            .is_some_and(|(key, _)| key.trim() == PREFER_DARK);
        let blank = trimmed.is_empty();
        if is_key {
            *current = line.clone();
            found = true;
        }
        if !blank {
            group_end = Some(index + 1);
        }
    }
    if !found {
        match group_end {
            Some(at) => lines.insert(at, line),
            None => {
                if lines.last().is_some_and(|last| !last.trim().is_empty()) {
                    lines.push(String::new());
                }
                lines.push(SETTINGS_GROUP.to_string());
                lines.push(line);
            }
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// The `gtk-theme` to set for a scheme: Adwaita-dark for a dark scheme
/// where that theme is installed, else Adwaita, and nothing when the key
/// names another theme or already the right one.
///
/// # Arguments
/// * `current` - The key's value, as `gsettings get` prints it.
/// * `dark` - Whether the scheme is dark.
/// * `dark_installed` - Whether an Adwaita-dark theme for GTK 3 is installed.
pub fn gtk_theme(current: &str, dark: bool, dark_installed: bool) -> Option<&'static str> {
    let current = current.trim().trim_matches('\'');
    if current != LIGHT_THEME && current != DARK_THEME {
        return None;
    }
    let target = if dark && dark_installed {
        DARK_THEME
    } else {
        LIGHT_THEME
    };
    (target != current).then_some(target)
}

/// Whether a GTK 3 theme is in one of the theme directories.
///
/// # Arguments
/// * `dirs` - The theme directories, in GTK's search order.
/// * `name` - The theme name.
pub fn theme_in(dirs: &[PathBuf], name: &str) -> bool {
    dirs.iter()
        .any(|dir| dir.join(name).join("gtk-3.0/gtk.css").is_file())
}

/// The directories GTK 3 looks for themes in: the user's data directory and
/// `~/.themes`, then the system data directories.
fn theme_dirs() -> Vec<PathBuf> {
    let home = config::home();
    let data_dirs = config::env_dirs("XDG_DATA_DIRS", "/usr/local/share:/usr/share");
    let mut dirs = vec![config::data_home().join("themes"), home.join(".themes")];
    dirs.extend(data_dirs.iter().map(|dir| dir.join("themes")));
    dirs
}

/// Records the scheme the GSettings keys should follow.
///
/// # Arguments
/// * `wanted` - Where the scheme last asked for is kept.
/// * `dark` - Whether the scheme is dark.
///
/// # Returns
/// Whether it differs from the one asked for before, so the keys need
/// setting.
fn ask(wanted: &AtomicU8, dark: bool) -> bool {
    let scheme = if dark { DARK } else { LIGHT };
    wanted.swap(scheme, Ordering::SeqCst) != scheme
}

/// GTK 3's user `settings.ini`.
fn gtk3_settings_path() -> PathBuf {
    config::config_dir()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| config::home().join(".config"))
        .join("gtk-3.0/settings.ini")
}

/// Reads an interface key with `gsettings`.
///
/// # Arguments
/// * `key` - The key.
///
/// # Returns
/// The value without its quotes, or nothing when the tool, the schema or the
/// key is missing.
fn gsettings_get(key: &str) -> Option<String> {
    let output = Command::new("gsettings")
        .args(["get", INTERFACE, key])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then(|| {
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .trim_matches('\'')
            .to_string()
    })
}

/// Sets an interface key with `gsettings`.
///
/// # Arguments
/// * `key` - The key.
/// * `value` - The value.
fn gsettings_set(key: &str, value: &str) {
    let _ = Command::new("gsettings")
        .args(["set", INTERFACE, key, value])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Sets `color-scheme` and, when it names Adwaita, `gtk-theme` for a scheme
/// where they differ, then reads `color-scheme` back from a new process,
/// since `gsettings` reports success even when its backend kept nothing.
///
/// # Arguments
/// * `dark` - Whether the scheme is dark.
/// * `debug` - Whether to report what happened.
fn set_keys(dark: bool, debug: bool) {
    let scheme = color_scheme(dark);
    let Some(current) = gsettings_get("color-scheme") else {
        if debug {
            eprintln!("selkies-desktop: no gsettings with {INTERFACE} color-scheme");
        }
        return;
    };
    if current != scheme {
        gsettings_set("color-scheme", scheme);
    }
    if let Some(theme) = gsettings_get("gtk-theme")
        && let Some(target) = gtk_theme(&theme, dark, theme_in(&theme_dirs(), DARK_THEME))
    {
        gsettings_set("gtk-theme", target);
    }
    if debug {
        match gsettings_get("color-scheme") {
            Some(kept) if kept == scheme => eprintln!("selkies-desktop: color-scheme {scheme}"),
            _ => eprintln!("selkies-desktop: color-scheme {scheme} not kept by the GSettings backend"),
        }
    }
}

/// Serves the settings portal with each appearance received, trying again
/// with the next one where it could not be served.
///
/// # Arguments
/// * `appearances` - The desktop's looks, sent when the settings are applied.
/// * `debug` - Whether to report what happened.
fn serve_portal(appearances: Receiver<Appearance>, debug: bool) {
    let mut served: Option<Portal> = None;
    let mut last = None;
    for appearance in appearances {
        if last.replace(appearance) == Some(appearance) {
            continue;
        }
        let result = match served.take() {
            Some(portal) => portal.update(appearance).map(|()| portal),
            None => Portal::start(appearance),
        };
        if debug {
            match &result {
                Ok(_) => eprintln!("selkies-desktop: settings portal {appearance:?}"),
                Err(error) => eprintln!("selkies-desktop: settings portal not served: {error}"),
            }
        }
        served = result.ok();
    }
}

/// Gives applications the scheme of the settings: GTK 3's `settings.ini` is
/// written when it differs, the settings portal is served from a thread, and
/// the GSettings keys are set on a thread when the scheme differs from the
/// one last set.
///
/// # Arguments
/// * `config` - The settings.
pub fn apply(config: &Config) {
    let dark = is_dark(config.theme);
    let debug = std::env::var_os("SELKIES_DESKTOP_DEBUG").is_some();
    write_settings_ini(dark, debug);
    let accent = config.theme.accent;
    let _ = PORTAL
        .get_or_init(|| {
            let (sender, appearances) = channel();
            std::thread::spawn(move || serve_portal(appearances, debug));
            sender
        })
        .send(Appearance {
            dark,
            accent: (accent.red().into(), accent.green().into(), accent.blue().into()),
        });
    if ask(&WANTED, dark) {
        std::thread::spawn(move || {
            let mut applied = APPLIED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let wanted = WANTED.load(Ordering::SeqCst);
            if *applied != wanted {
                set_keys(wanted == DARK, debug);
                *applied = wanted;
            }
        });
    }
}

/// Sets the dark preference in GTK 3's `settings.ini`, written only where it differs; a path that
/// is not absolute and free of `..` is left alone.
///
/// # Arguments
/// * `dark` - Whether the scheme is dark.
/// * `debug` - Whether a failure is reported on stderr.
fn write_settings_ini(dark: bool, debug: bool) {
    let path = gtk3_settings_path();
    if !(path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)) {
        return;
    }
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    let edited = settings_ini(&current, dark);
    if edited != current {
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, &edited));
        if let Err(error) = written
            && debug
        {
            eprintln!("selkies-desktop: {} left as it is: {error}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::parse_color;

    fn theme(colors: [&str; 4]) -> Theme {
        let [accent, panel, popup, text] = colors.map(|c| parse_color(c).unwrap());
        Theme {
            accent,
            panel,
            popup,
            text,
        }
    }

    #[test]
    fn tells_dark_from_light_schemes() {
        assert!(is_dark(Theme::default()));
        assert!(is_dark(theme(["#7967c5", "#0a0e17", "#121826", "#eef2f8"])));
        assert!(!is_dark(theme(["#6b5bd6", "#e4e7ee", "#f5f6f9", "#1b2030"])));
        assert!(!is_dark(theme(["#ff0000", "#000000", "#ffffff", "#202020"])));
        assert!(is_dark(theme(["#ff0000", "#ffffff", "#303030", "#c0c0c0"])));
        assert_eq!(color_scheme(true), "prefer-dark");
        assert_eq!(color_scheme(false), "prefer-light");
    }

    #[test]
    fn writes_the_dark_variant_setting() {
        assert_eq!(
            settings_ini("", true),
            "[Settings]\ngtk-application-prefer-dark-theme=1\n"
        );
        assert_eq!(
            settings_ini("[Settings]\ngtk-icon-theme-name=Papirus\n", false),
            "[Settings]\ngtk-icon-theme-name=Papirus\ngtk-application-prefer-dark-theme=0\n"
        );
        assert_eq!(
            settings_ini(
                "# mine\n[Settings]\ngtk-application-prefer-dark-theme = 0\ngtk-font-name=Sans 10\n",
                true
            ),
            "# mine\n[Settings]\ngtk-application-prefer-dark-theme=1\ngtk-font-name=Sans 10\n"
        );
        assert_eq!(
            settings_ini("[Other]\ngtk-application-prefer-dark-theme=1\n", false),
            "[Other]\ngtk-application-prefer-dark-theme=1\n\n[Settings]\ngtk-application-prefer-dark-theme=0\n"
        );
        assert_eq!(
            settings_ini("[Settings]\ngtk-theme-name=Adwaita\n\n[Other]\nx=1", true),
            "[Settings]\ngtk-theme-name=Adwaita\ngtk-application-prefer-dark-theme=1\n\n[Other]\nx=1\n"
        );
    }

    #[test]
    fn settings_edit_settles_after_one_pass() {
        for text in [
            "",
            "[Settings]\ngtk-icon-theme-name=Papirus\n",
            "[Other]\na=b",
            "[Settings]\ngtk-application-prefer-dark-theme=1\n[Other]\n",
        ] {
            for dark in [true, false] {
                let once = settings_ini(text, dark);
                assert_eq!(settings_ini(&once, dark), once);
            }
        }
        let dark = settings_ini("[Settings]\ngtk-icon-theme-name=Papirus\n", true);
        let light = settings_ini(&dark, false);
        assert_eq!(settings_ini(&light, true), dark);
    }

    #[test]
    fn moves_only_adwaita_between_its_forms() {
        assert_eq!(gtk_theme("'Adwaita'", true, true), Some("Adwaita-dark"));
        assert_eq!(gtk_theme("'Adwaita-dark'", false, true), Some("Adwaita"));
        assert_eq!(gtk_theme("'Adwaita'", false, true), None);
        assert_eq!(gtk_theme("'Adwaita-dark'", true, true), None);
        assert_eq!(gtk_theme("'Adwaita'", true, false), None);
        assert_eq!(gtk_theme("'Adwaita-dark'", true, false), Some("Adwaita"));
        assert_eq!(gtk_theme("'Breeze'", true, true), None);
        assert_eq!(gtk_theme("Arc-Dark", false, true), None);
    }

    #[test]
    fn finds_installed_themes() {
        let scratch = tempfile::Builder::new()
            .prefix("selkies-desktop-apptheme-")
            .tempdir()
            .unwrap();
        let root = scratch.path().to_path_buf();
        let user = root.join("user");
        let system = root.join("system");
        std::fs::create_dir_all(system.join("Adwaita-dark/gtk-3.0")).unwrap();
        std::fs::write(system.join("Adwaita-dark/gtk-3.0/gtk.css"), "").unwrap();
        std::fs::create_dir_all(user.join("Adwaita-dark/gtk-4.0")).unwrap();
        assert!(theme_in(&[user.clone(), system.clone()], "Adwaita-dark"));
        assert!(!theme_in(std::slice::from_ref(&user), "Adwaita-dark"));
        assert!(!theme_in(&[user, system], "Breeze-Dark"));
    }

    #[test]
    fn sets_the_keys_only_when_the_scheme_changes() {
        let wanted = AtomicU8::new(UNSET);
        assert!(ask(&wanted, true));
        assert!(!ask(&wanted, true));
        assert!(ask(&wanted, false));
        assert!(!ask(&wanted, false));
        assert!(ask(&wanted, true));
    }
}
