//! An X server and an application with a tray icon for the tests, which run
//! the tray host and the whole program against a real display.  The unit
//! tests of `src/tray.rs` and `tests/session.rs` share this file.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// How long anything asked of another process may take before a test fails.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// A display of its own, which ends with the value.
pub struct XServer {
    child: Child,
    /// Its name, as `DISPLAY` holds it.
    pub display: String,
}

impl XServer {
    /// Starts Xvfb on a display number it finds free.
    ///
    /// # Returns
    /// The display, or `None` where Xvfb is not installed, for a test to be
    /// skipped; `SELKIES_DESKTOP_X11_TESTS=required` makes that a failure.
    pub fn start() -> Option<XServer> {
        let spawned = Command::new("Xvfb")
            .args([
                "-displayfd",
                "1",
                "-screen",
                "0",
                "1280x720x24",
                "-nolisten",
                "tcp",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                let required = std::env::var("SELKIES_DESKTOP_X11_TESTS").is_ok_and(|v| v == "required");
                assert!(!required, "Xvfb does not start: {error}");
                eprintln!("skipped: Xvfb does not start: {error}");
                return None;
            }
        };
        let mut number = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut number)
            .unwrap();
        let number = number.trim();
        assert!(!number.is_empty(), "Xvfb ended without a display");
        Some(XServer {
            child,
            display: format!(":{number}"),
        })
    }

    /// Ends the server, its clients' connections with it.
    pub fn stop(&mut self) {
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGTERM);
        }
        let _ = self.child.wait();
    }
}

impl Drop for XServer {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            self.stop();
        }
    }
}

/// Asks until the answer is there.
///
/// # Arguments
/// * `what` - What is waited for, for the failure's message.
/// * `ask` - Looks once.
pub fn wait_for<T>(what: &str, mut ask: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(answer) = ask() {
            return answer;
        }
        assert!(Instant::now() < deadline, "no {what} in {PATIENCE:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// An application on the display, with the windows it makes.
pub struct App {
    pub conn: RustConnection,
    pub root: xproto::Window,
}

impl App {
    /// Connects to a display.
    pub fn new(display: &str) -> App {
        let (conn, screen) = RustConnection::connect(Some(display)).unwrap();
        let root = conn.setup().roots[screen].root;
        App { conn, root }
    }

    /// Makes an icon's window, 10 by 10 pixels and not mapped.
    pub fn icon(&self) -> xproto::Window {
        let window = self.conn.generate_id().unwrap();
        self.conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                self.root,
                0,
                0,
                10,
                10,
                0,
                xproto::WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &xproto::CreateWindowAux::new(),
            )
            .unwrap();
        self.sync();
        window
    }

    /// The atom of a name.
    pub fn atom(&self, name: &str) -> xproto::Atom {
        self.conn
            .intern_atom(false, name.as_bytes())
            .unwrap()
            .reply()
            .unwrap()
            .atom
    }

    /// The window that holds the tray's selection, or `NONE`.
    pub fn tray_manager(&self) -> xproto::Window {
        self.conn
            .get_selection_owner(self.atom("_NET_SYSTEM_TRAY_S0"))
            .unwrap()
            .reply()
            .unwrap()
            .owner
    }

    /// Asks the tray to dock a window, as the system tray protocol has it.
    pub fn ask_to_dock(&self, icon: xproto::Window) {
        let manager = self.tray_manager();
        assert_ne!(manager, x11rb::NONE, "no tray on the display");
        let request = xproto::ClientMessageEvent::new(
            32,
            manager,
            self.atom("_NET_SYSTEM_TRAY_OPCODE"),
            [x11rb::CURRENT_TIME, 0, icon, 0, 0],
        );
        self.conn
            .send_event(false, manager, xproto::EventMask::NO_EVENT, request)
            .unwrap();
        self.sync();
    }

    /// What tells of the connection that made a tray's strip: the strip's
    /// color map, which goes as the server has done all that a closed
    /// connection asks of it.
    pub fn connection_of(&self, strip: xproto::Window) -> xproto::Colormap {
        let attributes = self.conn.get_window_attributes(strip).unwrap();
        attributes.reply().unwrap().colormap
    }

    /// Waits until a connection is closed.
    pub fn closed(&self, connection: xproto::Colormap) {
        wait_for("end of the connection", || {
            let colors = self.conn.query_colors(connection, &[0]).unwrap().reply();
            colors.is_err().then_some(())
        });
    }

    /// Waits until the server did all that was asked of it.
    pub fn sync(&self) {
        self.conn.sync().unwrap();
    }

    /// A window's parent.
    pub fn parent(&self, window: xproto::Window) -> xproto::Window {
        self.conn.query_tree(window).unwrap().reply().unwrap().parent
    }

    /// Whether a window shows: it and all it is in are mapped.
    pub fn shows(&self, window: xproto::Window) -> bool {
        let attributes = self.conn.get_window_attributes(window).unwrap().reply();
        attributes.is_ok_and(|a| a.map_state == xproto::MapState::VIEWABLE)
    }

    /// Where a window is on the screen, and its size: x, y, width, height.
    pub fn place(&self, window: xproto::Window) -> (i32, i32, i32, i32) {
        let size = self.conn.get_geometry(window).unwrap().reply().unwrap();
        let at = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)
            .unwrap()
            .reply()
            .unwrap();
        (
            at.dst_x as i32,
            at.dst_y as i32,
            size.width as i32,
            size.height as i32,
        )
    }
}
