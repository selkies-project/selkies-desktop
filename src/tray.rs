//! The system tray: a host for XEmbed icons, the protocol the applications
//! that park an icon beside the clock still speak.  The host owns the
//! `_NET_SYSTEM_TRAY_S<n>` selection on the X display of the session, which
//! under labwc is XWayland, and reparents each docked icon window into a
//! small override-redirect window placed over the bar's tray strip.  The X
//! server paints and delivers input to the icons itself: under openbox the
//! strip sits above the dock window, under labwc XWayland shows it above
//! the panel layer, so no pixels are copied and the icons' own menus open
//! where they expect.

use std::os::fd::{AsFd, AsRawFd, RawFd};

use x11rb::connection::Connection as _;
use x11rb::protocol::ErrorKind;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::geom::Rect;

/// Opcode of a dock request in a tray client message.
const SYSTEM_TRAY_REQUEST_DOCK: u32 = 0;
/// The XEmbed message telling an icon it was embedded.
const XEMBED_EMBEDDED_NOTIFY: u32 = 0;
/// Space between icons, in logical pixels, as the bar leaves it.
const GAP: i32 = 4;

x11rb::atom_manager! {
    pub TrayAtoms: TrayAtomsCookie {
        MANAGER,
        _NET_SYSTEM_TRAY_OPCODE,
        _NET_SYSTEM_TRAY_ORIENTATION,
        _NET_SYSTEM_TRAY_VISUAL,
        _XEMBED,
        _XEMBED_INFO,
    }
}

/// The tray host.
pub struct Tray {
    conn: RustConnection,
    root: xproto::Window,
    manager: xproto::Window,
    holder: xproto::Window,
    atoms: TrayAtoms,
    selection: xproto::Atom,
    icons: Vec<xproto::Window>,
    /// Where the strip is, in physical root coordinates, when shown.
    slot: Option<Rect>,
    /// Side of an icon in physical pixels.
    icon_size: i32,
    /// Space between icons in physical pixels.
    gap: i32,
    mapped: bool,
    /// Whether icons came or went since the strip was last arranged.
    changed: bool,
}

/// What the strip's window hears of.  Where its icons stand and how large
/// they are is for the strip alone: whoever wants to move or size one, the
/// application, or a window manager that still has a request from before the
/// icon was docked, has the server ask the strip instead.
fn holder_events() -> xproto::EventMask {
    xproto::EventMask::SUBSTRUCTURE_NOTIFY
        | xproto::EventMask::SUBSTRUCTURE_REDIRECT
        | xproto::EventMask::STRUCTURE_NOTIFY
}

impl Tray {
    /// Connects to the X display and takes the tray selection.
    ///
    /// # Arguments
    /// * `display` - The display's name, or `None` for the one `DISPLAY` names.
    ///
    /// # Returns
    /// The host, or `None` when there is no X display, the selection is
    /// already owned, or the setup failed.
    pub fn new(display: Option<&str>) -> Option<Tray> {
        let (conn, screen_num) = RustConnection::connect(display).ok()?;
        let setup = conn.setup().clone();
        let screen = &setup.roots[screen_num];
        let root = screen.root;
        let atoms = TrayAtoms::new(&conn).ok()?.reply().ok()?;
        let selection = conn
            .intern_atom(false, format!("_NET_SYSTEM_TRAY_S{screen_num}").as_bytes())
            .ok()?
            .reply()
            .ok()?
            .atom;
        if conn.get_selection_owner(selection).ok()?.reply().ok()?.owner != x11rb::NONE {
            return None;
        }
        let argb = screen
            .allowed_depths
            .iter()
            .find(|d| d.depth == 32)
            .and_then(|d| d.visuals.first())
            .map(|v| v.visual_id);
        let manager = conn.generate_id().ok()?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            manager,
            root,
            -1,
            -1,
            1,
            1,
            0,
            xproto::WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &xproto::CreateWindowAux::new().override_redirect(1),
        )
        .ok()?;
        let holder = conn.generate_id().ok()?;
        match argb {
            Some(visual) => {
                let colormap = conn.generate_id().ok()?;
                conn.create_colormap(xproto::ColormapAlloc::NONE, colormap, root, visual)
                    .ok()?;
                conn.create_window(
                    32,
                    holder,
                    root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    xproto::WindowClass::INPUT_OUTPUT,
                    visual,
                    &xproto::CreateWindowAux::new()
                        .override_redirect(1)
                        .background_pixel(0)
                        .border_pixel(0)
                        .colormap(colormap)
                        .event_mask(holder_events()),
                )
                .ok()?;
            }
            None => {
                conn.create_window(
                    x11rb::COPY_DEPTH_FROM_PARENT,
                    holder,
                    root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    xproto::WindowClass::INPUT_OUTPUT,
                    screen.root_visual,
                    &xproto::CreateWindowAux::new()
                        .override_redirect(1)
                        .background_pixel(screen.black_pixel)
                        .event_mask(holder_events()),
                )
                .ok()?;
            }
        }
        let _ = conn.change_property32(
            xproto::PropMode::REPLACE,
            manager,
            atoms._NET_SYSTEM_TRAY_ORIENTATION,
            xproto::AtomEnum::CARDINAL,
            &[0],
        );
        let _ = conn.change_property32(
            xproto::PropMode::REPLACE,
            manager,
            atoms._NET_SYSTEM_TRAY_VISUAL,
            xproto::AtomEnum::VISUALID,
            &[argb.unwrap_or(screen.root_visual)],
        );
        conn.set_selection_owner(manager, selection, x11rb::CURRENT_TIME)
            .ok()?;
        if conn.get_selection_owner(selection).ok()?.reply().ok()?.owner != manager {
            return None;
        }
        let announce = xproto::ClientMessageEvent::new(
            32,
            root,
            atoms.MANAGER,
            [x11rb::CURRENT_TIME, selection, manager, 0, 0],
        );
        let _ = conn.send_event(false, root, xproto::EventMask::STRUCTURE_NOTIFY, announce);
        conn.flush().ok()?;
        Some(Tray {
            conn,
            root,
            manager,
            holder,
            atoms,
            selection,
            icons: Vec::new(),
            slot: None,
            icon_size: 22,
            gap: GAP,
            mapped: false,
            changed: false,
        })
    }

    /// The descriptor to poll for readability.
    pub fn fd(&self) -> RawFd {
        self.conn.stream().as_fd().as_raw_fd()
    }

    /// Icons docked at the moment.
    pub fn count(&self) -> usize {
        self.icons.len()
    }

    /// Handles the events that arrived: dock requests and icons going away.
    /// The strip is arranged again whenever an icon came or went, even when
    /// one replaced another within the batch, which is how Steam docks: it
    /// drops its first icon window and docks a fresh one at once.
    ///
    /// # Returns
    /// Whether the number of icons changed.
    ///
    /// # Errors
    /// The display is gone, and the icons with it.  Its descriptor stays
    /// readable from then on, so the host is of no more use.
    pub fn dispatch(&mut self) -> Result<bool, String> {
        let before = self.icons.len();
        self.changed = false;
        while let Some(event) = self.conn.poll_for_event().map_err(|e| format!("{e}"))? {
            match event {
                XEvent::ClientMessage(e)
                    if e.window == self.manager && e.type_ == self.atoms._NET_SYSTEM_TRAY_OPCODE =>
                {
                    let data = e.data.as_data32();
                    if data[1] == SYSTEM_TRAY_REQUEST_DOCK && data[2] != x11rb::NONE {
                        self.dock(data[2]);
                    }
                }
                XEvent::ConfigureRequest(e) if e.parent == self.holder => self.refuse_place(e.window),
                XEvent::MapRequest(e) if e.parent == self.holder => {
                    let _ = self.conn.map_window(e.window);
                }
                XEvent::DestroyNotify(e) => self.forget(e.window),
                XEvent::Error(e) if e.error_kind == ErrorKind::Window => self.forget(e.bad_value),
                XEvent::ReparentNotify(e) if e.parent != self.holder => {
                    let _ = self.conn.change_save_set(xproto::SetMode::DELETE, e.window);
                    self.forget(e.window);
                }
                XEvent::SelectionClear(e) if e.selection == self.selection => {
                    self.icons.clear();
                    self.changed = true;
                }
                _ => {}
            }
        }
        if self.changed {
            self.changed = false;
            self.arrange();
        }
        let _ = self.conn.flush();
        Ok(self.icons.len() != before)
    }

    /// Embeds an icon window.  Whether it still exists shows only in the
    /// server's answer: an application may have dropped it since it asked,
    /// and `dispatch` forgets it once that error comes.
    fn dock(&mut self, icon: xproto::Window) {
        if self.icons.contains(&icon) {
            return;
        }
        let _ = self.conn.change_window_attributes(
            icon,
            &xproto::ChangeWindowAttributesAux::new().event_mask(xproto::EventMask::STRUCTURE_NOTIFY),
        );
        let _ = self.conn.change_save_set(xproto::SetMode::INSERT, icon);
        let _ = self.conn.reparent_window(icon, self.holder, 0, 0);
        let notify = xproto::ClientMessageEvent::new(
            32,
            icon,
            self.atoms._XEMBED,
            [x11rb::CURRENT_TIME, XEMBED_EMBEDDED_NOTIFY, 0, self.holder, 0],
        );
        let _ = self
            .conn
            .send_event(false, icon, xproto::EventMask::NO_EVENT, notify);
        let _ = self.conn.map_window(icon);
        self.icons.push(icon);
        self.changed = true;
    }

    /// Drops an icon that went away.
    fn forget(&mut self, window: xproto::Window) {
        if let Some(index) = self.icons.iter().position(|w| *w == window) {
            self.icons.remove(index);
            self.changed = true;
        }
    }

    /// Places the strip over the bar.
    ///
    /// # Arguments
    /// * `slot` - The strip in physical root coordinates, or `None` to hide it.
    /// * `icon_size` - Side of an icon in logical pixels.
    /// * `scale` - Physical pixels in a logical one.
    pub fn place(&mut self, slot: Option<Rect>, icon_size: i32, scale: i32) {
        self.slot = slot;
        self.icon_size = (icon_size * scale).max(8);
        self.gap = GAP * scale;
        self.arrange();
        let _ = self.conn.flush();
    }

    /// Where an icon stands in the strip, once one is placed.
    ///
    /// # Arguments
    /// * `index` - The icon's number in the strip, from the left.
    fn place_of(&self, index: usize) -> Option<Rect> {
        let size = self.icon_size;
        self.slot.map(|slot| {
            let x = self.gap + index as i32 * (size + self.gap);
            Rect::new(x, (slot.h - size) / 2, size, size)
        })
    }

    /// Answers an icon that asked for another place or size with the one it
    /// has, as a window manager does, since some wait for an answer.
    fn refuse_place(&self, icon: xproto::Window) {
        let index = self.icons.iter().position(|w| *w == icon);
        let Some((slot, at)) = self.slot.zip(index.and_then(|i| self.place_of(i))) else {
            return;
        };
        let stays = xproto::ConfigureNotifyEvent {
            response_type: xproto::CONFIGURE_NOTIFY_EVENT,
            sequence: 0,
            event: icon,
            window: icon,
            above_sibling: x11rb::NONE,
            x: (slot.x + at.x) as i16,
            y: (slot.y + at.y) as i16,
            width: at.w as u16,
            height: at.h as u16,
            border_width: 0,
            override_redirect: false,
        };
        let _ = self
            .conn
            .send_event(false, icon, xproto::EventMask::STRUCTURE_NOTIFY, stays);
    }

    /// Lays the icons out in the strip and shows or hides it.
    fn arrange(&mut self) {
        let Some(slot) = self.slot.filter(|_| !self.icons.is_empty()) else {
            if self.mapped {
                let _ = self.conn.unmap_window(self.holder);
                self.mapped = false;
            }
            return;
        };
        let _ = self.conn.configure_window(
            self.holder,
            &xproto::ConfigureWindowAux::new()
                .x(slot.x)
                .y(slot.y)
                .width(slot.w.max(1) as u32)
                .height(slot.h.max(1) as u32)
                .stack_mode(xproto::StackMode::ABOVE),
        );
        for (i, icon) in self.icons.iter().enumerate() {
            let Some(at) = self.place_of(i) else {
                return;
            };
            let _ = self.conn.configure_window(
                *icon,
                &xproto::ConfigureWindowAux::new()
                    .x(at.x)
                    .y(at.y)
                    .width(at.w as u32)
                    .height(at.h as u32),
            );
        }
        if !self.mapped {
            let _ = self.conn.map_window(self.holder);
            self.mapped = true;
        }
    }
}

impl Drop for Tray {
    /// Hands back the icons still in the strip, which its end would destroy.
    /// They leave the save set, whose windows the server maps as the
    /// connection closes, and would put on the bare screen.  The selection
    /// goes with the window that holds it, and stays where another tray took it.
    /// All of it is waited for: a server that finds a connection closed as it
    /// writes to it leaves what the connection still asked for undone.
    fn drop(&mut self) {
        let docked = self
            .conn
            .query_tree(self.holder)
            .ok()
            .and_then(|c| c.reply().ok());
        for icon in docked.map(|tree| tree.children).unwrap_or_default() {
            let _ = self.conn.unmap_window(icon);
            let _ = self.conn.reparent_window(icon, self.root, 0, 0);
            let _ = self.conn.change_save_set(xproto::SetMode::DELETE, icon);
        }
        let _ = self.conn.destroy_window(self.holder);
        let _ = self.conn.destroy_window(self.manager);
        let _ = self.conn.sync();
    }
}

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
pub mod support;

#[cfg(test)]
mod tests {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{self, ConnectionExt as _};

    use super::Tray;
    use super::support::{App, XServer, wait_for};
    use crate::geom::Rect;

    /// A display, the tray on it, and an application.
    fn stage() -> Option<(XServer, Tray, App)> {
        let server = XServer::start()?;
        let tray = Tray::new(Some(&server.display)).expect("the tray's selection is free");
        let app = App::new(&server.display);
        Some((server, tray, app))
    }

    /// Lets the tray take its events until a condition holds and the server
    /// did what the tray asked of it then.
    fn until(tray: &mut Tray, what: &str, holds: impl Fn(&Tray) -> bool) {
        wait_for(what, || {
            tray.dispatch().unwrap();
            holds(tray).then_some(())
        });
        tray_did(tray);
    }

    /// Waits until the server did what the tray asked.
    fn tray_did(tray: &Tray) {
        use x11rb::wrapper::ConnectionExt as _;
        tray.conn.sync().unwrap();
    }

    /// Places the strip.
    fn place(tray: &mut Tray, slot: Option<Rect>, icon_size: i32, scale: i32) {
        tray.place(slot, icon_size, scale);
        tray_did(tray);
    }

    /// Docks an icon.
    fn dock(tray: &mut Tray, app: &App) -> xproto::Window {
        let icon = app.icon();
        app.ask_to_dock(icon);
        until(tray, "docked icon", |t| t.icons.contains(&icon));
        icon
    }

    /// Docked icons stand in the strip in the order they came, each at the
    /// size asked for, and show; each is told that it was embedded, and by
    /// which window.
    #[test]
    fn docked_icons_stand_in_the_strip() {
        let Some((_server, mut tray, app)) = stage() else {
            return;
        };
        let (first, second) = (dock(&mut tray, &app), dock(&mut tray, &app));
        assert!(!app.shows(first), "no strip is placed yet");
        place(&mut tray, Some(Rect::new(1000, 680, 60, 34)), 24, 1);
        assert!(app.shows(first) && app.shows(second));
        assert_eq!(app.place(first), (1004, 685, 24, 24));
        assert_eq!(app.place(second), (1032, 685, 24, 24));
        let embedded =
            std::iter::from_fn(|| app.conn.poll_for_event().unwrap()).find_map(|event| match event {
                Event::ClientMessage(e) if e.window == first && e.type_ == app.atom("_XEMBED") => {
                    Some(e.data.as_data32())
                }
                _ => None,
            });
        let told = embedded.expect("the icon is told that it was embedded");
        assert_eq!((told[1], told[3]), (0, app.parent(first)));
    }

    /// On a display at twice the size the gaps are twice as wide too, so
    /// the icons fill the strip the bar left for them.
    #[test]
    fn icons_fill_a_scaled_strip() {
        let Some((_server, mut tray, app)) = stage() else {
            return;
        };
        let (first, second) = (dock(&mut tray, &app), dock(&mut tray, &app));
        let strip = Rect::new(500, 340, 60, 17).scaled(2);
        place(&mut tray, Some(strip), 24, 2);
        let (left, right) = (app.place(first), app.place(second));
        assert_eq!(left.0 - strip.x, strip.right() - (right.0 + right.2));
        assert_eq!(right.0 - (left.0 + left.2), left.0 - strip.x);
    }

    /// An icon that sizes or moves itself once docked, as GTK's do, stays as
    /// the strip has it and is told so; one that hides itself shows again when
    /// it wants to.
    #[test]
    fn an_icon_keeps_the_place_it_has() {
        let Some((_server, mut tray, app)) = stage() else {
            return;
        };
        let icon = dock(&mut tray, &app);
        place(&mut tray, Some(Rect::new(1000, 680, 32, 34)), 24, 1);
        let before = app.place(icon);
        app.conn
            .change_window_attributes(
                icon,
                &xproto::ChangeWindowAttributesAux::new().event_mask(xproto::EventMask::STRUCTURE_NOTIFY),
            )
            .unwrap();
        let large = xproto::ConfigureWindowAux::new().x(0).y(0).width(100).height(60);
        app.conn.configure_window(icon, &large).unwrap();
        app.sync();
        let told = wait_for("answer to the icon", || {
            tray.dispatch().unwrap();
            match app.conn.poll_for_event().unwrap() {
                Some(Event::ConfigureNotify(e)) => {
                    Some((e.x.into(), e.y.into(), e.width.into(), e.height.into()))
                }
                _ => None,
            }
        });
        assert_eq!(app.place(icon), before);
        assert_eq!(told, before);

        app.conn.unmap_window(icon).unwrap();
        app.conn.map_window(icon).unwrap();
        app.sync();
        wait_for("icon on the screen", || {
            tray.dispatch().unwrap();
            app.shows(icon).then_some(())
        });
    }

    /// An application that drops its icon and docks another before the tray
    /// looks leaves the count as it was; the new icon stands where the old
    /// one did all the same.
    #[test]
    fn an_icon_replaced_at_once_takes_the_place() {
        let Some((_server, mut tray, app)) = stage() else {
            return;
        };
        let old = dock(&mut tray, &app);
        place(&mut tray, Some(Rect::new(1000, 680, 32, 34)), 24, 1);
        let before = app.place(old);
        let new = app.icon();
        app.conn.destroy_window(old).unwrap();
        app.ask_to_dock(new);
        until(&mut tray, "new icon", |t| t.icons == [new]);
        assert!(app.shows(new));
        assert_eq!(app.place(new), before);
    }

    /// An icon that is gone before the tray takes it leaves no empty place.
    #[test]
    fn an_icon_gone_before_it_is_docked_leaves_no_gap() {
        let Some((_server, mut tray, app)) = stage() else {
            return;
        };
        let gone = app.icon();
        app.ask_to_dock(gone);
        app.conn.destroy_window(gone).unwrap();
        app.sync();
        let stays = dock(&mut tray, &app);
        until(&mut tray, "strip of the one icon left", |t| t.icons == [stays]);
    }

    /// An icon its application takes back leaves the tray, and the strip
    /// goes with the last one and comes with the next.
    #[test]
    fn the_strip_goes_with_the_last_icon() {
        let Some((_server, mut tray, app)) = stage() else {
            return;
        };
        let icon = dock(&mut tray, &app);
        place(&mut tray, Some(Rect::new(1000, 680, 32, 34)), 24, 1);
        let strip = app.parent(icon);
        assert!(app.shows(strip));
        app.conn.reparent_window(icon, app.root, 0, 0).unwrap();
        app.sync();
        until(&mut tray, "empty tray", |t| t.count() == 0);
        assert!(!app.shows(strip));
        dock(&mut tray, &app);
        assert!(app.shows(strip));
        place(&mut tray, None, 24, 1);
        assert!(!app.shows(strip), "the bar that hides takes the strip along");
    }

    /// The end of the tray hands the icons back to their applications, which
    /// live on, and frees the selection for the next tray.
    #[test]
    fn the_icons_outlive_the_tray() {
        let Some((server, mut tray, app)) = stage() else {
            return;
        };
        assert!(
            Tray::new(Some(&server.display)).is_none(),
            "a display has one tray"
        );
        let icon = dock(&mut tray, &app);
        place(&mut tray, Some(Rect::new(1000, 680, 32, 34)), 24, 1);
        let connection = app.connection_of(app.parent(icon));
        drop(tray);
        app.closed(connection);
        assert_eq!(app.parent(icon), app.root);
        assert!(!app.shows(icon), "the icon is not left on the bare screen");
        assert!(Tray::new(Some(&server.display)).is_some());
    }

    /// A tray that another took over from keeps no icons, and its end does
    /// not take the other's selection away.
    #[test]
    fn another_tray_keeps_what_it_took() {
        let Some((_server, mut tray, app)) = stage() else {
            return;
        };
        let (moved, slow) = (dock(&mut tray, &app), dock(&mut tray, &app));
        let other = app.icon();
        let selection = app.atom("_NET_SYSTEM_TRAY_S0");
        app.conn
            .set_selection_owner(other, selection, x11rb::CURRENT_TIME)
            .unwrap();
        app.conn.reparent_window(moved, other, 0, 0).unwrap();
        app.sync();
        until(&mut tray, "tray without icons", |t| t.count() == 0);
        let connection = app.connection_of(app.parent(slow));
        drop(tray);
        app.closed(connection);
        assert_eq!(app.tray_manager(), other);
        assert_eq!(app.parent(moved), other);
        assert_eq!(app.parent(slow), app.root, "one not moved yet is handed back");
        assert!(!app.shows(slow));
    }

    /// A display that ends, as XWayland may under labwc while the desktop
    /// stays, is reported: nothing else would stop its descriptor from waking
    /// the main loop without end.
    #[test]
    fn the_end_of_the_display_is_reported() {
        let Some((mut server, mut tray, app)) = stage() else {
            return;
        };
        dock(&mut tray, &app);
        server.stop();
        wait_for("report of the display's end", || tray.dispatch().err());
    }
}
