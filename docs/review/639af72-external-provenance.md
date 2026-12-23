# Origin evidence and publication hold: local 1.0.11 candidate

This ledger covers the external-idea claims identified during review of
combined-v2 (base 639af729ff90d8241d82d04825c17ad79a7a0f98). It is not a
licence clearance for the entire patch. The owner's rule for new external
ideas is GPL-3.0-or-later, with attribution. Repository-level licence text is
not proof that every file or third-party contribution has that grant.

## Evidence pinned to versions

| Item | What the record establishes | What it does not establish |
| --- | --- | --- |
| [LumeGX 1.0.11 manifest](https://github.com/gabztoo/LumeGX-RDNA1/blob/639af729ff90d8241d82d04825c17ad79a7a0f98/Cargo.toml#L9) | The base workspace declares GPL-3.0-or-later. | The source or licence of any newly imported idea. |
| [Clancy 1.11.0 manifest](https://github.com/ka1qux/clancy-larp/blob/5f759833b88acff6acec06dfa9a7ebbbf49d8352/Cargo.toml#L9) | That revision declares GPL-3.0-or-later. | That this was the revision consulted or that any particular body of code is covered. |
| [Base launcher profile credits](https://github.com/gabztoo/LumeGX-RDNA1/blob/639af729ff90d8241d82d04825c17ad79a7a0f98/docs/launcher-profiles.md) | Credits for the AURIX RX profile values predate this change. | The shorthand “GPL-3.0” is not evidence for the owner's “or later” requirement for new material. Do not remove the inherited credit. |

## Do not submit these changes until the listed evidence is supplied

- Root-binding span elision and adjacent-list coalescing: the comments in
  `crates/larp-gpu/src/perf_flags.rs` name “EXTERNAL #9” and a
  NoMesh/LowSpec/Vodka lineage. Treat the licence and derivation claim as
  **unverified**. Do not recover inaccessible upstream material from a mirror.
- Size-classed texture heaps: `crates/larp-gpu/src/texheap.rs` attributes
  the idea to unspecified forks. The projects, authors, files and versions
  consulted are **unknown**.
- Heap bytes by place: the source/README identifies larpcity/larp #6847,
  Sergey Aksenov and gamingwithhomie via Clancy; an independent LumeGX
  encoding is claimed. Retain these credits; the actual approved source
  revision, path and per-file grant still need verification.
- For any newly adopted profile values, availability matters separately
  from attribution. Distinguish inherited settings from changed values against
  the pinned base, and link any new external inputs individually.

For each item, the contributor should record the exact accessible repository,
commit, file/lines, upstream credit, applicable grant at that commit, and
which parts were adopted or independently written. Retain existing notices.
If the record cannot be produced, split out or independently replace that
change with the owner's agreement. Merely relabelling it as original, passing
tests, or spotting a similar implementation in a GPL project does not clear it.

## Independent sign-off

1. A reviewer other than the integrator checks the supplied records against the
   exact final diff, updates unresolved entries and records the final patch hash.
   Check the deferred recommended-settings patch was not reintroduced.
2. Check text applicability separately from Windows/MSVC type-checks and tests.
   Apply the thread-policy and descriptor-epoch test patches only on their
   stated prerequisites. Record intentional ignores independently of passes.
3. Require matching-settings hardware A/B on RDNA1 with screenshot, temporal
   and stability checks before reporting FPS or visual parity. Do not infer
   those results from a source audit or a cloud build.
4. Keep the candidate local; no pushes, pull requests or CI dispatch before
   explicit owner approval.
