//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use windows::Win32::Graphics::Direct3D12::*;

/// The fields both forms share.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    /// Point 0, bilinear 1, anisotropic point 2, anisotropic bilinear 3.
    mag: u32,
    min: u32,
    /// None 0, point 1, linear 2.
    mip: u32,
    /// Plain 0, minimum 1, maximum 2.
    mode: u32,
    /// Host address modes.
    address: [u32; 3],
    anisotropy: u32,
    /// Host comparison function.
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    bias: f32,
    border: [f32; 4],
}

/// Whether a sampler the console samples by point is one on the host too ([`Fields::anisotropic`]; on unless
/// `LARP_POINT_SAMPLERS=0`).
fn points_kept() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::perf_flags::speed_on("LARP_POINT_SAMPLERS");
        if !on {
            tracing::info!("the game's point samplers filter linearly (LARP_POINT_SAMPLERS=0)");
        }
        on
    })
}

impl Fields {
    /// Whether the host's sampler is an anisotropic one, which mixes texels on magnification, minification and between
    /// mips whatever its `MaxAnisotropy` is. Only a side that mixes texels (3) with more than one sample is that:
    /// an anisotropic side of one sample is the plain one of its kind, and an anisotropic point (2) never mixes
    /// neighbours. The title's builder writes 2 with an anisotropy of 1 for every side of a record that is marked
    /// neither linear nor anisotropic: its point samplers. (Found by the Ravana project.)
    /// shortcut: D3D12 has no anisotropic point; several samples of one are a single one here.
    fn anisotropic(&self) -> bool {
        (self.mag == 3 || self.min == 3) && self.anisotropy > 1
    }

    fn host(&self, points_kept: bool) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        let aniso = if points_kept { self.anisotropic() } else { self.mag >= 2 || self.min >= 2 };
        // The console compares when the instruction says so, with the
        // sampler's function; the host needs a comparison sampler for that.
        // A sampler given a real test (less ... greater-or-equal) is one;
        // never, always and none are plain samplers.
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            0x55
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER((reduction << 7 | filter) as i32),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(self.address[0] as i32),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(self.address[1] as i32),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(self.address[2] as i32),
            MipLODBias: self.bias,
            MaxAnisotropy: if aniso {
                self.anisotropy.clamp(1, 16)
            } else {
                1
            },
            ComparisonFunc: D3D12_COMPARISON_FUNC(self.compare.max(1) as i32),
            BorderColor: self.border,
            MinLOD: self.min_lod,
            // Without a mip filter the console samples mip 0 only.
            MaxLOD: if self.mip == 0 {
                self.min_lod
            } else {
                self.max_lod
            },
        }
    }
}

/// The console's sampler description (27 words): flags, magnification,
/// minification, mip and depth filters, filter mode, three address modes,
/// minimum and maximum LOD, LOD bias, secondary bias, anisotropy, its bias
/// and threshold, comparison, border color, then tuning words.
pub(crate) fn console(words: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    fields(words).host(points_kept())
}

fn fields(words: &[u32; 27]) -> Fields {
    let f = |i: usize| f32::from_bits(words[i]);
    Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias: larp_shader::emit::lod_bias(f(11), f(12)),
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The description the title's builder makes of a sampler record with `flags` (its word at +10) and `most` (its
    /// byte at +9): magnification linear by bit 2, minification by bit 4, mips by bit 0, all sides anisotropic by bit
    /// 6, and the record's anisotropy only with bit 7.
    fn built(flags: u32, most: u32) -> [u32; 27] {
        let mut words = [0u32; 27];
        (words[1], words[2]) = if flags & 0x40 != 0 {
            (3, 3)
        } else {
            (if flags & 4 != 0 { 1 } else { 2 }, if flags & 0x10 != 0 { 1 } else { 2 })
        };
        words[3] = if flags & 1 != 0 { 2 } else { 1 };
        (words[6], words[7], words[8]) = (1, 3, 4);
        words[10] = 12f32.to_bits();
        words[13] = if flags & 0x80 != 0 { most } else { 1 };
        words[16] = 1;
        words
    }

    /// `D3D12_FILTER` and the anisotropy of a record's sampler, as the console's (`true`) or as before.
    fn made(flags: u32, most: u32, points_kept: bool) -> (i32, u32) {
        let desc = fields(&built(flags, most)).host(points_kept);
        (desc.Filter.0, desc.MaxAnisotropy)
    }

    #[test]
    fn each_side_of_the_titles_records_filters_as_marked() {
        for (flags, want) in [
            (0x00, D3D12_FILTER_MIN_MAG_MIP_POINT),
            (0x01, D3D12_FILTER_MIN_MAG_POINT_MIP_LINEAR),
            (0x04, D3D12_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT),
            (0x05, D3D12_FILTER_MIN_POINT_MAG_MIP_LINEAR),
            (0x10, D3D12_FILTER_MIN_LINEAR_MAG_MIP_POINT),
            (0x11, D3D12_FILTER_MIN_LINEAR_MAG_POINT_MIP_LINEAR),
            (0x14, D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT),
            (0x15, D3D12_FILTER_MIN_MAG_MIP_LINEAR),
            // Anisotropic with one sample: the plain filter.
            (0x40, D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT),
            (0x41, D3D12_FILTER_MIN_MAG_MIP_LINEAR),
        ] {
            assert_eq!(made(flags, 8, true), (want.0, 1), "flags {flags:#x}");
        }
        assert_eq!(made(0xc1, 8, true), (D3D12_FILTER_ANISOTROPIC.0, 8));
        // As it was: whatever is marked neither linear nor anisotropic mixed texels and mips.
        assert_eq!(made(0x00, 1, false), (D3D12_FILTER_ANISOTROPIC.0, 1));
        assert_eq!(made(0x15, 1, false), (D3D12_FILTER_MIN_MAG_MIP_LINEAR.0, 1));
    }

    /// A point sampler's comparison and its minimum or maximum stay what they were.
    #[test]
    fn a_point_sampler_compares_and_reduces_as_before() {
        let mut words = built(0, 1);
        words[16] = 4;
        assert_eq!(fields(&words).host(true).Filter, D3D12_FILTER_COMPARISON_MIN_MAG_MIP_POINT);
        words[16] = 1;
        words[5] = 1;
        assert_eq!(fields(&words).host(true).Filter, D3D12_FILTER_MINIMUM_MIN_MAG_MIP_POINT);
        words[5] = 2;
        assert_eq!(fields(&words).host(true).Filter, D3D12_FILTER_MAXIMUM_MIN_MAG_MIP_POINT);
    }
}
