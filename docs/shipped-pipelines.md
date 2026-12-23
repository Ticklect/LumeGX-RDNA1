# The shipped list of pipelines

`crates/larp-game/src/hot_pipelines/<title build>.txt` names the pipelines a first start makes before the player gets
into the world (`LARP_PIPELINE_HOLD=drawn`). It is part of the build. Make it anew before each release, from the newest
play logs.

A first start is held for more than the list. Whatever the title creates before its world and is not a material of the
world is made too, in every state: the interface, videos, title cards, the passes over the picture, compute, people,
depth and shadow passes; and each material of the world that takes the driver half a second or more. The layer tells these
by the names of their programs and by the time expected (`Pending::base_place` in `pipeline/make.rs`), so a new build of
the title needs no list for them.

| Kind | What | At a first start |
| --- | --- | --- |
| `g`, `c` | what draws and dispatches of our own PCs asked for | held for, kept in memory |
| `q` | pipelines whose fading variant was asked for | the ordinary one as `g`; the variant with the base set |
| `b` | the base set: one pipeline for each shader that players' games waited for, and for the depth, shadow and prepass shaders of the same materials, which are too short for the logs to name | held for before the families above, then let go: the graphics driver keeps the compiled shader |
| `l` | a pipeline whose shaders the title uses in another state too (tinted glass, hair, a target of its own), which it creates only at that draw, and the fields of the state that change | the late one is made from this one, held for |
| `n` | what is likely next, by how many players waited for its material and technique | first in the background, and in the hold of a PC that is done early |
| `t` | compile times | the longest first |

## Steps

1. Play the places the release is about on our own PCs with the list of creations complete (one start that got into the
   world). Their caches (`cache\pipelines`) then hold `created-pipelines.bin`, `created-shaders.bin` and the lists of
   what was drawn.
2. Write the table of all the title creates (about 99,000 lines, private: it names the title's shaders):

   ```
   set LARP_LIST_BENCH_DIR=<cache\pipelines of a PC>
   set LARP_LIST_OUT=<a file outside the repository>
   cargo test --release -p larp-gpu --lib -- --ignored the_creations_as_a_table --nocapture
   ```

   Its lines are in the order created. What the title creates only in play cannot be made ahead by its key: `--first` of the
   script (83,498 for build 1.0.2.1: the `listed=` most second starts have) parts the two. Its `state` column has
   each pipeline's state; from it the script finds the early sibling of a late one and writes a line `l` with what
   changes (`GraphicsState::patched`). Depth bias alone makes no line: those are the sun's shadows in another quality
   setting, created by the thousand when the setting changes.

3. Rank on the older log sets and check on the newest, which says how much waiting each length of the set would cover:

   ```
   py -3 -I tools/shipped_pipelines.py --table <table> --logs <older sets> --own <cache\pipelines ...> --check <newest set>
   ```

4. Make the list from all of them with `--write`. Give the older sets too: what a release holds for is waited for no more,
   so newer logs do not name it (what is in `b` stays there in any case). `--base-s` and `--next-s` set the lengths in
   seconds of driver time; 300 s of it are about 65 s on a 6-core processor with an RX 5700 XT.
5. `cargo test --release -p larp-gpu --lib shipped`, and with `LARP_LIST_BENCH_DIR` set
   `-- --ignored the_shipped_keys`: each key, and each late form, is one the title creates. Then, alone,
   `-- --ignored what_a_first_start_is_held_for --nocapture` (with `LARP_PIPELINE_HOLD=drawn`): what the hold makes, by lane and family.
6. Check it in play: a first start, then a cutscene. The log names each interface, video, picture, compute, people, depth or
   shadow pipeline that was drawn and not made before the world ("drawn for the first time and not made before the world"),
   and counts all first draws ("drawn or dispatched for the first time in play, so far").

The logs are read in memory and only shader hashes are taken from them. Nothing of whose they are is written or printed;
do not commit the logs or the table.
