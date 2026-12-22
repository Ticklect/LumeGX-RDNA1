# Before a release: the translation manifest

The layer keeps two kinds of compiled work on a player's PC:

1. **Our translations** of the game's programs (`cache\shaders`). Each is kept under a key that stands for the
   translator that made it.
2. **The driver's compiled pipelines.** On Windows with an AMD card the code is in the driver's own cache, by what the
   driver was given: our translated program (DXIL), the root signature and the state. Our files in `cache\pipelines\blobs`
   only say that a pipeline was made once; they hold no code there.

`crates/larp-shader/translation-manifest.txt` belongs to the first. It says which translator sources were checked, and on
which kinds of host. A build whose sources match it keys translations by an epoch and a few revision numbers
(`crates/larp-shader/src/emit/key.rs`), which only change when the output does. A build whose sources do not match keys
them by the sources: every edit of the translator, one that changes no output too, then translates everything again on
every player's PC.

## The release step

After the last change to `crates/larp-shader` or `crates/larp-gpu/src/shader_cache.rs`, with nothing else heavy running:

```bat
set LARP_CHECK_THREADS=16
cargo test -p larp-gpu --release --lib shader_manifest::translation_manifest -- --ignored --nocapture
```

It needs no game and no graphics card, and takes 5 to 10 minutes on 16 threads. The first run on a PC also needs
`LARP_CHECK_CORPUS=<cache folder>\pipelines\created-shaders.bin`, which it copies to
`%LOCALAPPDATA%\larp-shader-check`. Keep that folder: it also holds the last results per program, which the next run
compares with. Never commit anything from it.

- **"manifest written":** commit `translation-manifest.txt`, then make the release build from that commit.
- **"FAILS, ... make something else with the same key":** the output changed. If the change is meant, raise `EPOCH` in
  `key.rs` (or only the revision of the path that changed, where just some hosts take it), and run it again. If it is not
  meant, the named programs show what broke.

**Check the build:** `cargo build --release -p larp` must not print `translation-manifest.txt is not for these sources`
nor `the translation manifest is not for this shader_cache.rs`. In a run's log the line to look for is
`shader cache: keyed by the translator's epoch and revisions`; `keyed by the translator's sources` gives the reason after
`why`.

Do not edit the manifest by hand. After a merge that touches the translator, run the step again: a manifest merged from
two branches is for neither.

## What a player's update makes again

| The update | Our translations | The driver's compiles |
| --- | --- | --- |
| Manifest valid, same epoch and revisions | none (a program whose rule by hash changed: that one) | none, or that program's |
| Manifest valid, epoch raised | all, once | only the programs whose output changed |
| Manifest not for the sources | all, and again at every update with a translator edit | only the programs whose output changed |
| New graphics driver, or its cache cleared | none | all |
| A switch the translator reads changed (`larp_shader::SWITCHES`) | all, once per setting | the programs whose output changed |

The manifest saves the translation only. Over the whole game that is about a ninth of the work of a first start, some
20 minutes of one processor thread. The driver's part, the other eight ninths, is saved by the output staying the same
byte for byte: the driver then finds its own copy, and the start passes over what it has a file for. So a change to the
translator that touches many programs costs players far more than the missing manifest does; collect such changes in one
release instead of spreading them.

A host with settings none of the manifest's profiles has (`HOSTS` in `crates/larp-gpu/src/shader_manifest.rs`: an RX 9000
card, the same with our bench switches, an RX 5000 card) always keys by the sources. That holds today for RX 6000 and 7000
cards, Intel and NVIDIA, and for any translator switch set by hand. To add a host, take its values from the log's
`this host's translation settings` line of a real run.
