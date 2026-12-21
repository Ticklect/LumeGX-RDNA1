//! The wordmark font: Poppins ExtraBold Italic, under the SIL Open Font License.
//! The licence sits next to the file in assets/fonts.

use egui::epaint::text::VariationCoords;
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontFamily, FontId};

/// Family name of the wordmark face.
pub const WORDMARK: &str = "lumegx-wordmark";

/// Register the wordmark face (Poppins ExtraBold Italic, 176 KB) for the logo.
/// Safe to call more than once; usable from the next frame.
#[cfg(feature = "embed-assets")]
pub fn install_wordmark(ctx: &egui::Context) {
    use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
    ctx.add_font(FontInsert::new(
        "Poppins-ExtraBoldItalic",
        egui::FontData::from_static(include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/fonts/Poppins-ExtraBoldItalic.ttf"))),
        vec![InsertFontFamily { family: FontFamily::Name(WORDMARK.into()), priority: FontPriority::Highest }],
    ));
}

/// `FontFamily::Name(name)` if it is registered, else the default proportional family
/// (so nothing panics before `install` has taken effect).
pub fn family(ctx: &egui::Context, name: &str) -> FontFamily {
    let want = FontFamily::Name(name.into());
    if ctx.fonts(|f| f.families().contains(&want)) {
        want
    } else {
        FontFamily::Proportional
    }
}

/// A one-run layout job in `family` at `size`, with an optional variable-font weight.
pub fn job(text: &str, family: FontFamily, size: f32, weight: Option<f32>, color: Color32, letter_spacing: f32) -> LayoutJob {
    let mut fmt = TextFormat { font_id: FontId::new(size, family), color, extra_letter_spacing: letter_spacing, ..Default::default() };
    if let Some(w) = weight {
        fmt.coords = VariationCoords::new([(b"wght", w)]);
    }
    let mut job = LayoutJob::single_section(text.to_owned(), fmt);
    job.wrap.max_width = f32::INFINITY;
    job
}
