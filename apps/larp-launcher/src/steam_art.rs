//! The pictures of the game's shortcut in the Steam library: its cover, the wide picture, the
//! background of its page with the logo over it, and the small one of the lists.
//!
//! They are the game's own, fetched for the player from the public catalogue of the Microsoft
//! Store when the game is put in Steam (by the store's number in the player's own
//! `MicrosoftGame.config`), and kept on the player's PC only: none is in this repository or in a
//! release. Without a connection the launcher's own art stands in.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use image::imageops::{FilterType, crop_imm, resize};
use image::{RgbImage, RgbaImage};

/// A picture as it goes into Steam's folder: what follows the shortcut's id in its name, and
/// its bytes.
pub type Picture = (&'static str, Vec<u8>);

pub const COVER: &str = "p.jpg";
pub const WIDE: &str = ".jpg";
pub const HERO: &str = "_hero.jpg";
pub const LOGO: &str = "_logo.png";
pub const ICON: &str = "_icon.png";
/// Where the logo lies over the background (Steam's own file for it, one a shortcut).
pub const PLACE: &str = ".json";

/// The store's number of the game in `folder`, from its `MicrosoftGame.config`.
pub fn store_id(folder: &str) -> Option<String> {
    let text = std::fs::read_to_string(Path::new(folder.trim()).join("MicrosoftGame.config")).ok()?;
    let id = text.split_once("<StoreId>")?.1.split_once("</StoreId>")?.0.trim();
    (id.len() == 12 && id.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| id.to_ascii_uppercase())
}

/// The game's own pictures, from the store.
pub fn official(store_id: &str, scratch: &Path) -> Result<Vec<Picture>> {
    let catalogue = larp_net::text(&format!(
        "https://displaycatalog.mp.microsoft.com/v7.0/products?bigIds={store_id}&market=US&languages=en-us&MS-CV=LumeGX.1"
    ))?;
    let places = addresses(&catalogue)?;
    std::fs::create_dir_all(scratch)?;
    let fetch = |purpose: &str, w: u32, h: u32| -> Result<image::DynamicImage> {
        let url = places.iter().find(|(p, _)| p == purpose).with_context(|| format!("no {purpose} in the store"))?.1.clone();
        let file = scratch.join(format!("{purpose}-{}.img", std::process::id()));
        // The store scales a picture to what is asked; none asked, it comes as it is.
        let url = if w > 0 { format!("{url}?w={w}&h={h}&q=92") } else { url };
        let got = larp_net::download(&url, &file, |_, _| {}).and_then(|()| Ok(std::fs::read(&file)?));
        let _ = std::fs::remove_file(&file);
        image::load_from_memory(&got?).with_context(|| format!("{purpose} is no picture"))
    };
    let logo = cut_out(&fetch("Logo", 0, 0)?.into_rgb8()).context("the logo has no black around it")?;
    Ok(vec![
        (COVER, jpeg(&fill(&fetch("Poster", 600, 900)?.into_rgb8(), 600, 900, 0.5))?),
        (WIDE, jpeg(&fill(&fetch("TitledHeroArt", 1920, 1080)?.into_rgb8(), 920, 430, 0.5))?),
        // Steam's background is three times as wide as high: the skyline and the faces are in the
        // upper part of the picture.
        (HERO, jpeg(&fill(&fetch("SuperHeroArt", 3840, 2160)?.into_rgb8(), 3840, 1240, 0.16))?),
        (ICON, png(&square(&logo))?),
        (LOGO, png(&logo)?),
        (PLACE, br#"{"nVersion":1,"logoPosition":{"pinnedPosition":"BottomLeft","nWidthPct":40,"nHeightPct":62}}"#.to_vec()),
    ])
}

/// The launcher's own art in the sizes the library needs.
pub fn own() -> Result<Vec<Picture>> {
    let art = image::load_from_memory(include_bytes!("../assets/districts.jpg"))?.into_rgb8();
    // Its panels are two across and three down; the seam between them is left out.
    let (pw, ph) = (art.width() / 2, art.height() / 3);
    let panel = |column: u32, row: u32| crop_imm(&art, column * pw + 4, row * ph + 4, pw - 8, ph - 8).to_image();
    Ok(vec![
        (COVER, jpeg(&fill(&panel(0, 0), 600, 900, 0.5))?),
        (WIDE, jpeg(&fill(&panel(1, 1), 920, 430, 0.5))?),
        (HERO, jpeg(&fill(&panel(0, 1), 1920, 620, 0.5))?),
    ])
}

/// The first address of each kind of picture in the store's answer; only the store's own.
fn addresses(catalogue: &str) -> Result<Vec<(String, String)>> {
    let json: serde_json::Value = serde_json::from_str(catalogue)?;
    let images = json["Products"][0]["LocalizedProperties"][0]["Images"].as_array().context("the store does not have the game")?;
    let mut found: Vec<(String, String)> = Vec::new();
    for image in images {
        let (Some(purpose), Some(uri)) = (image["ImagePurpose"].as_str(), image["Uri"].as_str()) else { continue };
        let Some(path) = uri.strip_prefix("https:").unwrap_or(uri).strip_prefix("//store-images.s-microsoft.com/") else { continue };
        let plain = path.bytes().all(|b| b.is_ascii_alphanumeric() || b"/.-_".contains(&b));
        let named = purpose.bytes().all(|b| b.is_ascii_alphanumeric());
        if plain && named && !found.iter().any(|(p, _)| p == purpose) {
            found.push((purpose.to_owned(), format!("https://store-images.s-microsoft.com/{path}")));
        }
    }
    ensure!(!found.is_empty(), "the store has no pictures of the game");
    Ok(found)
}

/// `from` cut to the shape of `w` x `h` and scaled to it; `down`: how far down the cut lies where
/// height is cut away (0 the top, 1 the bottom).
fn fill(from: &RgbImage, w: u32, h: u32, down: f32) -> RgbImage {
    let (fw, fh) = from.dimensions();
    let (cw, ch) = if u64::from(fw) * u64::from(h) > u64::from(fh) * u64::from(w) { (fh * w / h, fh) } else { (fw, fw * h / w) };
    let cut = crop_imm(from, (fw - cw) / 2, ((fh - ch) as f32 * down) as u32, cw, ch).to_image();
    if (cw, ch) == (w, h) { cut } else { resize(&cut, w, h, FilterType::CatmullRom) }
}

/// A logo on black, cut out: what is black from the edges in is clear, and so is a gap of black
/// between its letters; the smoothed line around it is as solid as it is light. None where nothing
/// black surrounds it.
fn cut_out(from: &RgbImage) -> Option<RgbaImage> {
    /// Black: no channel over this.
    const BLACK: u8 = 14;
    /// A patch of black inside is a gap from this many pixels on; a smaller one is a shadow.
    const GAP: usize = 40;
    let (w, h) = from.dimensions();
    let light = |x: u32, y: u32| from.get_pixel(x, y).0.into_iter().max().unwrap_or(0);
    let at = |x: u32, y: u32| (y * w + x) as usize;
    let mut clear = vec![false; (w * h) as usize];
    let mut seen = clear.clone();
    let mut around = false;
    for (x0, y0) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
        // The patch of black this pixel is in, whole.
        let (mut patch, mut next, mut edge) = (Vec::new(), vec![(x0, y0)], false);
        while let Some((x, y)) = next.pop() {
            if seen[at(x, y)] || light(x, y) > BLACK {
                continue;
            }
            seen[at(x, y)] = true;
            patch.push(at(x, y));
            edge |= x == 0 || y == 0 || x == w - 1 || y == h - 1;
            next.extend([(x.wrapping_sub(1), y), (x + 1, y), (x, y.wrapping_sub(1)), (x, y + 1)].into_iter().filter(|&(x, y)| x < w && y < h));
        }
        if edge || patch.len() >= GAP {
            patch.into_iter().for_each(|p| clear[p] = true);
        }
        around |= edge;
    }
    if !around {
        return None;
    }
    // How far a pixel is from what is clear: 1 or 2 pixels, or 3 for more.
    let away = |x: u32, y: u32| {
        let span = |v: u32, by: u32, max: u32| v.saturating_sub(by)..=(v + by).min(max - 1);
        (1..=2).find(|&by| span(y, by, h).any(|v| span(x, by, w).any(|u| clear[at(u, v)]))).unwrap_or(3)
    };
    // The outline's own light, taken a pixel in from its smoothed line (the median of all).
    let mut outline: Vec<u8> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter(|&(x, y)| !clear[at(x, y)] && away(x, y) == 2).map(|(x, y)| light(x, y)).collect();
    outline.sort_unstable();
    let full = f32::from(outline.get(outline.len() / 2).copied().unwrap_or(255).max(1));
    let out = RgbaImage::from_fn(w, h, |x, y| {
        let [r, g, b] = from.get_pixel(x, y).0;
        if clear[at(x, y)] {
            return image::Rgba([r, g, b, 0]);
        }
        // A pixel of the line is the outline's colour over black.
        let solid = if away(x, y) == 1 { (f32::from(light(x, y)) / full).clamp(0.05, 1.0) } else { 1.0 };
        let up = |c: u8| (f32::from(c) / solid).min(255.0) as u8;
        image::Rgba([up(r), up(g), up(b), (solid * 255.0) as u8])
    });
    // To its own edges.
    let shown = |x: u32, y: u32| out.get_pixel(x, y).0[3] > 0;
    let (left, right) = ((0..w).find(|&x| (0..h).any(|y| shown(x, y)))?, (0..w).rev().find(|&x| (0..h).any(|y| shown(x, y)))?);
    let (top, bottom) = ((0..h).find(|&y| (0..w).any(|x| shown(x, y)))?, (0..h).rev().find(|&y| (0..w).any(|x| shown(x, y)))?);
    Some(crop_imm(&out, left, top, right - left + 1, bottom - top + 1).to_image())
}

/// `from` in the middle of a clear square of 256.
fn square(from: &RgbaImage) -> RgbaImage {
    const SIDE: u32 = 256;
    let k = SIDE as f32 / from.width().max(from.height()) as f32;
    let (w, h) = (((from.width() as f32 * k) as u32).clamp(1, SIDE), ((from.height() as f32 * k) as u32).clamp(1, SIDE));
    let mut out = RgbaImage::new(SIDE, SIDE);
    image::imageops::overlay(&mut out, &resize(from, w, h, FilterType::CatmullRom), i64::from((SIDE - w) / 2), i64::from((SIDE - h) / 2));
    out
}

fn jpeg(from: &RgbImage) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(from)?;
    Ok(out)
}

fn png(from: &RgbaImage) -> Result<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    from.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn the_stores_number_is_read_from_the_games_folder() {
        let d = std::env::temp_dir().join(format!("lumegx-store-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let read = |text: &str| {
            std::fs::write(d.join("MicrosoftGame.config"), text).unwrap();
            store_id(&d.display().to_string())
        };
        assert_eq!(read("<Game><StoreId>9nl3wwnzlzzn</StoreId></Game>").as_deref(), Some("9NL3WWNZLZZN"));
        assert_eq!(read("<Game><StoreId>9NL3&x=1</StoreId></Game>"), None);
        assert_eq!(read("<Game></Game>"), None);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn only_the_stores_own_addresses_are_taken_and_the_first_of_a_kind() {
        let json = r#"{"Products":[{"LocalizedProperties":[{"Images":[
            {"ImagePurpose":"Logo","Uri":"//evil.example/image/a"},
            {"ImagePurpose":"Logo","Uri":"//store-images.s-microsoft.com/image/apps.1.a-b"},
            {"ImagePurpose":"Logo","Uri":"//store-images.s-microsoft.com/image/second"},
            {"ImagePurpose":"Poster","Uri":"//store-images.s-microsoft.com/image/x?y=1"},
            {"ImagePurpose":"../x","Uri":"//store-images.s-microsoft.com/image/z"}]}]}]}"#;
        assert_eq!(addresses(json).unwrap(), [("Logo".to_owned(), "https://store-images.s-microsoft.com/image/apps.1.a-b".to_owned())]);
        assert!(addresses("{}").is_err() && addresses("no").is_err());
    }

    #[test]
    fn a_logo_on_black_is_cut_out_to_its_edges() {
        // A coloured square with a black hole in it, on black, an edge half as light around it.
        let from = RgbImage::from_fn(20, 20, |x, y| match (x.abs_diff(10).max(y.abs_diff(10)), x == 10 && y == 10) {
            (_, true) => Rgb([0, 0, 0]),
            (0..=4, _) => Rgb([200, 40, 160]),
            (5, _) => Rgb([100, 20, 80]),
            _ => Rgb([0, 0, 0]),
        });
        let logo = cut_out(&from).unwrap();
        assert_eq!(logo.dimensions(), (11, 11));
        assert_eq!(logo.get_pixel(5, 5).0, [0, 0, 0, 255], "black inside it stays");
        assert_eq!(logo.get_pixel(3, 5).0, [200, 40, 160, 255]);
        let edge = logo.get_pixel(0, 5).0;
        assert!(edge[0] >= 198 && (120..=135).contains(&edge[3]), "{edge:?}");
        assert!(cut_out(&RgbImage::from_pixel(8, 8, Rgb([90, 90, 90]))).is_none());
        // A gap of black between two letters is seen through.
        let gap = RgbImage::from_fn(30, 30, |x, y| {
            let inside = (5..25).contains(&x) && (5..25).contains(&y);
            Rgb(if inside && !((11..19).contains(&x) && (11..19).contains(&y)) { [180, 30, 150] } else { [0, 0, 0] })
        });
        assert_eq!(cut_out(&gap).unwrap().get_pixel(10, 10).0[3], 0);
        assert_eq!(square(&logo).dimensions(), (256, 256));
    }

    #[test]
    fn own_art_has_the_librarys_sizes() {
        let sizes: Vec<(&str, u32, u32)> = own().unwrap().iter().map(|(n, b)| image::load_from_memory(b).map(|i| (*n, i.width(), i.height())).unwrap()).collect();
        assert_eq!(sizes, [(COVER, 600, 900), (WIDE, 920, 430), (HERO, 1920, 620)]);
    }

    /// Fetches the real ones into `LUMEGX_ART_OUT`, to be looked at.
    #[test]
    #[ignore = "needs the network"]
    fn the_stores_pictures() {
        let out = std::path::PathBuf::from(std::env::var_os("LUMEGX_ART_OUT").expect("LUMEGX_ART_OUT"));
        for (name, bytes) in official("9NL3WWNZLZZN", &out).unwrap() {
            println!("{name}: {} KB", bytes.len() / 1024);
            std::fs::write(out.join(format!("x{name}")), bytes).unwrap();
        }
    }
}
