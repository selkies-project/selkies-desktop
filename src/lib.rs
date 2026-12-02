//! The self-contained core of the desktop: rectangle arithmetic, the software
//! canvas and its text, the XPM decoder, keymaps and translations.
//!
//! None of these depends on the rest of the program, so they build as a
//! library that the `selkies-desktop` binary re-exports at its own root and
//! the benchmarks under `benches/` time without a display server.  The
//! binary declares every other module itself.

pub mod geom;
pub mod i18n;
pub mod render;
pub mod xkb;
pub mod xpm;
