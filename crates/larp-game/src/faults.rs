//! Places in the title's code where a fault says more than its address
//! (`larp_loader::title_faults`), by build.

use larp_loader::{BadRead, Interpreter, NoFile, Places, Step};

const FAULTS: &[(&str, Places)] = &[(
    "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
    Places {
        // sub_143DE2550(thread). One way in, sub_143DE1F10: the title calls
        // a script function, each frame's update, a finished request's and
        // a waiting script's next step alike.
        interpreter: Interpreter { start: 0x3DE_2550, end: 0x3DE_9BAB, thread_at: 0x58, frame: 0x48 },
        steps: &[
            // sub_140810F10, a task that follows a synchronised scene: it
            // asks the scene (+0x780) for its phase, moves the ped, which
            // can end and clear the scene, and asks again. On at its "the
            // scene is over".
            Step { at: 0x81_104F, to: 0x81_1082, what: "a synchronised scene that ended while its task ran; the task ends" },
        ],
        files: &[
            // sub_142236E00: no archive of the game's own list was found
            // (it looks for packcache:/appdata0.rpf, the first it opens).
            NoFile { at: 0x223_7178, file: "appdata0.rpf" },
            // sub_145815270: the vehicles' list (transportinfo) was found
            // in an archive but could not be loaded.
            NoFile { at: 0x581_528D, file: "one of the .rpf archives (the list of vehicles in it could not be loaded)" },
        ],
        // stream_ds_enqueue_page: a read asked of a file ends inside one of
        // its compressed blocks, so its table of blocks and what the title
        // knows of the texture in it do not agree.
        reads: &[BadRead { at: 0x4FF_D879 }],
    },
)];

/// The places of the build with this hash.
pub fn faults(blake3_hex: &str) -> Option<Places> {
    FAULTS.iter().find(|(hash, _)| *hash == blake3_hex).map(|(_, places)| *places)
}
