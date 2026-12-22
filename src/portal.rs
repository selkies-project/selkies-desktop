//! The desktop's Settings portal, which applications that follow the scheme
//! read as they start and listen to while they run.  libadwaita, Qt 6,
//! Chromium and Firefox ask `org.freedesktop.portal.Settings` on the session
//! bus name `org.freedesktop.portal.Desktop` for the `color-scheme` and
//! `accent-color` of `org.freedesktop.appearance`, and a sandboxed GTK reads
//! `org.gnome.desktop.interface color-scheme` there in place of GSettings.
//!
//! xdg-desktop-portal is what usually answers.  The name is taken only where
//! it has no owner and the bus cannot start one on demand
//! (`ListActivatableNames`): an installed portal is not running yet when the
//! session starts, and taking its name would keep it, and the file dialogs it
//! serves, from ever starting.  The name is held allowing replacement, so a
//! portal started later with `--replace` takes it over.
//!
//! Chromium and Electron read the settings only once the portal answers the
//! `version` of `org.freedesktop.portal.FileChooser`, so that interface is
//! served with a version below the one they open their dialogs through, and
//! nothing else.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use zbus::connection::Builder;
use zbus::fdo::RequestNameFlags;
use zbus::object_server::{InterfaceRef, SignalEmitter};
use zbus::{OwnedVariant, Variant};

/// The well-known name of the portal.
const NAME: &str = "org.freedesktop.portal.Desktop";
/// The object the portal interfaces sit on.
const PATH: &str = "/org/freedesktop/portal/desktop";
/// The version of the Settings interface served, the one with `ReadOne`.
const VERSION: u32 = 2;
/// The version of the FileChooser interface answered, below the 3 Chromium
/// opens its file dialogs through the portal at.
const FILE_CHOOSER_VERSION: u32 = 1;
/// The toolkit-neutral namespace of the scheme and the accent.
const APPEARANCE: &str = "org.freedesktop.appearance";
/// The GSettings schema the portal relays for GTK.
const INTERFACE: &str = "org.gnome.desktop.interface";

/// What applications are told of the desktop's looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Appearance {
    /// Whether the scheme is dark.
    pub dark: bool,
    /// The accent color in sRGB, each channel in 0..1.
    pub accent: (f64, f64, f64),
}

/// A namespace, a key in it, and its value.
type Entry = (&'static str, &'static str, Variant<'static>);

/// Every setting an appearance serves, by namespace and key.
///
/// # Arguments
/// * `appearance` - The desktop's looks.
fn settings(appearance: Appearance) -> [Entry; 3] {
    let scheme: u32 = if appearance.dark { 1 } else { 2 };
    [
        (APPEARANCE, "color-scheme", Variant::from(scheme)),
        (APPEARANCE, "accent-color", Variant::from(appearance.accent)),
        (
            INTERFACE,
            "color-scheme",
            Variant::from(crate::apptheme::color_scheme(appearance.dark)),
        ),
    ]
}

/// Whether `ReadAll` was asked for a namespace: an empty list or an empty
/// pattern matches every one, a pattern ending in `*` matches by the prefix
/// before it, and any other pattern matches itself.
///
/// # Arguments
/// * `namespace` - The namespace.
/// * `patterns` - The patterns asked for.
fn namespace_matches(namespace: &str, patterns: &[String]) -> bool {
    patterns.is_empty()
        || patterns.iter().any(|pattern| {
            pattern.is_empty()
                || namespace == pattern
                || pattern
                    .strip_suffix('*')
                    .is_some_and(|prefix| namespace.starts_with(prefix))
        })
}

/// The errors the Settings interface answers with, under the portal's names.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.portal.Error")]
enum PortalError {
    /// A failure of the bus itself.
    #[zbus(error)]
    ZBus(zbus::Error),
    /// The namespace has no such key.
    NotFound(String),
}

/// `org.freedesktop.portal.FileChooser`, with its version alone.
struct FileChooser;

#[zbus::interface(name = "org.freedesktop.portal.FileChooser")]
impl FileChooser {
    /// The interface version.
    #[zbus(property(emits_changed_signal = "const"), name = "version")]
    fn version(&self) -> u32 {
        FILE_CHOOSER_VERSION
    }
}

/// `org.freedesktop.portal.Settings` over the appearance served.
struct Settings {
    /// The appearance, replaced by [`Portal::update`].
    appearance: Arc<Mutex<Appearance>>,
}

impl Settings {
    /// The settings of the current appearance.
    fn current(&self) -> [Entry; 3] {
        settings(*self.appearance.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The value of a key.
    ///
    /// # Arguments
    /// * `namespace` - The key's namespace.
    /// * `key` - The key.
    ///
    /// # Errors
    /// The portal's `NotFound` when it is not served.
    fn lookup(&self, namespace: &str, key: &str) -> Result<Variant<'static>, PortalError> {
        self.current()
            .into_iter()
            .find(|(ns, k, _)| *ns == namespace && *k == key)
            .map(|(_, _, value)| value)
            .ok_or_else(|| PortalError::NotFound(format!("Requested setting {namespace}.{key} not found")))
    }
}

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl Settings {
    /// The interface version.
    #[zbus(property(emits_changed_signal = "const"), name = "version")]
    fn version(&self) -> u32 {
        VERSION
    }

    /// Every setting of the namespaces the patterns match.
    fn read_all(
        &self,
        namespaces: Vec<String>,
    ) -> Result<HashMap<String, HashMap<String, OwnedVariant>>, PortalError> {
        let mut all: HashMap<String, HashMap<String, OwnedVariant>> = HashMap::new();
        for (namespace, key, value) in self.current() {
            if namespace_matches(namespace, &namespaces) {
                all.entry(namespace.to_string())
                    .or_default()
                    .insert(key.to_string(), value.try_into_owned()?);
            }
        }
        Ok(all)
    }

    /// The value of one setting.
    fn read_one(&self, namespace: &str, key: &str) -> Result<OwnedVariant, PortalError> {
        Ok(self.lookup(namespace, key)?.try_into_owned()?)
    }

    /// The value of one setting wrapped in a second variant, as the
    /// deprecated version 1 method returns it.
    fn read(&self, namespace: &str, key: &str) -> Result<OwnedVariant, PortalError> {
        let value = self.lookup(namespace, key)?;
        Ok(Variant::Variant(Box::new(value)).try_into_owned()?)
    }

    /// A setting took a new value.
    #[zbus(signal)]
    async fn setting_changed(
        emitter: &SignalEmitter<'_>,
        namespace: &str,
        key: &str,
        value: Variant<'_>,
    ) -> zbus::Result<()>;
}

/// The Settings portal on the session bus, served while this value lives.
pub struct Portal {
    /// The served interface, which holds the connection and with it the name.
    interface: InterfaceRef<Settings>,
    /// The appearance the interface reads.
    appearance: Arc<Mutex<Appearance>>,
}

impl Portal {
    /// Serves the portal on the session bus.
    ///
    /// # Arguments
    /// * `appearance` - The appearance to serve first.
    ///
    /// # Errors
    /// There is no session bus, another portal holds the name, or the bus
    /// can start one.
    pub fn start(appearance: Appearance) -> zbus::Result<Portal> {
        Portal::serve(Builder::session(), appearance)
    }

    /// Serves the portal on the bus a builder connects to.
    ///
    /// # Arguments
    /// * `builder` - The connection to make.
    /// * `appearance` - The appearance to serve first.
    ///
    /// # Errors
    /// The connection's failure, [`zbus::Error::NameTaken`] when the name has
    /// an owner, or [`zbus::Error::Failure`] when the bus can start one.
    fn serve(builder: Builder<'_>, appearance: Appearance) -> zbus::Result<Portal> {
        let appearance = Arc::new(Mutex::new(appearance));
        let served = Settings {
            appearance: appearance.clone(),
        };
        zbus::block_on(async {
            let connection = builder
                .serve_at(PATH, served)
                .serve_at(PATH, FileChooser)
                .build()
                .await?;
            let activatable = zbus::fdo::DBusProxy::new(&connection)
                .await?
                .list_activatable_names()
                .await?;
            if activatable.iter().any(|name| name.as_str() == NAME) {
                return Err(zbus::Error::Failure(
                    "the bus starts the installed portal on demand".to_string(),
                ));
            }
            connection
                .request_name_with_flags(
                    NAME,
                    RequestNameFlags::DO_NOT_QUEUE | RequestNameFlags::ALLOW_REPLACEMENT,
                )
                .await?;
            Ok(Portal {
                interface: connection.object_server().interface(PATH).await?,
                appearance,
            })
        })
    }

    /// Serves a new appearance and signals every setting that changed.
    ///
    /// # Arguments
    /// * `appearance` - The desktop's looks now.
    ///
    /// # Errors
    /// A signal could not be sent.
    pub fn update(&self, appearance: Appearance) -> zbus::Result<()> {
        let before = std::mem::replace(
            &mut *self.appearance.lock().unwrap_or_else(PoisonError::into_inner),
            appearance,
        );
        let before = settings(before);
        zbus::block_on(async {
            for entry in settings(appearance) {
                if !before.contains(&entry) {
                    let (namespace, key, value) = entry;
                    self.interface.setting_changed(namespace, key, value).await?;
                }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::BufRead;
    use std::process::{Child, Command, Stdio};

    use zbus::export::futures_core::Stream;
    use zbus::{Connection, MatchRule, Message, MessageStream};

    const SETTINGS: &str = "org.freedesktop.portal.Settings";
    const CHOOSER: &str = "org.freedesktop.portal.FileChooser";

    fn looks(dark: bool) -> Appearance {
        Appearance {
            dark,
            accent: (1.0, 0.0, 0.5),
        }
    }

    /// A private session bus, ended with the test, that starts only the
    /// services it is given, so the host's portal never answers.
    struct Bus {
        daemon: Child,
        address: String,
        _services: tempfile::TempDir,
    }

    impl Bus {
        /// Starts a bus, or nothing where there is no `dbus-daemon`.
        ///
        /// # Arguments
        /// * `names` - The names it can start on demand.
        fn start(names: &[&str]) -> Option<Bus> {
            let services = tempfile::tempdir().unwrap();
            let dir = services.path().display();
            for name in names {
                std::fs::write(
                    services.path().join(format!("{name}.service")),
                    format!("[D-BUS Service]\nName={name}\nExec=/bin/false\n"),
                )
                .unwrap();
            }
            let config = services.path().join("session.conf");
            std::fs::write(
                &config,
                format!(
                    "<busconfig><type>session</type><listen>unix:tmpdir={dir}</listen>\
                     <servicedir>{dir}</servicedir><policy context=\"default\">\
                     <allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/>\
                     <allow own=\"*\"/></policy></busconfig>"
                ),
            )
            .unwrap();
            let Ok(mut daemon) = Command::new("dbus-daemon")
                .arg(format!("--config-file={}", config.display()))
                .args(["--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()
            else {
                eprintln!("skipped: no dbus-daemon");
                return None;
            };
            let mut address = String::new();
            std::io::BufReader::new(daemon.stdout.take().unwrap())
                .read_line(&mut address)
                .unwrap();
            Some(Bus {
                daemon,
                address: address.trim().to_string(),
                _services: services,
            })
        }

        fn builder(&self) -> Builder<'static> {
            Builder::address(self.address.as_str())
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    fn call<B>(client: &Connection, interface: &str, method: &str, body: &B) -> zbus::Result<Message>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        zbus::block_on(client.call_method(Some(NAME), PATH, Some(interface), method, body))
    }

    fn value(reply: zbus::Result<Message>) -> OwnedVariant {
        reply.unwrap().body().deserialize().unwrap()
    }

    #[test]
    fn serves_the_scheme_in_both_namespaces() {
        let dark = settings(looks(true));
        assert!(dark.contains(&(APPEARANCE, "color-scheme", Variant::U32(1))));
        assert!(dark.contains(&(APPEARANCE, "accent-color", Variant::from((1.0, 0.0, 0.5)))));
        assert!(dark.contains(&(INTERFACE, "color-scheme", Variant::from("prefer-dark"))));
        let light = settings(looks(false));
        assert!(light.contains(&(APPEARANCE, "color-scheme", Variant::U32(2))));
        assert!(light.contains(&(INTERFACE, "color-scheme", Variant::from("prefer-light"))));
    }

    #[test]
    fn matches_namespaces_as_the_portal_does() {
        let patterns = |list: &[&str]| list.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        for list in [
            &[][..],
            &[""],
            &["org.freedesktop.*"],
            &["org.gnome.*", APPEARANCE],
        ] {
            assert!(namespace_matches(APPEARANCE, &patterns(list)), "{list:?}");
        }
        for list in [&["org.gnome.*"][..], &["org.freedesktop"]] {
            assert!(!namespace_matches(APPEARANCE, &patterns(list)), "{list:?}");
        }
    }

    #[test]
    fn leaves_the_name_to_an_installed_portal() {
        let Some(bus) = Bus::start(&[NAME]) else {
            return;
        };
        assert!(matches!(
            Portal::serve(bus.builder(), looks(true)),
            Err(zbus::Error::Failure(_))
        ));
        let owned = zbus::block_on(async {
            let client = bus.builder().build().await?;
            let bus = zbus::fdo::DBusProxy::new(&client).await?;
            Ok::<_, zbus::Error>(bus.name_has_owner(NAME.try_into()?).await?)
        });
        assert!(!owned.unwrap());
    }

    #[test]
    fn leaves_the_name_to_a_running_portal() {
        let Some(bus) = Bus::start(&[]) else {
            return;
        };
        let _running = Portal::serve(bus.builder(), looks(true)).unwrap();
        assert!(matches!(
            Portal::serve(bus.builder(), looks(false)),
            Err(zbus::Error::NameTaken)
        ));
    }

    #[test]
    fn answers_reads() {
        let Some(bus) = Bus::start(&[]) else {
            return;
        };
        let _portal = Portal::serve(bus.builder(), looks(true)).unwrap();
        let client = zbus::block_on(bus.builder().build()).unwrap();
        let scheme = (APPEARANCE, "color-scheme");
        assert_eq!(
            *value(call(&client, SETTINGS, "ReadOne", &scheme)),
            Variant::U32(1)
        );
        assert_eq!(
            *value(call(&client, SETTINGS, "Read", &scheme)),
            Variant::Variant(Box::new(Variant::U32(1)))
        );
        let all: HashMap<String, HashMap<String, OwnedVariant>> =
            call(&client, SETTINGS, "ReadAll", &(vec!["org.freedesktop.*"],))
                .unwrap()
                .body()
                .deserialize()
                .unwrap();
        assert_eq!(all.keys().collect::<Vec<_>>(), [APPEARANCE]);
        assert_eq!(all[APPEARANCE].len(), 2);
        let missing = call(&client, SETTINGS, "ReadOne", &(APPEARANCE, "missing"));
        assert!(matches!(
            missing.unwrap_err(),
            zbus::Error::MethodError(name, _, _)
                if name.as_str() == "org.freedesktop.portal.Error.NotFound"
        ));
        for (interface, version) in [(SETTINGS, VERSION), (CHOOSER, FILE_CHOOSER_VERSION)] {
            let get = call(
                &client,
                "org.freedesktop.DBus.Properties",
                "Get",
                &(interface, "version"),
            );
            assert_eq!(*value(get), Variant::U32(version), "{interface}");
        }
    }

    #[test]
    fn signals_what_changed() {
        let Some(bus) = Bus::start(&[]) else {
            return;
        };
        let portal = Portal::serve(bus.builder(), looks(true)).unwrap();
        let client = zbus::block_on(bus.builder().build()).unwrap();
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(SETTINGS)
            .member("SettingChanged")
            .build()
            .unwrap();
        let mut stream = zbus::block_on(MessageStream::for_match_rule(rule, &client, None)).unwrap();
        portal.update(looks(false)).unwrap();
        portal.update(looks(false)).unwrap();
        let mut accented = looks(false);
        accented.accent.0 = 0.25;
        portal.update(accented).unwrap();
        let changed: Vec<(String, String, OwnedVariant)> = (0..3)
            .map(|_| {
                let next = std::future::poll_fn(|cx| std::pin::Pin::new(&mut stream).poll_next(cx));
                let message = zbus::block_on(next).unwrap().unwrap();
                message.body().deserialize().unwrap()
            })
            .collect();
        let expected = [
            (APPEARANCE, "color-scheme", Variant::U32(2)),
            (INTERFACE, "color-scheme", Variant::from("prefer-light")),
            (APPEARANCE, "accent-color", Variant::from((0.25, 0.0, 0.5))),
        ];
        for ((namespace, key, value), wanted) in changed.iter().zip(&expected) {
            assert_eq!((namespace.as_str(), key.as_str()), (wanted.0, wanted.1));
            assert_eq!(**value, wanted.2);
        }
    }
}
