//! Bake-off harness: starts the output process and stand-in engines, injects faults, applies
//! load, analyses what was played and summarises the results.

pub mod analyze;
pub mod content;
pub mod faults;
pub mod load;
pub mod procs;
pub mod proof;
pub mod report;
pub mod results;
pub mod station;
