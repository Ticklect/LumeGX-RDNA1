//! The probes' light by term (`LARP_PROBE_TERMS_LOG=1`, off when not set): once a second one log line with, for our
//! probes inside a room, the mean light a probe's ray brings split by the term that answered the ray, each term's
//! share of the rays, their sum, and the mean of the filter's output for the same probes.
//!
//! One trace a second counts (b0's slot 22): each ray inside is classed after its light is final, from what the
//! trace already worked out (`screenprobes_terms.hlsli`), each group sums its rays and adds one fixed-point word a
//! term to our sky buffer (byte 512 on, a region nothing else reads); the filter adds its probes' mean texel. After
//! the filter the words are copied back and set to zero; the copy is read a second later. The light is not changed:
//! the pass's text gains only declarations, reads into temporaries, stores to groupshared memory and to those words
//! (the test checks that every place of it only adds lines), and the light the trace writes is computed before them.
//! Without the switch the text is as before and slot 22 stays 0.

use super::*;

/// Where the words are in our sky buffer (`T_AT` of the shader), how many, and their fixed-point scale.
const AT: u64 = 512;
const TERMS: usize = 10;
const WORDS: usize = 2 * TERMS + 3;
const SCALE: f32 = 8192.0;
const NAMES: [&str; TERMS] = ["hits", "refill", "exits", "store", "hold", "lamps", "level_fill", "openings", "sky", "other"];

fn switch_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// The switch (the pass's text follows it).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = switch_on(std::env::var("LARP_PROBE_TERMS_LOG").ok().as_deref());
        if on {
            tracing::info!("screen probes: the probes' light by term in the log once a second (LARP_PROBE_TERMS_LOG)");
        }
        on
    })
}

/// The places the trace and the filter gain the split, in the text as it stands (after the world cache's part, if
/// any). Each is an insertion: what was there stays, whole and in order. Each is found once, else the text is left as
/// it is.
fn places(nl: &str) -> Vec<(String, String)> {
    let lines = |l: &[&str]| l.join(nl);
    vec![
        (
            "    if (gi == 0) probe_albedo = active && !inside && (g4_flags & G4_SKY) != 0 ? local_albedo(pixel) : 0;".to_owned(),
            lines(&[
                "    if (gi == 0) probe_albedo = active && !inside && (g4_flags & G4_SKY) != 0 ? local_albedo(pixel) : 0;",
                "    if (gi < T_TERMS) t_gn[gi] = 0;",
            ]),
        ),
        (
            "    if (refilled) {".to_owned(),
            lines(&["    float3 t_base = 0, t_pre_sky = 0;", "    bool t_level = false, t_cache = false;", "    float t_lamp = 0;", "    if (refilled) {"]),
        ),
        (
            "        // The lamps' level (the set's lamps' level, screenprobes_lamps.hlsli): inside before the openings are added,".to_owned(),
            lines(&[
                "        t_base = light;",
                "#if defined(WORLD_CACHE) && !defined(KEPT_LIGHT)",
                "        t_cache = from_cache;",
                "#endif",
                "        // The lamps' level (the set's lamps' level, screenprobes_lamps.hlsli): inside before the openings are added,",
            ]),
        ),
        (
            "        // the set's sky term, the set's openings: the sky cube through the occupancy grid, the openings inside.".to_owned(),
            lines(&[
                "        t_level = !t_cache && any(light != t_base);",
                "        if (t_level) {",
                "            float4 tm = asfloat(sky.Load4(LAMP_AT));",
                "            if (tm.w > 0 && tm.w < 1 && inv_k > 0 && inv_k < 1e20) t_lamp = dot(k_bounce() * tm.w / (1 - tm.w) * tm.rgb * inv_k, LUMA);",
                "#ifdef KEPT_LIGHT",
                "            // (The light kept by place counts as the level's first part.)",
                "            t_lamp = 1e9;",
                "#endif",
                "        }",
                "        t_pre_sky = light;",
                "        // the set's sky term, the set's openings: the sky cube through the occupancy grid, the openings inside.",
            ]),
        ),
        (
            "    light = scrubbed(light);".to_owned(),
            lines(&[
                "    light = scrubbed(light);",
                "    // The probes' light by term (LARP_PROBE_TERMS_LOG): this ray's final light split by what answered it.",
                "    [unroll] for (uint tq = 0; tq < T_TERMS; tq++) t_gs[gi * T_TERMS + tq] = 0;",
                "    if ((terms_bits & 1) != 0 && active && inside) {",
                "        float tl = dot(light, LUMA);",
                "        tl = tl == tl ? clamp(tl, 0, 1000) : 0;",
                "        uint primary = 9;",
                "        if (hit) primary = 0;",
                "        else if (refilled) primary = 1;",
                "        else if (exited) primary = 2;",
                "        else {",
                "            float3 with_open = t_pre_sky + opening;",
                "            bool added = all(abs(light - with_open) <= 1e-4 * (1 + abs(with_open)));",
                "            bool same = all(abs(light - t_pre_sky) <= 1e-4 * (1 + abs(t_pre_sky)));",
                "            if (added || same) {",
                "                float lb = min(clamp(dot(t_pre_sky, LUMA), 0, 1000), tl);",
                "                if (added) t_gs[gi * T_TERMS + 7] = tl - lb;",
                "                if (t_cache) primary = 3;",
                "                else if (t_level) {",
                "                    primary = 5;",
                "                    float lamp = min(max(t_lamp, 0), lb);",
                "                    t_gs[gi * T_TERMS + 6] = lb - lamp;",
                "                    lb = lamp;",
                "                } else primary = 4;",
                "                t_gs[gi * T_TERMS + primary] += lb;",
                "                tl = 0;",
                "            } else primary = 8;",
                "        }",
                "        t_gs[gi * T_TERMS + primary] += tl;",
                "        InterlockedAdd(t_gn[primary], 1);",
                "    }",
            ]),
        ),
        (
            lines(&["    if (gi == 0 && active) {", "        float3 s = lights[0].rgb + lights[1].rgb;"]),
            lines(&[
                "    [loop] for (uint tr = 32; tr > 0; tr >>= 1) {",
                "        if (gi < tr) {",
                "            [unroll] for (uint tq = 0; tq < T_TERMS; tq++) t_gs[gi * T_TERMS + tq] += t_gs[(gi + tr) * T_TERMS + tq];",
                "        }",
                "        GroupMemoryBarrierWithGroupSync();",
                "    }",
                "    if ((terms_bits & 1) != 0 && gi == 0 && active && inside) {",
                "        [unroll] for (uint tq = 0; tq < T_TERMS; tq++) {",
                "            sky.InterlockedAdd(T_AT + 8 * tq, uint(clamp(t_gs[tq] / 64, 0, 50) * T_SCALE + 0.5));",
                "            sky.InterlockedAdd(T_AT + 8 * tq + 4, t_gn[tq]);",
                "        }",
                "        sky.InterlockedAdd(T_PROBES, 1);",
                "    }",
                "    if (gi == 0 && active) {",
                "        float3 s = lights[0].rgb + lights[1].rgb;",
            ]),
        ),
        (
            "    if (gi == 0 && active) means.Store(p * 4, e5((lights[0].rgb + lights[1].rgb) / 64));".to_owned(),
            lines(&[
                "    if (gi == 0 && active) means.Store(p * 4, e5((lights[0].rgb + lights[1].rgb) / 64));",
                "    if ((terms_bits & 1) != 0 && gi == 0 && active && inside) {",
                "        float tf = dot((lights[0].rgb + lights[1].rgb) / 64, LUMA);",
                "        if (tf == tf) {",
                "            sky.InterlockedAdd(T_FILTER, uint(clamp(tf, 0, 50) * T_SCALE + 0.5));",
                "            sky.InterlockedAdd(T_FILTER + 4, 1);",
                "        }",
                "    }",
            ]),
        ),
    ]
}

/// The pass's text with the split (see [`places`]).
pub(super) fn trace_part(text: &str) -> String {
    let (mut out, nl) = super::splice_input(text);
    for (from, to) in places(nl) {
        if out.matches(from.as_str()).count() != 1 {
            tracing::error!(place = %from.lines().next().unwrap_or_default(), "screen probes: a place of the terms' log is not found once; not logged");
            return text.to_owned();
        }
        out = out.replacen(from.as_str(), &to, 1);
    }
    out
}

static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
static COUNTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The trace's slot 22: 1 on the first trace of each second with the switch (the one that counts), else 0.
pub(super) fn bit() -> u32 {
    if !on() {
        return 0;
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    if last.is_some_and(|t| now.duration_since(t).as_secs_f32() < 1.0) {
        return 0;
    }
    *last = Some(now);
    COUNTING.store(true, Relaxed);
    1
}

fn readback(device: &ID3D12Device) -> Option<ID3D12Resource> {
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation; the out pointer is ours.
    let result = unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 256,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut made,
        )
    };
    result.map_err(|e| tracing::warn!(error = %e, "screen probes: the terms' log readback could not be made")).ok()?;
    made
}

/// The line of the words `w` (a copy of a second ago).
fn line(w: &[u32; WORDS]) -> String {
    let probes = w[2 * TERMS].max(1) as f32;
    let rays = probes * 64.0;
    let mut sum = 0.0f32;
    let mut parts = Vec::new();
    for (k, name) in NAMES.iter().enumerate() {
        let mean = w[2 * k] as f32 / SCALE / probes;
        sum += mean;
        parts.push(format!("{name} {mean:.5} ({:.1} %)", 100.0 * w[2 * k + 1] as f32 / rays));
    }
    let filter = if w[2 * TERMS + 2] > 0 { format!("{:.5}", w[2 * TERMS + 1] as f32 / SCALE / w[2 * TERMS + 2] as f32) } else { "-".to_owned() };
    format!("{}; sum {sum:.5}; filter {filter}; probes {}", parts.join(", "), w[2 * TERMS])
}

/// After the counting trace's filter (its views still bound): the words copied back and set to zero; the copy of
/// the second before is read and said. `value` is the trace's constant 0, set again after the zeroing.
pub(super) fn after(list: &HostList, pass: &Pass, list7: &ID3D12GraphicsCommandList7, value: u32) {
    if !COUNTING.swap(false, Relaxed) {
        return;
    }
    static BACK: OnceLock<Option<ID3D12Resource>> = OnceLock::new();
    let Some(host) = crate::host::host() else { return };
    let Some(back) = BACK.get_or_init(|| readback(&host.device)).as_ref() else { return };
    if PENDING.swap(false, Relaxed) {
        let mut w = [0u32; WORDS];
        // SAFETY: our readback buffer, its copy recorded a second ago; `w` holds its bytes.
        unsafe {
            let mut data = std::ptr::null_mut();
            let range = D3D12_RANGE { Begin: 0, End: WORDS * 4 };
            if back.Map(0, Some(&range), Some(&mut data)).is_ok() && !data.is_null() {
                std::ptr::copy_nonoverlapping(data.cast::<u32>(), w.as_mut_ptr(), WORDS);
                back.Unmap(0, Some(&D3D12_RANGE::default()));
            }
        }
        tracing::info!(
            terms = %line(&w),
            "screen probes: the probes' light by term (LARP_PROBE_TERMS_LOG): for the probes inside a room, the mean light \
             a ray brings from each term (luminance, this frame's units: the scene's light x 1/k) and the share of rays it \
             answered; their sum; the filter's mean output for the same probes"
        );
    }
    let group = |g: &D3D12_GLOBAL_BARRIER| D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: g } };
    let to_copy = D3D12_GLOBAL_BARRIER { AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE, ..global(D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COPY) };
    let back_again = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_SOURCE,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
    };
    let l = &list.list();
    // SAFETY: an open list with our root signature bound; our live buffers, which the list holds; groups pointing at
    // live barriers; our pipeline.
    unsafe {
        list7.Barrier(&[group(&to_copy)]);
        l.CopyBufferRegion(back, 0, &pass.sky_mean, AT, (WORDS * 4) as u64);
        list7.Barrier(&[group(&back_again)]);
        let constants = [0u32, WORDS as u32];
        l.SetComputeRoot32BitConstants(P_CONSTANTS, 2, constants.as_ptr().cast(), 0);
        l.SetComputeRootUnorderedAccessView(P_WORDS, pass.sky_mean.GetGPUVirtualAddress() + AT);
        l.SetPipelineState(&pass.fill);
        l.Dispatch(1, 1, 1);
        // The trace's own constants 0 and 1 again for the programs after.
        let again = [value, 0u32];
        l.SetComputeRoot32BitConstants(P_CONSTANTS, 2, again.as_ptr().cast(), 0);
    }
    barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    list.keep(back);
    list.keep(&pass.sky_mean);
    PENDING.store(true, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::s;

    /// Off: no slot 22, and the text has none of the split. On: every place is found once and only adds lines
    /// (what was there stays, in order), with the world cache's part or without; the trace and the filter compile, and
    /// the pass's other programs are the same code.
    #[test]
    fn off_changes_nothing_and_on_only_adds() {
        for v in [None, Some(""), Some("0"), Some("2")] {
            assert!(!switch_on(v));
        }
        let off = super::super::source_with(false, false, &[]);
        assert!(!off.contains("terms_bits") && !off.contains("t_gs"));
        for (from, to) in places("\r\n") {
            assert!(to.contains(from.as_str()), "a place replaces what was there: {from}");
        }
        for defined in [&["PROBE_TERMS"][..], &["WORLD_CACHE", "PROBE_TERMS"][..]] {
            let on = super::super::source_with(false, false, defined);
            assert!(on.contains("InterlockedAdd(t_gn[primary], 1);") && on.contains("sky.InterlockedAdd(T_FILTER + 4, 1);"), "{defined:?}");
            for entry in [s!("trace"), s!("filter")] {
                crate::host::compile(&on, entry, s!("cs_5_1")).expect("compiles with the split");
            }
            for entry in [s!("place"), s!("fill"), s!("lamp_level"), s!("keep_view")] {
                let a = crate::host::compile(&off, entry, s!("cs_5_1")).expect("compiles");
                let b = crate::host::compile(&on, entry, s!("cs_5_1")).expect("compiles");
                assert_eq!(a, b, "the split changed a program it does not touch");
            }
        }
        // The line: means per probe and shares of 64 rays a probe.
        let mut w = [0u32; WORDS];
        w[0] = (0.25 * SCALE * 4.0) as u32;
        w[1] = 128;
        w[2 * TERMS] = 4;
        w[2 * TERMS + 1] = (0.375 * SCALE * 4.0) as u32;
        w[2 * TERMS + 2] = 4;
        let l = line(&w);
        assert!(l.starts_with("hits 0.25000 (50.0 %)") && l.contains("sum 0.25000") && l.contains("filter 0.37500"), "{l}");
    }
}
