//! What the desktop pays per frame and per keystroke, timed for CodSpeed: the canvas primitives
//! the bar and the start menu are drawn from (a shaded bar the width of a 1920 pixel screen, the
//! start and task buttons over it, the menu's rounded popup with its border and hovered row, and
//! application icons scaled into the bar's slots), a window title shaped by cosmic-text with the
//! shaped-line cache cold, as on a new title or a keystroke in the search box, and warm, as on
//! every redraw, then the shaped title rasterized into a task button with the glyph cache warm;
//! an XPM tray icon decoded, the keycodes of a search typed into the menu translated into
//! characters, and the menu's labels looked up in a translation.
//!
//! Text is shaped from DejaVu Sans alone (`fonts-dejavu-core`, which the CodSpeed workflow
//! installs), not from whatever the system has, so the glyphs and their count do not change with
//! the runner image. Every path is checked once before it is timed to produce what it should:
//! pixels where the shape lies, ink where the text is, the decoded colors, the typed characters
//! and the German labels (a bench that measured an early return would read as a speedup). The
//! XPM fixture uses hex colors only, so the decoder never reads the X11 color database.
//!
//! `cargo bench --bench hot_paths` runs them under Criterion; CI runs them under CodSpeed's
//! instruction counting (`cargo codspeed`), which keys its history on the names below.

use std::hint::black_box;
use std::path::Path;

use criterion::{Criterion, criterion_group, criterion_main};
use selkies_desktop::geom::Rect;
use selkies_desktop::render::{Align, Canvas, Fonts, pixmap_from_rgba, rgb, rgba};
use selkies_desktop::xkb::{Key, Keymap};
use selkies_desktop::{i18n, xpm};
use tiny_skia::{Color, Pixmap};

/// Logical width of the screen the bar spans.
const SCREEN_WIDTH: i32 = 1920;

/// Height of the bar in logical pixels, its default.
const PANEL_HEIGHT: i32 = 32;

/// The default theme's bar, popup, accent and text colors.
const PANEL: (u8, u8, u8) = (0x0a, 0x0e, 0x17);
const POPUP: (u8, u8, u8) = (0x12, 0x18, 0x26);
const ACCENT: (u8, u8, u8) = (0x79, 0x67, 0xc5);
const TEXT: (u8, u8, u8) = (0xee, 0xf2, 0xf8);

/// The regular and bold faces of DejaVu Sans as Debian and Ubuntu install them.
const DEJAVU: [&str; 2] = [
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
];

/// The window title shaped and drawn into a task button.
const TITLE: &str = "Downloads - Files - Selkies Desktop";

/// Font size of the bar's labels in pixels.
const FONT_SIZE: f32 = 13.0;

/// A color from an `(r, g, b)` triple.
///
/// # Arguments
/// * `c` - The channels.
///
/// # Returns
/// The opaque color.
fn color(c: (u8, u8, u8)) -> Color {
    rgb(c.0, c.1, c.2)
}

/// A color moved towards white, as the gradient surface lightens the bar towards its top.
///
/// # Arguments
/// * `c` - The base channels.
/// * `v` - Vertical position from 0 at the top to 1 at the bottom.
///
/// # Returns
/// The shaded color.
fn shade(c: (u8, u8, u8), v: f32) -> Color {
    let by = (14.0 * (1.0 - v)).round() as i32;
    let step = |x: u8| (x as i32 + by).clamp(0, 255) as u8;
    rgb(step(c.0), step(c.1), step(c.2))
}

/// The alpha of the pixel at a physical position.
///
/// # Arguments
/// * `pix` - The pixmap.
/// * `x` - Column.
/// * `y` - Row.
///
/// # Returns
/// The alpha channel.
fn alpha_at(pix: &Pixmap, x: u32, y: u32) -> u8 {
    pix.pixel(x, y).expect("a pixel inside the pixmap").alpha()
}

/// Pixels with any coverage in a pixmap.
///
/// # Arguments
/// * `pix` - The pixmap.
///
/// # Returns
/// The count of pixels whose alpha is not zero.
fn inked(pix: &Pixmap) -> usize {
    pix.pixels().iter().filter(|p| p.alpha() != 0).count()
}

/// The bar's background: a rounded surface shaded for every pixel, as the gradient and glossy
/// surface styles fill it.
///
/// # Arguments
/// * `canvas` - The bar's canvas.
fn draw_bar(canvas: &mut Canvas<'_>) {
    let bar = Rect::new(0, 0, SCREEN_WIDTH, PANEL_HEIGHT);
    canvas.fill_rounded_shaded(bar, 8.0, |_, v| shade(PANEL, v));
    canvas.stroke_rounded(bar, 8.0, 1.0, rgba(TEXT.0, TEXT.1, TEXT.2, 0x18));
}

/// The start button hovered, eight task buttons with the first one active and its accent line,
/// and the separator before the tray, as the bar draws them over its background.
///
/// # Arguments
/// * `canvas` - The bar's canvas.
fn draw_buttons(canvas: &mut Canvas<'_>) {
    canvas.fill_rounded(Rect::new(2, 2, 44, 28), 5.0, rgba(TEXT.0, TEXT.1, TEXT.2, 0x1c));
    for i in 0..8 {
        let rect = Rect::new(200 + i * 184, 3, 180, 26);
        let bg = if i == 0 {
            rgba(TEXT.0, TEXT.1, TEXT.2, 0x30)
        } else {
            rgba(TEXT.0, TEXT.1, TEXT.2, 0x10)
        };
        canvas.fill_rounded(rect, 5.0, bg);
        if i == 0 {
            canvas.fill_rounded(
                Rect::new(rect.x + 6, rect.bottom() - 3, rect.w - 12, 2),
                1.0,
                color(ACCENT),
            );
        }
    }
    canvas.fill_rect(Rect::new(1700, 4, 1, 24), rgba(TEXT.0, TEXT.1, TEXT.2, 0x24));
}

/// The start menu's popup: its drop shadow, the rounded surface with its border, the search
/// field and a hovered row.
///
/// # Arguments
/// * `canvas` - The menu's canvas, 420 by 620 logical pixels.
fn draw_menu(canvas: &mut Canvas<'_>) {
    let frame = Rect::new(4, 4, 412, 612);
    canvas.fill_rounded(frame.inflate(1), 8.0, rgba(0, 0, 0, 0x50));
    canvas.fill_rounded(frame, 8.0, color(POPUP));
    canvas.stroke_rounded(frame, 8.0, 1.0, rgba(TEXT.0, TEXT.1, TEXT.2, 0x24));
    canvas.fill_rounded(
        Rect::new(16, 16, 388, 34),
        6.0,
        rgba(TEXT.0, TEXT.1, TEXT.2, 0x14),
    );
    canvas.fill_rounded(
        Rect::new(12, 140, 396, 36),
        5.0,
        rgba(TEXT.0, TEXT.1, TEXT.2, 0x1c),
    );
}

/// The shaded bar, filled and outlined.
fn panel_bar(c: &mut Criterion) {
    let mut check = Pixmap::new(SCREEN_WIDTH as u32, PANEL_HEIGHT as u32).expect("a pixmap");
    draw_bar(&mut Canvas::new(check.as_mut(), 1));
    assert_eq!(alpha_at(&check, 960, 16), 255, "the bar is filled");
    assert_eq!(alpha_at(&check, 0, 0), 0, "its corner is rounded off");
    let top = check.pixel(960, 1).expect("a pixel").red();
    let bottom = check.pixel(960, 30).expect("a pixel").red();
    assert!(top > bottom, "lighter at the top");

    let mut pix = Pixmap::new(SCREEN_WIDTH as u32, PANEL_HEIGHT as u32).expect("a pixmap");
    let mut canvas = Canvas::new(pix.as_mut(), 1);
    c.bench_function("panel_bar_shaded", |b| {
        b.iter(|| draw_bar(black_box(&mut canvas)));
    });
}

/// The start and task buttons over the bar.
fn panel_buttons(c: &mut Criterion) {
    let mut check = Pixmap::new(SCREEN_WIDTH as u32, PANEL_HEIGHT as u32).expect("a pixmap");
    draw_buttons(&mut Canvas::new(check.as_mut(), 1));
    assert_ne!(alpha_at(&check, 24, 16), 0, "the start button is filled");
    assert_ne!(alpha_at(&check, 290, 10), 0, "a task button is filled");
    assert_eq!(alpha_at(&check, 290, 27), 255, "the active task's accent line");
    assert_eq!(alpha_at(&check, 100, 16), 0, "nothing between the buttons");

    let mut pix = Pixmap::new(SCREEN_WIDTH as u32, PANEL_HEIGHT as u32).expect("a pixmap");
    let mut canvas = Canvas::new(pix.as_mut(), 1);
    c.bench_function("panel_buttons", |b| {
        b.iter(|| draw_buttons(black_box(&mut canvas)));
    });
}

/// The start menu's popup.
fn menu_popup(c: &mut Criterion) {
    let mut check = Pixmap::new(420, 620).expect("a pixmap");
    draw_menu(&mut Canvas::new(check.as_mut(), 1));
    assert_eq!(alpha_at(&check, 210, 300), 255, "the popup is filled");
    assert_eq!(alpha_at(&check, 0, 0), 0, "outside its shadow");

    let mut pix = Pixmap::new(420, 620).expect("a pixmap");
    let mut canvas = Canvas::new(pix.as_mut(), 1);
    c.bench_function("menu_popup", |b| {
        b.iter(|| draw_menu(black_box(&mut canvas)));
    });
}

/// A 48 pixel application icon: a disc of the accent color with a lighter rim, transparent
/// around it.
///
/// # Returns
/// The premultiplied icon.
fn app_icon() -> Pixmap {
    let mut rgba = Vec::with_capacity(48 * 48 * 4);
    for y in 0..48i32 {
        for x in 0..48i32 {
            let d = (x - 24) * (x - 24) + (y - 24) * (y - 24);
            let px: [u8; 4] = match d {
                0..400 => [ACCENT.0, ACCENT.1, ACCENT.2, 255],
                400..529 => [TEXT.0, TEXT.1, TEXT.2, 200],
                _ => [0, 0, 0, 0],
            };
            rgba.extend_from_slice(&px);
        }
    }
    pixmap_from_rgba(48, 48, &rgba).expect("the icon converts")
}

/// Ten 48 pixel icons scaled down into the bar's 20 pixel launcher slots.
fn icon_fit(c: &mut Criterion) {
    let icon = app_icon();
    let slots: Vec<Rect> = (0..10).map(|i| Rect::new(60 + i * 28, 6, 20, 20)).collect();
    let mut check = Pixmap::new(400, PANEL_HEIGHT as u32).expect("a pixmap");
    {
        let mut canvas = Canvas::new(check.as_mut(), 1);
        for slot in &slots {
            canvas.draw_image_fit(&icon, *slot);
        }
    }
    assert_ne!(alpha_at(&check, 70, 16), 0, "the first icon is drawn");
    assert_ne!(alpha_at(&check, 70 + 9 * 28, 16), 0, "the last icon is drawn");
    assert_eq!(alpha_at(&check, 60, 6), 0, "its corner stays transparent");

    let mut pix = Pixmap::new(400, PANEL_HEIGHT as u32).expect("a pixmap");
    let mut canvas = Canvas::new(pix.as_mut(), 1);
    c.bench_function("icon_draw_fit", |b| {
        b.iter(|| {
            for slot in &slots {
                canvas.draw_image_fit(black_box(&icon), *slot);
            }
        });
    });
}

/// The font system over DejaVu Sans alone.
///
/// # Returns
/// The fonts; panics naming the package when a face is missing.
fn fonts() -> Fonts {
    let paths: Vec<&Path> = DEJAVU.iter().map(Path::new).collect();
    Fonts::from_files(&paths, "en-US")
        .unwrap_or_else(|e| panic!("DejaVu Sans is needed in {DEJAVU:?} (install fonts-dejavu-core): {e}"))
}

/// A window title shaped with the line cache cold and warm, then drawn into a task button.
fn text(c: &mut Criterion) {
    let mut fonts = fonts();
    let shaped = fonts.shape(TITLE, FONT_SIZE, false);
    assert!(
        shaped.width > 150.0,
        "the title is shaped, {} pixels wide",
        shaped.width
    );
    assert!(
        std::rc::Rc::ptr_eq(&shaped, &fonts.shape(TITLE, FONT_SIZE, false)),
        "the second shape is the cached line"
    );
    let mut check = Pixmap::new(260, PANEL_HEIGHT as u32).expect("a pixmap");
    Canvas::new(check.as_mut(), 1).draw_text(
        &mut fonts,
        &shaped,
        0,
        PANEL_HEIGHT / 2,
        260,
        Align::Left,
        color(TEXT),
    );
    assert!(
        inked(&check) > 400,
        "the title is drawn, {} pixels inked",
        inked(&check)
    );

    c.bench_function("text_shape", |b| {
        b.iter(|| {
            fonts.clear_cache();
            fonts.shape(black_box(TITLE), FONT_SIZE, false)
        });
    });
    c.bench_function("text_shape_cached", |b| {
        b.iter(|| fonts.shape(black_box(TITLE), FONT_SIZE, false));
    });

    let shaped = fonts.shape(TITLE, FONT_SIZE, false);
    let mut pix = Pixmap::new(260, PANEL_HEIGHT as u32).expect("a pixmap");
    let mut canvas = Canvas::new(pix.as_mut(), 1);
    c.bench_function("text_draw", |b| {
        b.iter(|| {
            canvas.draw_text(
                &mut fonts,
                black_box(&shaped),
                0,
                PANEL_HEIGHT / 2,
                260,
                Align::Left,
                color(TEXT),
            );
        });
    });
}

/// A 22 pixel tray icon in XPM: a ring of two colors around a lighter center, on a transparent
/// background, with a comment and a color line that carries a monochrome alternative.
///
/// # Returns
/// The file's text.
fn tray_xpm() -> String {
    let mut text = String::from(
        "/* XPM */\nstatic char * tray_xpm[] = {\n\"22 22 5 1\",\n\". c None\",\n\
         \"o c #7967C5\",\n\"O c #4B3F8A\",\n\"x c #EEF2F8 m white\",\n\"+ c #121218182626\",\n",
    );
    for y in 0..22i32 {
        let row: String = (0..22i32)
            .map(|x| {
                let d = (2 * x - 21) * (2 * x - 21) + (2 * y - 21) * (2 * y - 21);
                match d {
                    0..100 => 'x',
                    100..250 => 'o',
                    250..400 => 'O',
                    400..440 => '+',
                    _ => '.',
                }
            })
            .collect();
        text.push_str(&format!("\"{row}\",\n"));
    }
    text.push_str("};\n");
    text
}

/// An XPM tray icon decoded into a pixmap.
fn xpm_decode(c: &mut Criterion) {
    let text = tray_xpm();
    let pix = xpm::decode(&text).expect("the icon decodes");
    assert_eq!((pix.width(), pix.height()), (22, 22));
    let center = pix.pixel(11, 11).expect("a pixel");
    assert_eq!(
        (center.red(), center.green(), center.blue(), center.alpha()),
        (0xee, 0xf2, 0xf8, 255)
    );
    let ring = pix.pixel(11, 2).expect("a pixel");
    assert_eq!((ring.red(), ring.green(), ring.blue()), (0x4b, 0x3f, 0x8a));
    assert_eq!(alpha_at(&pix, 0, 0), 0, "None is transparent");
    c.bench_function("xpm_decode", |b| {
        b.iter(|| xpm::decode(black_box(&text)));
    });
}

/// Keys of the US layout as evdev numbers them: name, keycode, and the unshifted and shifted
/// keysyms.
const US_KEYS: &[(&str, u32, &str, &str)] = &[
    ("ESC", 9, "Escape", "Escape"),
    ("AE01", 10, "1", "exclam"),
    ("AE02", 11, "2", "at"),
    ("AE03", 12, "3", "numbersign"),
    ("AE04", 13, "4", "dollar"),
    ("AE05", 14, "5", "percent"),
    ("AE06", 15, "6", "asciicircum"),
    ("AE07", 16, "7", "ampersand"),
    ("AE08", 17, "8", "asterisk"),
    ("AE09", 18, "9", "parenleft"),
    ("AE10", 19, "0", "parenright"),
    ("AE11", 20, "minus", "underscore"),
    ("AE12", 21, "equal", "plus"),
    ("BKSP", 22, "BackSpace", "BackSpace"),
    ("TAB", 23, "Tab", "ISO_Left_Tab"),
    ("AD01", 24, "q", "Q"),
    ("AD02", 25, "w", "W"),
    ("AD03", 26, "e", "E"),
    ("AD04", 27, "r", "R"),
    ("AD05", 28, "t", "T"),
    ("AD06", 29, "y", "Y"),
    ("AD07", 30, "u", "U"),
    ("AD08", 31, "i", "I"),
    ("AD09", 32, "o", "O"),
    ("AD10", 33, "p", "P"),
    ("AD11", 34, "bracketleft", "braceleft"),
    ("AD12", 35, "bracketright", "braceright"),
    ("RTRN", 36, "Return", "Return"),
    ("AC01", 38, "a", "A"),
    ("AC02", 39, "s", "S"),
    ("AC03", 40, "d", "D"),
    ("AC04", 41, "f", "F"),
    ("AC05", 42, "g", "G"),
    ("AC06", 43, "h", "H"),
    ("AC07", 44, "j", "J"),
    ("AC08", 45, "k", "K"),
    ("AC09", 46, "l", "L"),
    ("AC10", 47, "semicolon", "colon"),
    ("AC11", 48, "apostrophe", "quotedbl"),
    ("AB01", 52, "z", "Z"),
    ("AB02", 53, "x", "X"),
    ("AB03", 54, "c", "C"),
    ("AB04", 55, "v", "V"),
    ("AB05", 56, "b", "B"),
    ("AB06", 57, "n", "N"),
    ("AB07", 58, "m", "M"),
    ("AB08", 59, "comma", "less"),
    ("AB09", 60, "period", "greater"),
    ("AB10", 61, "slash", "question"),
    ("SPCE", 65, "space", "space"),
];

/// The US layout as a compositor hands it over, in xkbcommon's text format; the letters use the
/// `symbols[Group1]=` form, the rest the bare list.
///
/// # Returns
/// The keymap text.
fn us_keymap() -> String {
    let mut text = String::from("xkb_keymap {\nxkb_keycodes \"evdev+aliases(qwerty)\" {\n");
    text.push_str("\tminimum = 8;\n\tmaximum = 255;\n");
    for (name, code, _, _) in US_KEYS {
        text.push_str(&format!("\t<{name}> = {code};\n"));
    }
    text.push_str("\talias <LatQ> = <AD01>;\n};\nxkb_types \"complete\" {\n};\n");
    text.push_str("xkb_symbols \"pc+us+inet(evdev)\" {\n\tname[Group1]=\"English (US)\";\n");
    for (name, _, level1, level2) in US_KEYS {
        if level1.len() == 1 && level1.chars().all(|c| c.is_ascii_lowercase()) {
            text.push_str(&format!(
                "\tkey <{name}> {{\n\t\ttype= \"ALPHABETIC\",\n\t\tsymbols[Group1]= [ {level1}, {level2} ]\n\t}};\n"
            ));
        } else {
            text.push_str(&format!("\tkey <{name}> {{ [ {level1}, {level2} ] }};\n"));
        }
    }
    text.push_str("};\n};\n");
    text
}

/// The keycode and shift state that type a character on the US layout.
///
/// # Arguments
/// * `ch` - The character.
///
/// # Returns
/// The keycode and whether shift is held.
fn keystroke(ch: char) -> (u32, bool) {
    let name = match ch {
        ' ' => "space".to_string(),
        '-' => "minus".to_string(),
        '.' => "period".to_string(),
        other => other.to_string(),
    };
    US_KEYS
        .iter()
        .find_map(|(_, code, level1, level2)| {
            if *level1 == name {
                Some((*code, false))
            } else if *level2 == name {
                Some((*code, true))
            } else {
                None
            }
        })
        .unwrap_or_else(|| panic!("no key types {ch:?}"))
}

/// The keycodes of a search typed into the menu, translated into characters, then Backspace and
/// Enter.
fn xkb_translate(c: &mut Criterion) {
    let keymap = Keymap::parse(&us_keymap());
    let query = "Firefox Web-Browser 2.0";
    let mut strokes: Vec<(u32, bool)> = query.chars().map(keystroke).collect();
    strokes.push((22, false));
    strokes.push((36, false));
    let typed: Vec<Key> = strokes
        .iter()
        .filter_map(|(code, shift)| keymap.translate(*code, *shift, false))
        .collect();
    let mut want: Vec<Key> = query.chars().map(Key::Char).collect();
    want.push(Key::Backspace);
    want.push(Key::Enter);
    assert_eq!(typed, want, "every keystroke types its character");
    assert_eq!(
        keymap.translate(24, false, true),
        Some(Key::Char('Q')),
        "caps lock"
    );
    c.bench_function("xkb_translate", |b| {
        b.iter(|| {
            let keymap = black_box(&keymap);
            let mut keys = 0u32;
            for (code, shift) in black_box(&strokes) {
                keys += u32::from(keymap.translate(*code, *shift, false).is_some());
            }
            keys
        });
    });
}

/// The labels the start menu shows, each with its German translation.
const LABELS: [(&str, &str); 8] = [
    ("Search applications", "Anwendungen suchen"),
    ("Favorites", "Favoriten"),
    ("Recent", "Zuletzt"),
    ("No matches", "Keine Treffer"),
    ("Applications", "Anwendungen"),
    ("Settings", "Einstellungen"),
    ("Files", "Dateien"),
    ("Show desktop", "Schreibtisch anzeigen"),
];

/// The start menu's labels looked up in the German translation, and its application count filled in.
fn i18n_lookup(c: &mut Criterion) {
    i18n::select(Some("de"));
    assert_eq!(i18n::language(), "de");
    for (key, german) in LABELS {
        assert_eq!(i18n::tr(key), german);
    }
    assert_eq!(i18n::trf("{n} apps", &[("n", "42")]), "42 Anwendungen");
    c.bench_function("i18n_tr", |b| {
        b.iter(|| {
            let mut len = 0;
            for (key, _) in black_box(&LABELS) {
                len += i18n::tr(key).len();
            }
            len + i18n::trf(black_box("{n} apps"), &[("n", "42")]).len()
        });
    });
}

criterion_group!(
    benches,
    panel_bar,
    panel_buttons,
    menu_popup,
    icon_fit,
    text,
    xpm_decode,
    xkb_translate,
    i18n_lookup
);
criterion_main!(benches);
