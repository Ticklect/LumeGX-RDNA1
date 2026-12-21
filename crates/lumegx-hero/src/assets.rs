//! Hero art, motion masks and the layer manifest.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{pos2, vec2, ColorImage, Pos2, Rect, Vec2};
use serde::Deserialize;

/// Errors while reading hero assets.
#[derive(Debug)]
pub enum AssetError {
    Io(PathBuf, std::io::Error),
    Image(String, image::ImageError),
    Manifest(serde_json::Error),
    Missing(String),
}

impl std::fmt::Display for AssetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(p, e) => write!(f, "reading {}: {e}", p.display()),
            Self::Image(n, e) => write!(f, "decoding {n}: {e}"),
            Self::Manifest(e) => write!(f, "manifest.json: {e}"),
            Self::Missing(n) => write!(f, "asset not found: {n}"),
        }
    }
}

impl std::error::Error for AssetError {}

// ------------------------------------------------------------------ manifest

#[derive(Clone, Debug, Deserialize)]
pub struct Manifest {
    pub name: String,
    pub image: String,
    pub size: [u32; 2],
    #[serde(default = "half")]
    pub mask_scale: f32,
    #[serde(default)]
    pub masks: Masks,
    #[serde(default)]
    pub taillights: Option<TaillightSpec>,
    #[serde(default)]
    pub regions: BTreeMap<String, [u32; 4]>,
    pub framing: FramingSpec,
    #[serde(default)]
    pub birds: Vec<BirdSpec>,
    #[serde(default)]
    pub exhaust: Vec<[f32; 2]>,
    #[serde(default)]
    pub glint: Option<GlintSpec>,
    #[serde(default)]
    pub palm_shadows: Vec<ShadowSpec>,
}

fn half() -> f32 {
    0.5
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Masks {
    pub palms: Option<String>,
    pub clouds: Option<String>,
    pub water: Option<String>,
    pub road: Option<String>,
    pub car: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TaillightSpec {
    pub mask: String,
    #[serde(default = "one")]
    pub scale: f32,
}

fn one() -> f32 {
    1.0
}

/// Where the art sits in the reference hero (the 1140x447 hero of the front page).
#[derive(Clone, Debug, Deserialize)]
pub struct FramingSpec {
    pub ref_size: [f32; 2],
    /// x, y, w, h of the art inside the reference hero.
    pub image_rect: [f32; 4],
}

#[derive(Clone, Debug, Deserialize)]
pub struct BirdSpec {
    pub sprite: String,
    pub pos: [f32; 2],
    pub size: [f32; 2],
}

#[derive(Clone, Debug, Deserialize)]
pub struct GlintSpec {
    pub center: [f32; 2],
    pub radius: [f32; 2],
}

#[derive(Clone, Debug, Deserialize)]
pub struct ShadowSpec {
    pub pivot: [f32; 2],
    /// The palm crown whose sway this shadow follows (defaults to `pivot`).
    #[serde(default)]
    pub sway_from: Option<[f32; 2]>,
    pub leaves: Vec<LeafSpec>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct LeafSpec {
    pub center: [f32; 2],
    pub radius: [f32; 2],
    pub angle_deg: f32,
}

// ------------------------------------------------------------------ decoded data

/// A single-channel weight mask, 0..1, at `scale` of the art's resolution.
#[derive(Clone, Debug)]
pub struct Mask {
    pub width: usize,
    pub height: usize,
    /// Art pixels per mask pixel.
    pub inv_scale: f32,
    pub data: Vec<u8>,
}

impl Mask {
    /// Bilinear sample at a point in art pixels.
    pub fn sample(&self, p: Vec2) -> f32 {
        let x = (p.x / self.inv_scale - 0.5).clamp(0.0, (self.width - 1) as f32);
        let y = (p.y / self.inv_scale - 0.5).clamp(0.0, (self.height - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.width - 1), (y0 + 1).min(self.height - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let g = |xx: usize, yy: usize| self.data[yy * self.width + xx] as f32;
        let top = g(x0, y0) * (1.0 - fx) + g(x1, y0) * fx;
        let bot = g(x0, y1) * (1.0 - fx) + g(x1, y1) * fx;
        (top * (1.0 - fy) + bot * fy) / 255.0
    }
}

/// An RGBA8 image (unmultiplied alpha).
#[derive(Clone, Debug)]
pub struct Rgba {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl Rgba {
    pub fn to_color_image(&self) -> ColorImage {
        ColorImage::from_rgba_unmultiplied([self.width, self.height], &self.pixels)
    }
}

/// Everything a [`crate::HeroScene`] needs, decoded once and shared.
#[derive(Debug)]
pub struct HeroAssets {
    pub manifest: Manifest,
    pub base: Rgba,
    pub palms: Option<Mask>,
    pub clouds: Option<Mask>,
    pub water: Option<Mask>,
    pub road: Option<Mask>,
    pub car: Option<Mask>,
    /// The taillight region of the art, already masked (for the optional idle pulse).
    pub taillights: Option<(Rgba, Pos2)>,
    pub birds: Vec<Rgba>,
}

/// Where to read asset bytes from.
trait Source {
    fn read(&self, name: &str) -> Result<Vec<u8>, AssetError>;
}

struct DirSource(PathBuf);

impl Source for DirSource {
    fn read(&self, name: &str) -> Result<Vec<u8>, AssetError> {
        let p = self.0.join(name);
        std::fs::read(&p).map_err(|e| AssetError::Io(p, e))
    }
}

#[cfg(feature = "embed-assets")]
struct EmbeddedCoast;

#[cfg(feature = "embed-assets")]
impl Source for EmbeddedCoast {
    fn read(&self, name: &str) -> Result<Vec<u8>, AssetError> {
        macro_rules! files {
            ($($f:literal),* $(,)?) => {
                match name {
                    $($f => Ok(include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/coast/", $f)).to_vec()),)*
                    _ => Err(AssetError::Missing(name.to_owned())),
                }
            };
        }
        files!(
            "manifest.json",
            "coast_base.jpg",
            "bird_1.png",
            "bird_2.png",
            "mask_palms.png",
            "mask_clouds.png",
            "mask_water.png",
            "mask_road.png",
            "mask_car.png",
            "mask_taillights.png",
        )
    }
}

fn decode_rgba(name: &str, bytes: &[u8]) -> Result<Rgba, AssetError> {
    let img = image::load_from_memory(bytes).map_err(|e| AssetError::Image(name.to_owned(), e))?.to_rgba8();
    Ok(Rgba { width: img.width() as usize, height: img.height() as usize, pixels: img.into_raw() })
}

fn decode_mask(name: &str, bytes: &[u8], art_width: u32) -> Result<Mask, AssetError> {
    let img = image::load_from_memory(bytes).map_err(|e| AssetError::Image(name.to_owned(), e))?.to_luma8();
    let width = img.width() as usize;
    Ok(Mask { width, height: img.height() as usize, inv_scale: art_width as f32 / width as f32, data: img.into_raw() })
}

impl HeroAssets {
    /// The coast art and its layers, baked into the binary.
    #[cfg(feature = "embed-assets")]
    pub fn coast() -> Result<Arc<Self>, AssetError> {
        Self::load(&EmbeddedCoast).map(Arc::new)
    }

    /// Load a hero from a folder holding `manifest.json` and the files it names
    /// (the layout `tools/make_layers.py` writes).
    pub fn from_dir(dir: impl AsRef<Path>) -> Result<Arc<Self>, AssetError> {
        Self::load(&DirSource(dir.as_ref().to_path_buf())).map(Arc::new)
    }

    fn load(src: &dyn Source) -> Result<Self, AssetError> {
        let manifest: Manifest = serde_json::from_slice(&src.read("manifest.json")?).map_err(AssetError::Manifest)?;
        let base = decode_rgba(&manifest.image, &src.read(&manifest.image)?)?;
        let w = manifest.size[0];
        let mask = |n: &Option<String>| -> Result<Option<Mask>, AssetError> {
            match n {
                Some(n) => Ok(Some(decode_mask(n, &src.read(n)?, w)?)),
                None => Ok(None),
            }
        };
        let taillights = match &manifest.taillights {
            Some(spec) => {
                let m = decode_mask(&spec.mask, &src.read(&spec.mask)?, w)?;
                Some(cut_layer(&base, &m, manifest.regions.get("taillights").copied()))
            }
            None => None,
        };
        let birds = manifest
            .birds
            .iter()
            .map(|b| decode_rgba(&b.sprite, &src.read(&b.sprite)?))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            palms: mask(&manifest.masks.palms)?,
            clouds: mask(&manifest.masks.clouds)?,
            water: mask(&manifest.masks.water)?,
            road: mask(&manifest.masks.road)?,
            car: mask(&manifest.masks.car)?,
            taillights,
            birds,
            base,
            manifest,
        })
    }

    pub fn size(&self) -> Vec2 {
        vec2(self.manifest.size[0] as f32, self.manifest.size[1] as f32)
    }

    /// A region from the manifest as a rect in art pixels.
    pub fn region(&self, name: &str) -> Option<Rect> {
        self.manifest
            .regions
            .get(name)
            .map(|r| Rect::from_min_max(pos2(r[0] as f32, r[1] as f32), pos2(r[2] as f32, r[3] as f32)))
    }

    /// Pack the four motion masks into one RGBA image for the shader:
    /// R = palms, G = clouds, B = water, A = road.
    pub fn motion_map(&self) -> Rgba {
        let probe = [&self.palms, &self.clouds, &self.water, &self.road]
            .into_iter()
            .flatten()
            .next()
            .map(|m| (m.width, m.height))
            .unwrap_or((1, 1));
        let (w, h) = probe;
        let mut pixels = vec![0u8; w * h * 4];
        for (c, m) in [&self.palms, &self.clouds, &self.water, &self.road].into_iter().enumerate() {
            if let Some(m) = m {
                if m.width == w && m.height == h {
                    for (i, v) in m.data.iter().enumerate() {
                        pixels[i * 4 + c] = *v;
                    }
                } else {
                    // different size: resample
                    for y in 0..h {
                        for x in 0..w {
                            let p = vec2((x as f32 + 0.5) * self.size().x / w as f32, (y as f32 + 0.5) * self.size().y / h as f32);
                            pixels[(y * w + x) * 4 + c] = (m.sample(p) * 255.0).round() as u8;
                        }
                    }
                }
            }
        }
        Rgba { width: w, height: h, pixels }
    }
}

/// Multiply a crop of `base` by a full-art mask. Returns the layer and its top-left in art px.
fn cut_layer(base: &Rgba, mask: &Mask, region: Option<[u32; 4]>) -> (Rgba, Pos2) {
    let [x0, y0, x1, y1] = region.unwrap_or([0, 0, base.width as u32, base.height as u32]);
    let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, (x1 as usize).min(base.width), (y1 as usize).min(base.height));
    let (w, h) = (x1 - x0, y1 - y0);
    let mut pixels = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let s = ((y0 + y) * base.width + x0 + x) * 4;
            let d = (y * w + x) * 4;
            pixels[d..d + 3].copy_from_slice(&base.pixels[s..s + 3]);
            let m = mask.sample(vec2((x0 + x) as f32 + 0.5, (y0 + y) as f32 + 0.5));
            pixels[d + 3] = (m * 255.0).round() as u8;
        }
    }
    (Rgba { width: w, height: h, pixels }, pos2(x0 as f32, y0 as f32))
}

#[cfg(all(test, feature = "embed-assets"))]
mod tests {
    use super::*;

    #[test]
    fn coast_loads() {
        let a = HeroAssets::coast().unwrap();
        assert_eq!(a.base.width, 1672);
        assert_eq!(a.birds.len(), 2);
        assert!(a.palms.is_some() && a.water.is_some() && a.road.is_some() && a.clouds.is_some());
        assert_eq!(a.manifest.exhaust.len(), 2);
        // water is wet, the sky above the car is not
        let w = a.water.as_ref().unwrap();
        assert!(w.sample(vec2(1300.0, 485.0 + 40.0)) < 0.2, "car roof must not ripple");
        assert!(w.sample(vec2(1560.0, 520.0)) > 0.8);
        let mm = a.motion_map();
        assert_eq!(mm.pixels.len(), mm.width * mm.height * 4);
        assert!(a.taillights.is_some());
    }
}
