//! Refuses to build aired-media with a libopus other than the one audiopus_sys vendors.
//!
//! aired/.cargo/config.toml tells audiopus_sys to skip pkg-config and build its vendored
//! libopus 1.3.1 statically. Cargo reads that file only when it runs from the aired/ directory,
//! and it cannot unset a variable: run from elsewhere, or with LIBOPUS_LIB_DIR / OPUS_LIB_DIR
//! set, audiopus_sys would link whatever libopus the machine has, and decoding would no longer
//! be the same everywhere. This build script stops such a build with the reason instead.
//! See docs/engine/building.md.

use std::env;

fn main() {
    for var in ["LIBOPUS_NO_PKG", "LIBOPUS_STATIC", "LIBOPUS_LIB_DIR", "OPUS_LIB_DIR"] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    for var in ["LIBOPUS_NO_PKG", "LIBOPUS_STATIC"] {
        if env::var_os(var).is_none() {
            panic!(
                "{var} is not set: build from the aired/ directory, whose .cargo/config.toml sets it \
                 (see docs/engine/building.md)"
            );
        }
    }
    for var in ["LIBOPUS_LIB_DIR", "OPUS_LIB_DIR"] {
        if env::var_os(var).is_some() {
            panic!(
                "{var} is set: audiopus_sys would link the libopus found there instead of the \
                 vendored libopus 1.3.1; unset it (see docs/engine/building.md)"
            );
        }
    }
}
