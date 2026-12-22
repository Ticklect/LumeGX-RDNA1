//! Immediate samplers: the console's four sampler words (the GPU's public
//! `SQ_IMG_SAMP_WORD0-3` layout) as a D3D12 static sampler.
//!
//! Word 0: address modes x, y, z (bits 0-8, 3 each), log2 of the maximum
//! anisotropy (9-11), comparison function (12-14), reduction (29-30: 0
//! filtering, 1 minimum, 2 maximum). Word 1: minimum and maximum LOD
//! (0-11, 12-23, unsigned 4.8). Word 2: LOD bias (0-13, signed 5.8) and a
//! second one (14-19, signed 1.4; [`lod_bias`]), magnification and minification filters (20-21, 22-23: point, linear,
//! anisotropic point, anisotropic linear), mip filter (26-27: none, point,
//! linear). Word 3: border colour (30-31: transparent black, opaque black,
//! opaque white, custom).
//!
//! Comparison is the sampling instruction's, not the sampler's: the console
//! encodes a comparison function in every sampler (D3D's default, less or
//! equal, when unused).

/// A static sampler in D3D12 terms; the integers are the `D3D12_FILTER`,
/// `D3D12_TEXTURE_ADDRESS_MODE`, `D3D12_COMPARISON_FUNC` and
/// `D3D12_STATIC_BORDER_COLOR` values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StaticSampler {
    pub filter: u32,
    /// U, V, W.
    pub address: [u32; 3],
    pub mip_lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison: u32,
    pub border: u32,
    pub min_lod: f32,
    pub max_lod: f32,
}

// The floats come from fixed-point fields: never NaN.
impl Eq for StaticSampler {}

/// The host's one level-of-detail bias for the console's two, which the hardware adds. The
/// second is a field of 6 bits, -2 to 1 15/16: a title that gives more has it cut there. Within
/// D3D12's limits; what is no number counts as none.
pub fn lod_bias(primary: f32, second: f32) -> f32 {
    /// `D3D12_MIP_LOD_BIAS_MIN` and `_MAX`.
    const HOST: std::ops::RangeInclusive<f32> = -16.0..=15.99;
    let number = |v: f32| if v.is_nan() { 0.0 } else { v };
    (number(primary) + number(second).clamp(-2.0, 1.9375)).clamp(*HOST.start(), *HOST.end())
}

impl StaticSampler {
    /// Decodes the four sampler words.
    pub fn from_words(w: [u32; 4]) -> Self {
        let bits = |word: u32, at: u32, n: u32| word >> at & ((1 << n) - 1);
        // wrap, mirror, clamp, mirror once; the half-border modes have no
        // D3D form and become their nearest.
        let address = |m: u32| [1, 2, 3, 5, 3, 5, 4, 5][m as usize];
        let (mag, min, mip) = (bits(w[2], 20, 2), bits(w[2], 22, 2), bits(w[2], 26, 2));
        let reduction = match bits(w[0], 29, 2) {
            1 => 2,
            2 => 3,
            _ => 0,
        };
        let filter = if mag >= 2 || min >= 2 {
            0x55 | reduction << 7
        } else {
            (min & 1) << 4 | (mag & 1) << 2 | u32::from(mip == 2) | reduction << 7
        };
        let lod = |v: u32| v as f32 / 256.0;
        // Without a mip filter the base level is sampled.
        let (min_lod, max_lod) = if mip == 0 {
            (0.0, 0.0)
        } else {
            (lod(bits(w[1], 0, 12)), lod(bits(w[1], 12, 12)))
        };
        StaticSampler {
            filter,
            address: [0, 3, 6].map(|at| address(bits(w[0], at, 3))),
            mip_lod_bias: lod_bias(
                ((bits(w[2], 0, 14) << 18) as i32 >> 18) as f32 / 256.0,
                ((bits(w[2], 14, 6) << 26) as i32 >> 26) as f32 / 16.0,
            ),
            max_anisotropy: 1 << bits(w[0], 9, 3).min(4),
            comparison: bits(w[0], 12, 3) + 1,
            // shortcut: a custom border colour (type 3, a table entry) becomes
            // transparent black; upgrade when a title uses one.
            border: bits(w[3], 30, 2) % 3,
            min_lod,
            max_lod,
        }
    }

    /// Decodes the four sampler words for a sampling instruction that
    /// compares or not. The reduction type is `D3D12_FILTER`'s bits 7-8 (0
    /// standard, 1 comparison, 2 minimum, 3 maximum): a comparison replaces
    /// it, as setting 0x80 alone would turn a minimum (0x100) into a
    /// maximum (0x180).
    pub fn from_words_for(w: [u32; 4], compares: bool) -> Self {
        let mut s = Self::from_words(w);
        if compares {
            s.filter = s.filter & !0x180 | 0x80;
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Word 2's magnification, minification and mip filters.
    fn filters(mag: u32, min: u32, mip: u32) -> u32 {
        mag << 20 | min << 22 | mip << 26
    }

    #[test]
    fn both_biases_add() {
        for (primary, second, want) in [(0.0, 0.0, 0.0), (0.0, -1.5, -1.5), (-0.25, -2.0, -2.25), (1.0, 0.5, 1.5), (0.5, -9.0, -1.5), (15.5, 1.9375, 15.99), (-31.0, 0.0, -16.0), (f32::NAN, 0.5, 0.5)] {
            assert_eq!(super::lod_bias(primary, second), want, "{primary} and {second}");
        }
        // As the words hold them.
        for (raw, raw2, want) in [(0u32, 0x20u32, -2.0), (0xc0, 0x30, -0.25), (0x3e80, 0x08, -1.0), (0x100, 0, 1.0), (0, 0x1f, 1.9375)] {
            assert_eq!(StaticSampler::from_words([0, 0, raw | raw2 << 14, 0]).mip_lod_bias, want);
        }
    }

    #[test]
    fn a_comparison_replaces_the_reduction() {
        // D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT (0x14), _MIN_MAG_MIP_LINEAR
        // (0x15), D3D12_FILTER_ANISOTROPIC (0x55).
        let kinds = [(filters(1, 1, 1), 0x14), (filters(1, 1, 2), 0x15), (filters(2, 2, 2), 0x55)];
        // Word 0's reduction (bits 29-30): 0 filtering, 1 minimum, 2
        // maximum; D3D12: standard 0, minimum 0x100, maximum 0x180.
        for (reduction, plain) in [(0u32, 0x000), (1, 0x100), (2, 0x180)] {
            for (w2, low) in kinds {
                let words = [reduction << 29, 0, w2, 0];
                assert_eq!(StaticSampler::from_words(words).filter, low | plain);
                assert_eq!(StaticSampler::from_words_for(words, false).filter, low | plain);
                // Comparison: D3D12_FILTER_COMPARISON_* (0x80 | low), whatever
                // the reduction was.
                assert_eq!(StaticSampler::from_words_for(words, true).filter, low | 0x80, "reduction {reduction}");
            }
        }
        // The point filter compares as D3D12_FILTER_COMPARISON_MIN_MAG_MIP_POINT.
        assert_eq!(StaticSampler::from_words_for([1 << 29, 0, 0, 0], true).filter, 0x80);
        assert_eq!(StaticSampler::from_words_for([1 << 29, 0, 0, 0], false).filter, 0x100);
    }
}
