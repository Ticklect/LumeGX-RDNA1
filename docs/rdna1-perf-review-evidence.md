# Evidence — LumeGX 1.0.11 RDNA1 optimisation candidate (private)

Source of truth: dots/Astra repaired Moonshot chain only
(base 639af72 → combined-v3-reviewed → windows-validation-fixes →
six-worker combined-final → architecture-combined). Original
combined-v2/patches used for tracing intent only; no old code copied
into branch-prep commits. Pieces only in old code are flagged, not
included.

## Windows validation

- 972 native tests passed, 0 failed, 52 intentionally skipped
  (core 66 + GPU 683 + launcher 223).
- Full workspace type-check passed, normal and diagnostics modes.
- Caveat: that gate predates the six-worker and Moonshot rounds;
  those need a fresh Windows check/test before release claims.

## s1og's RX 5700 XT gameplay (dots session, reported)

- Peak VRAM 5,921 MB, never over budget, no automatic texture
  downgrade logged.
- Warmed run: 29.1 FPS gameplay average (previously 26.4 in an
  earlier run); frames >50 ms 4.3% → 1.0%.
- Earlier heavy-scene run: 26.2 FPS at 5–7k draws, peak 6,022 MB;
  pipeline compilation stutters present (1.53 s + 1.29 s mesh
  pipeline waits while driving).

## Stock vs patched comparison (unpaired, not controlled)

Final 10 minutes, stock 1.0.11 vs patched:
- Median VRAM 7,069 → 6,115 MB (−954 MB)
- Over-budget samples 60/60 → 0/58
- Alias pool final samples 1,230 → 627 MB
- 5–7k draws: 25.8 → 28.4 FPS; CPU prep 4.12 → 4.03 ms
- Frames >50 ms at that load 0.53% → 1.54% (worse; cold caches)
- Stock auto-dropped textures two levels under pressure; patched one.

## Honest caveats

- Warmed vs cold shader/pipeline caches differ between runs.
- Mixed scenes/routes/driving; effective crowd/traffic not identical.
- Not a controlled A/B: no causal FPS/VRAM claim, no 1%/0.1% lows
  inference from coarse windows.
- Unsafe alias reclaim was later disabled (reader-release interlock):
  VRAM saving must be re-measured on the final candidate.
- Picture quality: defaults restored, risky experiments opt-in/off;
  formal IQ gate + same-settings RDNA1 A/B still required.
- Sustained-OOM texture issue remains a release blocker.
- Nothing pushed from branch-prep without s1og saying "make it".
