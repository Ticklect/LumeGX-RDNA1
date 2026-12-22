//! The game on the player's Discord profile (`LARP_DISCORD=1`, off when not set): its name, its
//! icon and the time played, while the title runs ([`larp_net::discord`]). The player sets
//! nothing up.
//!
//! Discord's own panel (the game's icon and name above the player's, clips, streaming) goes by its
//! game detection instead, which does not know `larp.exe`: the player adds it once, under Registered
//! Games, where Discord names it by its window. The window therefore goes by a name that stays
//! ([`WINDOW`]), without the frame rate (F9 shows it).

use larp_net::discord::{Card, Presence, WINDOW, now};

/// The title whose name and icon these are (`MicrosoftGame.config`); another one shows nothing.
const TITLE: u32 = 0x7952_987A;

/// Starts the presence of the title `id`, if `LARP_DISCORD` asks for it. Never fails the run.
pub fn start(id: u32) {
    if id != TITLE || !larp_core::switch::on("LARP_DISCORD") {
        return;
    }
    larp_gpu::name_window(WINDOW);
    let mut presence = Presence::saying(|what| tracing::info!("discord: {what}"));
    presence.want(Some(Card::game(now())));
    // Until the process ends, which takes it away.
    std::mem::forget(presence);
    println!("discord        asked for (LARP_DISCORD): shown while Discord is open");
}
