//! Aired's renderer, part one: the timeline. Which item plays from which file frame, at which
//! program frame and gain, worked out from the logs, the library index and the skip list
//! alone, so two engines that never talk to each other build the same timeline.

mod skips;
mod timeline;

pub use skips::{SKIPS_FILE, Skip, append_skip, read_skips};
pub use timeline::{
    DropReason, Dropped, Env, FRAMES_PER_BLOCK, Outcome, Placed, RenderError, Settings, Timeline,
    segment_for, segment_for_env,
};
