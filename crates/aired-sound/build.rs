//! With feature `portaudio`: builds the vendored PortAudio (git submodule
//! `third_party/portaudio`, tag v19.7.0) as a static library with CMake, links it and the OS
//! libraries it needs, and generates its Rust bindings with bindgen into `OUT_DIR/pa_sys.rs`.
//! Without the feature it does nothing.
//!
//! Needs CMake, a C compiler and libclang (for bindgen); on Linux also the ALSA headers
//! (libasound2-dev). PortAudio's JACK host is built only with the feature `portaudio-jack`
//! (needs libjack-jackd2-dev, and links libjack); otherwise it is off whatever is installed, so
//! the link set does not depend on the build machine.
//!
//! `AIRED_PORTAUDIO_CHECK_ONLY=1` skips the C build and only generates the bindings, so that
//! `cargo check --target <another OS>` works on a machine with no C compiler for that target.
//! A crate built that way type-checks but cannot be linked.
//!
//! On Linux with cpal or PortAudio it also compiles `src/alsa_quiet.c` (with the `cc` crate) and
//! links libasound: a variadic no-op ALSA error handler that `aired_sound::backend` installs.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    alsa_quiet();
    #[cfg(feature = "portaudio")]
    portaudio::build();
}

/// The ALSA error-handler shim, for Linux targets with an ALSA-using backend.
fn alsa_quiet() {
    let linux = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "linux");
    let alsa_backend = std::env::var_os("CARGO_FEATURE_CPAL").is_some()
        || std::env::var_os("CARGO_FEATURE_PORTAUDIO").is_some();
    if !(linux && alsa_backend) {
        return;
    }
    println!("cargo:rerun-if-changed=src/alsa_quiet.c");
    cc::Build::new().file("src/alsa_quiet.c").warnings(true).compile("aired_alsa_quiet");
    println!("cargo:rustc-link-lib=asound");
}

#[cfg(feature = "portaudio")]
mod portaudio {
    use std::env;
    use std::path::{Path, PathBuf};

    const CHECK_ONLY: &str = "AIRED_PORTAUDIO_CHECK_ONLY";

    pub fn build() {
        let manifest = env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
        let manifest = PathBuf::from(manifest);
        let src = manifest.join("../../third_party/portaudio");
        if !src.join("CMakeLists.txt").is_file() {
            panic!(
                "PortAudio source missing at {}: run `git submodule update --init` \
                 (or build aired-sound with --no-default-features --features cpal)",
                src.display()
            );
        }
        for p in ["CMakeLists.txt", "cmake_support", "include", "src"] {
            println!("cargo:rerun-if-changed={}", src.join(p).display());
        }
        println!("cargo:rerun-if-env-changed={CHECK_ONLY}");
        let os = env::var("CARGO_CFG_TARGET_OS").expect("CARGO_CFG_TARGET_OS");
        let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));

        if env::var_os(CHECK_ONLY).is_none_or(|v| v.is_empty() || v == "0") {
            build_c(&src, &out, &os);
        } else {
            println!("cargo:warning=PortAudio C build skipped (check only)");
        }
        bindings(&src, &out, &os);
    }

    /// Static PortAudio via CMake, installed into OUT_DIR; then the link lines.
    fn build_c(src: &Path, out: &Path, os: &str) {
        let jack = if cfg!(feature = "portaudio-jack") { "ON" } else { "OFF" };
        let mut config = cmake::Config::new(src);
        if os != "windows" && os != "macos" {
            // PortAudio's CMake builds JACK in whenever it finds the headers; decide it here.
            config.define("PA_USE_JACK", jack);
        }
        let dst = config
            .out_dir(out)
            // Optimised even in debug builds: it is the audio path, and NDEBUG keeps PortAudio's
            // asserts out of it. It also keeps MSVC on the release C runtime that Rust links.
            .profile("Release")
            // v19.7.0 declares cmake_minimum_required(2.8), which CMake 4 refuses.
            .define("CMAKE_POLICY_VERSION_MINIMUM", "3.5")
            .define("PA_BUILD_SHARED", "OFF")
            .define("PA_BUILD_STATIC", "ON")
            .define("PA_BUILD_TESTS", "OFF")
            .define("PA_BUILD_EXAMPLES", "OFF")
            // ASIO only with Steinberg's SDK, which is never vendored (Task 11).
            .define("PA_USE_ASIO", "OFF")
            // Name the static library plain `portaudio` with MSVC too, and keep MSVC on the
            // dynamic C runtime (/MD) like Rust (PortAudio's default is /MT).
            .define("PA_LIBNAME_ADD_SUFFIX", "OFF")
            .define("PA_DLL_LINK_WITH_STATIC_RUNTIME", "OFF")
            .build();
        println!("cargo:rustc-link-search=native={}", dst.join("lib").display());
        println!("cargo:rustc-link-lib=static=portaudio");

        // The Windows and macOS arms (and the MSVC options above) are written from PortAudio's
        // CMakeLists.txt but have never been compiled or run: this was built on Linux only.
        match os {
            "windows" => {
                // dsound: PortAudio's DirectSound host is built in (PA_USE_DS defaults ON).
                for lib in ["winmm", "ole32", "uuid", "setupapi", "dsound"] {
                    println!("cargo:rustc-link-lib={lib}");
                }
            }
            "macos" => {
                let frameworks =
                    ["CoreAudio", "AudioToolbox", "AudioUnit", "CoreFoundation", "CoreServices"];
                for fw in frameworks {
                    println!("cargo:rustc-link-lib=framework={fw}");
                }
            }
            _ => {
                // Link exactly what CMake built in (ALSA when found; JACK as chosen above).
                let cache = std::fs::read_to_string(out.join("build/CMakeCache.txt"))
                    .expect("reading PortAudio's CMakeCache.txt");
                let on = |opt: &str| cache.lines().any(|l| l == format!("{opt}:BOOL=ON"));
                if on("PA_USE_ALSA") {
                    println!("cargo:rustc-link-lib=asound");
                }
                if on("PA_USE_JACK") {
                    println!("cargo:rustc-link-lib=jack");
                }
                println!("cargo:rustc-link-lib=m");
                println!("cargo:rustc-link-lib=pthread");
            }
        }
    }

    fn bindings(src: &Path, out: &Path, os: &str) {
        let include = src.join("include");
        let mut header = String::from("#include \"portaudio.h\"\n");
        if os == "windows" {
            header.push_str("#include \"pa_win_wasapi.h\"\n");
        }
        bindgen::Builder::default()
            .header_contents("aired_pa.h", &header)
            .clang_arg(format!("-I{}", include.display()))
            .allowlist_function("Pa.*")
            .allowlist_type("Pa.*|PaWasapi.*|pa.*")
            .allowlist_var("Pa.*|PaWasapi.*|pa.*")
            .default_enum_style(bindgen::EnumVariation::Consts)
            .prepend_enum_name(false)
            .rust_target(bindgen::RustTarget::stable(85, 0).expect("Rust 1.85 target"))
            .rust_edition(bindgen::RustEdition::Edition2024)
            .layout_tests(true)
            .generate_comments(false)
            .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
            .generate()
            .expect("generating PortAudio bindings")
            .write_to_file(out.join("pa_sys.rs"))
            .expect("writing PortAudio bindings");
    }
}
