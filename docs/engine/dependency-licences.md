# Dependency licences

Made by: `python3 scripts/dependency-licences.py > docs/engine/dependency-licences.md` (from the `aired/` folder), which reads `cargo metadata --format-version 1 --all-features --offline --locked` for the current `Cargo.lock`.

Generated 2026-12-11. Every package Cargo resolves is listed, with every optional feature switched on (so the packages behind a build option, such as `aired-sound/pipewire`, are here too), for every target (Linux and Windows), including build and dev dependencies; some are never compiled on a given host or build. Run the script again after any change to `Cargo.lock`.

Accepted without asking: 0BSD, Apache-2.0, BSD-2-Clause, BSD-3-Clause, BSL-1.0, CC0-1.0, ISC, MIT, MIT-0, MPL-2.0, Unicode-3.0, Unicode-DFS-2016, Unlicense, Zlib (with LLVM-exception). A package is flagged when its licence expression names anything else, even on the side of an OR that we do not use.

Our own crates (14, not listed): aired-bakeoff, aired-engine, aired-fallback, aired-library, aired-log, aired-media, aired-output, aired-proc, aired-remote, aired-render, aired-ring, aired-sound, aired-station, aired-testsource.

## Flagged

- fiat-crypto 0.3.0: `MIT OR Apache-2.0 OR BSD-1-Clause` (flagged: BSD-1-Clause). An OR choice; Aired takes it under MIT OR Apache-2.0 (BSD-1-Clause is a BSD licence in any case). In Cargo.lock only because curve25519-dalek (through snow) names it as an optional backend; never compiled for Linux or Windows on x86-64 or ARM64. (Looked at by track LIVE-C, 2026-12-11; scripts/dependency-licences.py has no note for it yet, so running the script again brings back "Not yet looked at".)
- r-efi 6.0.0: `MIT OR Apache-2.0 OR LGPL-2.1-or-later` (flagged: LGPL-2.1-or-later). An OR choice; Aired takes it under MIT OR Apache-2.0. Only compiled for UEFI targets (through getrandom), never for Linux or Windows.

## Added with snow (2026-12-11, track LIVE-C)

Owner-approved: `snow` 0.10.3 for the phone-to-station link (`aired-remote`), with only `std`, `default-resolver`, `use-curve25519`, `use-chacha20poly1305` and `use-blake2` switched on.

- Compiled into Aired (15 new packages): snow, blake2, chacha20poly1305, aead, cipher, inout, poly1305, universal-hash, ctutils, cmov, curve25519-dalek, curve25519-dalek-derive (build time), subtle, and at build time only rustc_version and semver (already in the list for other packages' optional features). digest, block-buffer, crypto-common, hybrid-array, typenum, chacha20, cpufeatures and cfg-if are compiled for it too and were already listed.
- In Cargo.lock only, never compiled (Cargo locks every optional dependency of snow and of what it uses, switched on or not): base16ct, base64ct, blake3, constant_time_eq, cpubits, crypto-bigint, der, ecdsa, elliptic-curve, ff, fiat-crypto, getrandom 0.2.17, group, hkdf, hmac, p256, pkcs8, primefield, primeorder, ring, sec1, serdect, sha2, signature, spki, untrusted, wasi, windows-sys 0.52.0, windows-targets and its seven windows_* parts, wnaf, zeroize. ring (Apache-2.0 AND ISC) contains C and assembly; it is behind snow's `ring-resolver` feature, which Aired does not switch on.

## Notices that must ship with the binaries (added with snow)

BSD-3-Clause asks that a binary carries the copyright notice, the list of conditions and the disclaimer "in the documentation and/or other materials provided with the distribution". Two packages that are compiled into Aired through snow are under it, so their licence texts go into whatever ships with the programs, the same duty Aired already has for libopus below:

- curve25519-dalek 5.1.0: BSD-3-Clause. Copyright (c) 2016-2021 isis agora lovecruft, (c) 2016-2021 Henry de Valence, (c) 2025-2026 The Beneficial AI Foundation (the first lines of the package's `LICENSE` file, which also carries notices for the code it derives from; ship the whole file).
- subtle 2.6.1: BSD-3-Clause. Copyright (c) 2016-2017 Isis Agora Lovecruft, Henry de Valence, and (c) 2016-2024 Isis Agora Lovecruft (the package's `LICENSE` file; ship the whole file).

Take the texts from the packages' own `LICENSE` files in the Cargo registry at the locked versions, not from this summary. (Written by hand by track LIVE-C, 2026-12-11, fix round 1; scripts/dependency-licences.py does not write this section, so running the script again removes it until the script is taught to.)

## C libraries built from source

- audiopus_sys 0.2.2: libopus 1.3.1 (static feature): BSD-3-Clause (opus/COPYING; Xiph.Org, Skype Limited, Octasic, Jean-Marc Valin and others), subject to the royalty-free patent licences of Xiph.Org, Microsoft and Broadcom that COPYING names (IETF IPR disclosures 1524, 1914, 1526).
- libsqlite3-sys 0.30.1: SQLite (bundled feature): public domain.

## All third-party packages (291)

| Package | Version | Licence |
|---|---|---|
| aead | 0.6.1 | MIT OR Apache-2.0 |
| ahash | 0.8.15 | MIT OR Apache-2.0 |
| aho-corasick | 1.1.5 | Unlicense OR MIT |
| alsa | 0.11.0 | Apache-2.0/MIT |
| alsa-sys | 0.4.0 | MIT |
| annotate-snippets | 0.11.5 | MIT OR Apache-2.0 |
| anstream | 1.0.1 | MIT OR Apache-2.0 |
| anstyle | 1.0.15 | MIT OR Apache-2.0 |
| anstyle-parse | 1.0.1 | MIT OR Apache-2.0 |
| anstyle-query | 1.1.6 | MIT OR Apache-2.0 |
| anstyle-wincon | 3.0.12 | MIT OR Apache-2.0 |
| arrayvec | 0.7.9 | MIT OR Apache-2.0 |
| audio-codec-algorithms | 0.8.1 | 0BSD OR Apache-2.0 |
| audioadapter | 5.0.0 | MIT OR Apache-2.0 |
| audioadapter-buffers | 5.2.0 | MIT OR Apache-2.0 |
| audioadapter-sample | 5.2.0 | MIT OR Apache-2.0 |
| audiopus_sys | 0.2.2 | ISC |
| autocfg | 1.5.1 | Apache-2.0 OR MIT |
| base16ct | 1.0.0 | Apache-2.0 OR MIT |
| base64ct | 1.8.3 | Apache-2.0 OR MIT |
| bindgen | 0.72.1 | BSD-3-Clause |
| bindgen | 0.73.2 | BSD-3-Clause |
| bitflags | 1.3.2 | MIT/Apache-2.0 |
| bitflags | 2.13.2 | MIT OR Apache-2.0 |
| blake2 | 0.11.0 | MIT OR Apache-2.0 |
| blake3 | 1.8.9 | CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception |
| block-buffer | 0.12.2 | MIT OR Apache-2.0 |
| block2 | 0.6.2 | MIT |
| bumpalo | 3.20.4 | MIT OR Apache-2.0 |
| bytemuck | 1.25.2 | Zlib OR Apache-2.0 OR MIT |
| bytes | 1.12.2 | MIT |
| cc | 1.12.0 | MIT OR Apache-2.0 |
| cexpr | 0.6.0 | Apache-2.0/MIT |
| cfg-expr | 0.20.11 | MIT OR Apache-2.0 |
| cfg-if | 1.0.5 | MIT OR Apache-2.0 |
| chacha20 | 0.10.2 | MIT OR Apache-2.0 |
| chacha20poly1305 | 0.11.0 | Apache-2.0 OR MIT |
| cipher | 0.5.2 | MIT OR Apache-2.0 |
| clang-sys | 1.9.1 | Apache-2.0 |
| clap | 4.6.10 | MIT OR Apache-2.0 |
| clap_builder | 4.6.10 | MIT OR Apache-2.0 |
| clap_derive | 4.6.9 | MIT OR Apache-2.0 |
| clap_lex | 1.1.2 | MIT OR Apache-2.0 |
| cmake | 0.1.58 | MIT OR Apache-2.0 |
| cmov | 0.5.4 | Apache-2.0 OR MIT |
| colorchoice | 1.0.6 | MIT OR Apache-2.0 |
| combine | 4.6.9 | MIT |
| const-oid | 0.10.3 | Apache-2.0 OR MIT |
| constant_time_eq | 0.6.2 | CC0-1.0 OR MIT-0 OR Apache-2.0 |
| cookie-factory | 0.3.3 | MIT |
| coreaudio-rs | 0.14.2 | MIT/Apache-2.0 |
| cpal | 0.18.2 | Apache-2.0 |
| cpubits | 0.1.1 | MIT OR Apache-2.0 |
| cpufeatures | 0.3.2 | MIT OR Apache-2.0 |
| crypto-bigint | 0.7.12 | Apache-2.0 OR MIT |
| crypto-common | 0.2.2 | MIT OR Apache-2.0 |
| ctutils | 0.4.9 | Apache-2.0 OR MIT |
| curve25519-dalek | 5.1.0 | BSD-3-Clause |
| curve25519-dalek-derive | 0.1.1 | MIT/Apache-2.0 |
| dasp_frame | 0.11.0 | MIT OR Apache-2.0 |
| dasp_sample | 0.11.0 | MIT OR Apache-2.0 |
| data-encoding | 2.11.1 | MIT |
| der | 0.8.3 | Apache-2.0 OR MIT |
| deranged | 0.5.9 | MIT OR Apache-2.0 |
| digest | 0.11.3 | MIT OR Apache-2.0 |
| dispatch2 | 0.3.1 | Zlib OR Apache-2.0 OR MIT |
| ebur128 | 0.1.11 | MIT |
| ecdsa | 0.17.1 | Apache-2.0 OR MIT |
| either | 1.19.0 | MIT OR Apache-2.0 |
| elliptic-curve | 0.14.3 | Apache-2.0 OR MIT |
| encoding_rs | 0.8.35 | (Apache-2.0 OR MIT) AND BSD-3-Clause |
| equivalent | 1.0.3 | Apache-2.0 OR MIT |
| errno | 0.3.15 | MIT OR Apache-2.0 |
| extended | 0.1.0 | MIT |
| fallible-iterator | 0.3.0 | MIT/Apache-2.0 |
| fallible-streaming-iterator | 0.1.9 | MIT/Apache-2.0 |
| fastrand | 2.5.0 | Apache-2.0 OR MIT |
| ff | 0.14.0 | MIT/Apache-2.0 |
| fiat-crypto | 0.3.0 | MIT OR Apache-2.0 OR BSD-1-Clause **(flagged)** |
| find-msvc-tools | 0.1.16 | MIT OR Apache-2.0 |
| futures-core | 0.3.34 | MIT OR Apache-2.0 |
| futures-task | 0.3.34 | MIT OR Apache-2.0 |
| futures-util | 0.3.34 | MIT OR Apache-2.0 |
| gethostname | 1.1.0 | Apache-2.0 |
| getrandom | 0.2.17 | MIT OR Apache-2.0 |
| getrandom | 0.4.3 | MIT OR Apache-2.0 |
| glob | 0.3.4 | MIT OR Apache-2.0 |
| group | 0.14.0 | MIT/Apache-2.0 |
| hashbrown | 0.14.5 | MIT OR Apache-2.0 |
| hashbrown | 0.17.2 | MIT OR Apache-2.0 |
| hashlink | 0.9.1 | MIT OR Apache-2.0 |
| heck | 0.5.0 | MIT OR Apache-2.0 |
| hkdf | 0.13.0 | MIT OR Apache-2.0 |
| hmac | 0.13.0 | MIT OR Apache-2.0 |
| http | 1.6.0 | MIT OR Apache-2.0 |
| httparse | 1.10.1 | MIT OR Apache-2.0 |
| hybrid-array | 0.4.16 | MIT OR Apache-2.0 |
| indexmap | 2.14.2 | Apache-2.0 OR MIT |
| inout | 0.2.6 | MIT OR Apache-2.0 |
| is_terminal_polyfill | 1.70.2 | MIT OR Apache-2.0 |
| itertools | 0.13.0 | MIT OR Apache-2.0 |
| itoa | 1.0.19 | MIT OR Apache-2.0 |
| jack | 0.13.5 | MIT |
| jack-sys | 0.5.1 | MIT OR Apache-2.0 |
| jni | 0.22.4 | MIT OR Apache-2.0 |
| jni-macros | 0.22.4 | MIT OR Apache-2.0 |
| jni-sys | 0.3.1 | MIT OR Apache-2.0 |
| jni-sys | 0.4.1 | MIT OR Apache-2.0 |
| jni-sys-macros | 0.4.1 | MIT OR Apache-2.0 |
| js-sys | 0.3.107 | MIT OR Apache-2.0 |
| lazy_static | 1.5.1 | MIT OR Apache-2.0 |
| libc | 0.2.191 | MIT OR Apache-2.0 |
| libloading | 0.7.4 | ISC |
| libloading | 0.8.9 | ISC |
| libspa | 0.10.1 | MIT |
| libspa-sys | 0.10.1 | MIT |
| libsqlite3-sys | 0.30.1 | MIT |
| linux-raw-sys | 0.12.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| log | 0.4.35 | MIT OR Apache-2.0 |
| mach2 | 0.6.0 | BSD-2-Clause OR MIT OR Apache-2.0 |
| memchr | 2.8.3 | Unlicense OR MIT |
| memmap2 | 0.9.12 | MIT OR Apache-2.0 |
| minimal-lexical | 0.2.1 | MIT/Apache-2.0 |
| ndk | 0.9.0 | MIT OR Apache-2.0 |
| ndk-context | 0.1.1 | MIT OR Apache-2.0 |
| ndk-sys | 0.6.0+11769913 | MIT OR Apache-2.0 |
| nom | 7.1.3 | MIT |
| nom | 8.0.0 | MIT |
| num-conv | 0.2.2 | MIT OR Apache-2.0 |
| num-derive | 0.4.2 | MIT OR Apache-2.0 |
| num-integer | 0.1.47 | MIT OR Apache-2.0 |
| num-traits | 0.2.19 | MIT OR Apache-2.0 |
| num_enum | 0.7.6 | BSD-3-Clause OR MIT OR Apache-2.0 |
| num_enum_derive | 0.7.6 | BSD-3-Clause OR MIT OR Apache-2.0 |
| objc2 | 0.6.5 | MIT |
| objc2-audio-toolbox | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-avf-audio | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-core-audio | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-core-audio-types | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-core-foundation | 0.3.2 | Zlib OR Apache-2.0 OR MIT |
| objc2-encode | 4.1.0 | MIT |
| objc2-foundation | 0.3.2 | MIT |
| once_cell | 1.21.4 | MIT OR Apache-2.0 |
| once_cell_polyfill | 1.70.2 | MIT OR Apache-2.0 |
| opus | 0.3.1 | MIT/Apache-2.0 |
| p256 | 0.14.0 | Apache-2.0 OR MIT |
| pin-project-lite | 0.2.19 | Apache-2.0 OR MIT |
| pipewire | 0.10.1 | MIT |
| pipewire-sys | 0.10.1 | MIT |
| pkcs8 | 0.11.0 | Apache-2.0 OR MIT |
| pkg-config | 0.3.34 | MIT OR Apache-2.0 |
| poly1305 | 0.9.1 | Apache-2.0 OR MIT |
| powerfmt | 0.2.1 | MIT OR Apache-2.0 |
| prettyplease | 0.3.0 | MIT OR Apache-2.0 |
| primefield | 0.14.0 | Apache-2.0 OR MIT |
| primeorder | 0.14.0 | Apache-2.0 OR MIT |
| proc-macro-crate | 3.5.0 | MIT OR Apache-2.0 |
| proc-macro2 | 1.0.107 | MIT OR Apache-2.0 |
| quote | 1.0.47 | MIT OR Apache-2.0 |
| r-efi | 6.0.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later **(flagged)** |
| rand | 0.10.5 | MIT OR Apache-2.0 |
| rand_core | 0.10.1 | MIT OR Apache-2.0 |
| regex | 1.13.2 | MIT OR Apache-2.0 |
| regex-automata | 0.4.19 | MIT OR Apache-2.0 |
| regex-syntax | 0.8.12 | MIT OR Apache-2.0 |
| ring | 0.17.14 | Apache-2.0 AND ISC |
| rtrb | 0.4.1 | MIT OR Apache-2.0 |
| rubato | 5.1.0 | MIT OR Apache-2.0 |
| rusqlite | 0.32.1 | MIT |
| rustc-hash | 2.1.3 | Apache-2.0 OR MIT |
| rustc_version | 0.4.1 | MIT OR Apache-2.0 |
| rustix | 1.1.6 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| rustversion | 1.0.23 | MIT OR Apache-2.0 |
| same-file | 1.0.6 | Unlicense/MIT |
| sec1 | 0.8.1 | Apache-2.0 OR MIT |
| semver | 1.0.28 | MIT OR Apache-2.0 |
| serde | 1.0.229 | MIT OR Apache-2.0 |
| serde_core | 1.0.229 | MIT OR Apache-2.0 |
| serde_derive | 1.0.229 | MIT OR Apache-2.0 |
| serde_json | 1.0.154 | MIT OR Apache-2.0 |
| serde_spanned | 1.1.3 | MIT OR Apache-2.0 |
| serdect | 0.4.3 | Apache-2.0 OR MIT |
| sha1 | 0.11.0 | MIT OR Apache-2.0 |
| sha2 | 0.11.0 | MIT OR Apache-2.0 |
| shlex | 1.3.0 | MIT OR Apache-2.0 |
| shlex | 2.0.1 | MIT OR Apache-2.0 |
| signature | 3.0.0 | Apache-2.0 OR MIT |
| simd_cesu8 | 1.2.0 | Apache-2.0 OR MIT |
| simdutf8 | 0.1.5 | MIT OR Apache-2.0 |
| slab | 0.4.12 | MIT |
| smallvec | 1.16.6 | MIT OR Apache-2.0 |
| snow | 0.10.3 | Apache-2.0 OR MIT |
| spki | 0.8.1 | Apache-2.0 OR MIT |
| strsim | 0.11.1 | MIT |
| subtle | 2.6.1 | BSD-3-Clause |
| symphonia | 0.5.5 | MPL-2.0 |
| symphonia-bundle-flac | 0.5.5 | MPL-2.0 |
| symphonia-bundle-mp3 | 0.5.5 | MPL-2.0 |
| symphonia-codec-aac | 0.5.5 | MPL-2.0 |
| symphonia-codec-adpcm | 0.5.5 | MPL-2.0 |
| symphonia-codec-alac | 0.5.5 | MPL-2.0 |
| symphonia-codec-pcm | 0.5.5 | MPL-2.0 |
| symphonia-codec-vorbis | 0.5.5 | MPL-2.0 |
| symphonia-core | 0.5.5 | MPL-2.0 |
| symphonia-format-caf | 0.5.5 | MPL-2.0 |
| symphonia-format-isomp4 | 0.5.5 | MPL-2.0 |
| symphonia-format-ogg | 0.5.5 | MPL-2.0 |
| symphonia-format-riff | 0.5.5 | MPL-2.0 |
| symphonia-metadata | 0.5.5 | MPL-2.0 |
| symphonia-utils-xiph | 0.5.5 | MPL-2.0 |
| syn | 2.0.119 | MIT OR Apache-2.0 |
| syn | 3.0.10 | MIT OR Apache-2.0 |
| system-deps | 7.0.8 | MIT OR Apache-2.0 |
| target-lexicon | 0.13.5 | Apache-2.0 WITH LLVM-exception |
| tempfile | 3.27.0 | MIT OR Apache-2.0 |
| thiserror | 1.0.69 | MIT OR Apache-2.0 |
| thiserror | 2.0.21 | MIT OR Apache-2.0 |
| thiserror-impl | 1.0.69 | MIT OR Apache-2.0 |
| thiserror-impl | 2.0.21 | MIT OR Apache-2.0 |
| time | 0.3.55 | MIT OR Apache-2.0 |
| time-core | 0.1.9 | MIT OR Apache-2.0 |
| time-macros | 0.2.32 | MIT OR Apache-2.0 |
| toml | 1.2.3+spec-1.1.0 | MIT OR Apache-2.0 |
| toml_datetime | 1.1.3+spec-1.1.0 | MIT OR Apache-2.0 |
| toml_edit | 0.25.21+spec-1.1.0 | MIT OR Apache-2.0 |
| toml_parser | 1.1.7+spec-1.1.0 | MIT OR Apache-2.0 |
| toml_writer | 1.2.0+spec-1.1.0 | MIT OR Apache-2.0 |
| tungstenite | 0.30.0 | MIT OR Apache-2.0 |
| typenum | 1.20.1 | MIT OR Apache-2.0 |
| unicode-ident | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| unicode-width | 0.2.3 | MIT OR Apache-2.0 |
| universal-hash | 0.6.1 | MIT OR Apache-2.0 |
| untrusted | 0.9.0 | ISC |
| utf8parse | 0.2.2 | Apache-2.0 OR MIT |
| vcpkg | 0.2.15 | MIT/Apache-2.0 |
| version-compare | 0.2.1 | MIT |
| version_check | 0.9.5 | MIT/Apache-2.0 |
| visibility | 0.1.1 | Zlib OR MIT OR Apache-2.0 |
| walkdir | 2.5.1 | Unlicense/MIT |
| wasi | 0.11.1+wasi-snapshot-preview1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| wasm-bindgen | 0.2.130 | MIT OR Apache-2.0 |
| wasm-bindgen-macro | 0.2.130 | MIT OR Apache-2.0 |
| wasm-bindgen-macro-support | 0.2.130 | MIT OR Apache-2.0 |
| wasm-bindgen-shared | 0.2.130 | MIT OR Apache-2.0 |
| web-sys | 0.3.107 | MIT OR Apache-2.0 |
| winapi | 0.3.9 | MIT/Apache-2.0 |
| winapi-i686-pc-windows-gnu | 0.4.0 | MIT/Apache-2.0 |
| winapi-util | 0.1.11 | Unlicense OR MIT |
| winapi-x86_64-pc-windows-gnu | 0.4.0 | MIT/Apache-2.0 |
| windowfunctions | 0.1.1 | MIT |
| windows | 0.101.0 | MIT OR Apache-2.0 |
| windows | 0.62.2 | MIT OR Apache-2.0 |
| windows-collections | 0.101.0 | MIT OR Apache-2.0 |
| windows-collections | 0.3.2 | MIT OR Apache-2.0 |
| windows-core | 0.101.0 | MIT OR Apache-2.0 |
| windows-core | 0.62.2 | MIT OR Apache-2.0 |
| windows-future | 0.101.0 | MIT OR Apache-2.0 |
| windows-future | 0.3.2 | MIT OR Apache-2.0 |
| windows-implement | 0.101.0 | MIT OR Apache-2.0 |
| windows-implement | 0.60.2 | MIT OR Apache-2.0 |
| windows-interface | 0.101.0 | MIT OR Apache-2.0 |
| windows-interface | 0.59.3 | MIT OR Apache-2.0 |
| windows-link | 0.101.0 | MIT OR Apache-2.0 |
| windows-link | 0.2.1 | MIT OR Apache-2.0 |
| windows-numerics | 0.101.0 | MIT OR Apache-2.0 |
| windows-numerics | 0.3.1 | MIT OR Apache-2.0 |
| windows-reference | 0.101.0 | MIT OR Apache-2.0 |
| windows-result | 0.101.0 | MIT OR Apache-2.0 |
| windows-result | 0.4.1 | MIT OR Apache-2.0 |
| windows-strings | 0.101.0 | MIT OR Apache-2.0 |
| windows-strings | 0.5.1 | MIT OR Apache-2.0 |
| windows-sys | 0.52.0 | MIT OR Apache-2.0 |
| windows-sys | 0.61.2 | MIT OR Apache-2.0 |
| windows-targets | 0.52.6 | MIT OR Apache-2.0 |
| windows-threading | 0.101.0 | MIT OR Apache-2.0 |
| windows-threading | 0.2.1 | MIT OR Apache-2.0 |
| windows-time | 0.101.0 | MIT OR Apache-2.0 |
| windows_aarch64_gnullvm | 0.52.6 | MIT OR Apache-2.0 |
| windows_aarch64_msvc | 0.52.6 | MIT OR Apache-2.0 |
| windows_i686_gnu | 0.52.6 | MIT OR Apache-2.0 |
| windows_i686_gnullvm | 0.52.6 | MIT OR Apache-2.0 |
| windows_i686_msvc | 0.52.6 | MIT OR Apache-2.0 |
| windows_x86_64_gnu | 0.52.6 | MIT OR Apache-2.0 |
| windows_x86_64_gnullvm | 0.52.6 | MIT OR Apache-2.0 |
| windows_x86_64_msvc | 0.52.6 | MIT OR Apache-2.0 |
| winnow | 1.0.5 | MIT |
| wnaf | 0.14.1 | Apache-2.0 OR MIT |
| zerocopy | 0.8.66 | BSD-2-Clause OR Apache-2.0 OR MIT |
| zerocopy-derive | 0.8.66 | BSD-2-Clause OR Apache-2.0 OR MIT |
| zeroize | 1.9.2 | Apache-2.0 OR MIT |
| zmij | 1.0.23 | MIT |
