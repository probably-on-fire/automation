//! Aired's renderer. The timeline: which item plays from which file frame, at which program
//! frame and gain, worked out from the logs, the library index and the skip list alone, so two
//! engines that never talk to each other build the same timeline. The block renderer: the
//! samples of any 10 ms block, mixed from the files that timeline places, bit-identical
//! whichever engine renders it and whatever it rendered before. The stop / resume list: blocks
//! of silence, the same in both engines.

mod commands;
mod planner;
mod renderer;
mod skips;
mod timeline;
mod voice;

pub use commands::{COMMANDS_FILE, Hold, HoldRecord, append_hold, read_holds, stopped_at};
pub use planner::{FRAMES_PER_DAY, LOOK_BACK_FRAMES, NewRecord, Planner, RecordKind, Stretch};
pub use renderer::{DEFAULT_PREPARE_BUDGET, RenderEvent, Renderer};
pub use voice::{DecodeObserver, DecodePhase};
pub use skips::{SKIPS_FILE, Skip, append_skip, read_skips};
pub use timeline::{
    DropReason, Dropped, FRAMES_PER_BLOCK, Outcome, Placed, RenderError, Settings, Timeline,
    segment_containing, segment_for,
};
