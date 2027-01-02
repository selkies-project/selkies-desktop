//! The program as a user's session runs it: its command line, and the whole
//! of it on an X display, where its windows, its tray, and the commands a
//! second one sends are what an application and a user meet.

mod support;

use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};

use support::{App, XServer, wait_for};
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::wrapper::ConnectionExt as _;

/// The program in a home of its own, without the session of whoever runs
/// the tests.
fn program(home: &Path, display: Option<&str>) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_selkies-desktop"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", home)
        .stdin(Stdio::null());
    if let Some(path) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", path);
    }
    if let Some(display) = display {
        command.env("DISPLAY", display);
    }
    command
}

/// Runs the program with arguments to its end.
fn run(home: &Path, display: Option<&str>, args: &[&str]) -> Output {
    program(home, display).args(args).output().unwrap()
}

/// A running desktop, ended with the value where a test did not.
struct Session {
    child: Child,
}

impl Session {
    /// Starts the desktop and waits for its bar.
    fn start(home: &Path, display: &str, app: &App) -> (Session, xproto::Window) {
        let child = program(home, Some(display)).spawn().unwrap();
        let session = Session { child };
        let bar = wait_for("bar", || bar(app).filter(|w| app.shows(*w)));
        wait_for("tray", || (app.tray_manager() != x11rb::NONE).then_some(()));
        (session, bar)
    }

    /// Waits for the desktop to end.
    fn end(&mut self) -> ExitStatus {
        wait_for("end of the desktop", || self.child.try_wait().unwrap())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The desktop's bar: the window on the root that says it is a dock.
fn bar(app: &App) -> Option<xproto::Window> {
    let kind = app.atom("_NET_WM_WINDOW_TYPE");
    let dock = app.atom("_NET_WM_WINDOW_TYPE_DOCK");
    let windows = app.conn.query_tree(app.root).unwrap().reply().unwrap().children;
    windows.into_iter().find(|window| {
        let types = app
            .conn
            .get_property(false, *window, kind, xproto::AtomEnum::ATOM, 0, 8)
            .unwrap()
            .reply();
        types.is_ok_and(|r| r.value32().is_some_and(|mut v| v.any(|t| t == dock)))
    })
}

/// What is asked wrongly, or of a desktop that does not run, says so and
/// fails, as a key binding's log or a script has nothing else to go by.
#[test]
fn a_command_that_cannot_be_carried_out_fails() {
    let home = tempfile::tempdir().unwrap();
    let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
    for (args, code, says) in [
        (&["--dance"][..], 2, "unknown argument --dance"),
        (&["--toggle-menu"], 1, "no running desktop"),
        (&["--files", "/"], 1, "no running desktop"),
        (
            &["--lookup-icon", "no-such-icon"],
            1,
            "no icon named no-such-icon",
        ),
        (
            &[],
            1,
            "no Wayland layer shell compositor or X11 display available",
        ),
    ] {
        let output = run(home.path(), None, args);
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        assert!(
            text(&output.stderr).contains(says),
            "{args:?}: {}",
            text(&output.stderr)
        );
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    let help = run(home.path(), None, &["--help"]);
    assert!(help.status.success());
    assert!(text(&help.stdout).starts_with("Usage: selkies-desktop"));
}

/// The icon a name resolves to is printed by its path, from the user's own
/// icons too.
#[test]
fn an_icon_is_looked_up_by_name() {
    let home = tempfile::tempdir().unwrap();
    let icons = home.path().join(".local/share/icons/hicolor/48x48/apps");
    std::fs::create_dir_all(&icons).unwrap();
    let icon = icons.join("of-the-test.png");
    std::fs::write(&icon, b"").unwrap();
    let output = run(home.path(), None, &["--lookup-icon", "of-the-test"]);
    assert!(output.status.success());
    assert_eq!(output.stdout, format!("{}\n", icon.display()).as_bytes());
}

/// An icon that is docked shows within the bar at the display's scale, and
/// goes back to its application when the desktop is told to quit, which ends
/// it in order: with success, and its socket gone.
#[test]
fn an_icon_is_shown_in_the_bar_until_the_desktop_quits() {
    for (scale, dpi) in [(1, "96"), (2, "192")] {
        let Some(server) = XServer::start() else {
            return;
        };
        let app = App::new(&server.display);
        app.conn
            .change_property8(
                xproto::PropMode::REPLACE,
                app.root,
                xproto::AtomEnum::RESOURCE_MANAGER,
                xproto::AtomEnum::STRING,
                format!("Xft.dpi:\t{dpi}\n").as_bytes(),
            )
            .unwrap();
        app.sync();
        let home = tempfile::tempdir().unwrap();
        let (mut session, bar) = Session::start(home.path(), &server.display, &app);
        let icon = app.icon();
        app.ask_to_dock(icon);
        wait_for("icon on the screen", || app.shows(icon).then_some(()));
        let (bar_x, _, bar_w, _) = app.place(bar);
        let (x, y, w, h) = app.place(icon);
        assert!(
            x > bar_x + bar_w / 2 && x + w <= bar_x + bar_w,
            "{x} of {bar_x}+{bar_w}"
        );
        assert!(y >= 720 - 60 * scale && y + h <= 720, "{y}+{h} at scale {scale}");
        assert!(
            w == h && (20 * scale..=40 * scale).contains(&w),
            "{w} at scale {scale}"
        );

        let connection = app.connection_of(app.parent(icon));
        let sent = run(home.path(), Some(&server.display), &["--quit"]);
        assert!(sent.status.success(), "{}", String::from_utf8_lossy(&sent.stderr));
        assert!(session.end().success());
        app.closed(connection);
        assert_eq!(app.parent(icon), app.root);
        assert!(!app.shows(icon), "the icon is not left on the bare screen");
        let left: Vec<_> = std::fs::read_dir(home.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().ends_with(".sock"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }
}

/// A command reaches the running desktop: it opens a window of the file
/// manager on the folder named, one relative to where the command ran.
#[test]
fn a_folder_named_by_a_command_opens() {
    let Some(server) = XServer::start() else {
        return;
    };
    let app = App::new(&server.display);
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("of the test")).unwrap();
    let (_session, _) = Session::start(home.path(), &server.display, &app);
    let sent = program(home.path(), Some(&server.display))
        .current_dir(home.path())
        .args(["--files", "of the test"])
        .output()
        .unwrap();
    assert!(sent.status.success(), "{}", String::from_utf8_lossy(&sent.stderr));
    let name = app.atom("_NET_WM_NAME");
    wait_for("window of the folder", || {
        let windows = app.conn.query_tree(app.root).unwrap().reply().unwrap().children;
        windows.into_iter().find(|window| {
            let title = app
                .conn
                .get_property(false, *window, name, xproto::AtomEnum::ANY, 0, 256)
                .unwrap()
                .reply();
            title.is_ok_and(|t| String::from_utf8_lossy(&t.value).contains("of the test"))
        })
    });
}

/// The end of the display ends the desktop, with a failure for whoever
/// supervises it, rather than leave it running on nothing.
#[test]
fn the_end_of_the_display_ends_the_desktop() {
    let Some(mut server) = XServer::start() else {
        return;
    };
    let app = App::new(&server.display);
    let home = tempfile::tempdir().unwrap();
    let (mut session, _) = Session::start(home.path(), &server.display, &app);
    server.stop();
    assert_eq!(session.end().code(), Some(1));
}
