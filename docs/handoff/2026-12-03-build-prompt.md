You are building the first part of **Aired**, a free radio automation that any station can use. It
is Chris's own product. It is separate from LRN (Local Radio Networks), so don't touch any LRN
machine, server, database or file, and put no LRN audio or logs in this repository.

## What to read first

The repository root holds two documents. Read both in full before you do anything else:

- `docs/superpowers/specs/2026-12-03-aired-design.md`: the approved design. It covers the whole
  product in outline and project 1, the playout engine, in detail. The bar is "incredibly
  stable", and dead air caused by Aired is the one thing that must never happen.
- `docs/superpowers/plans/2026-12-03-aired-audio-core-bakeoff.md`: the approved plan you are
  carrying out, in 12 tasks. It builds the audio core (shared-memory rings, the output process,
  cpal and PortAudio behind one interface, stand-in engines) and the sound-card bake-off harness,
  then runs the first bake-off on this machine.

## How to work

- Carry out the plan with the superpowers:subagent-driven-development skill. A fresh implementer
  does each task and a reviewer checks it before the next starts; a whole-branch review comes at
  the end. Follow the plan's interfaces, file paths and tests exactly. If something in the plan
  is wrong, stop and say so rather than quietly working around it.
- Commit at the end of each task, as the plan says, on the `main` branch of this repository
  (a clone of Chris's private GitHub repository `aired-automation`). Don't push unless Chris asks.

## This machine

The plan was written for Chris's Windows workstation. You are on a different machine, so start by
checking it, and tell Chris what you found before you install anything:

- the operating system and version, CPU, memory, and free disk space (allow about 10 GB for the
  toolchain and builds)
- its sound devices and sound systems
- which of these are already installed: Rust (rustup), a C/C++ compiler, CMake, LLVM/libclang,
  git

Then install what's missing, but only after Chris says yes. Name each download, where it comes
from and its rough size when you ask:

- **Windows:** rustup (MSVC target), the Visual Studio 2022 C++ build tools, CMake, LLVM (set
  `LIBCLANG_PATH`).
- **macOS:** the Xcode command-line tools, rustup, and CMake and LLVM from Homebrew.
- **Linux (Ubuntu):** rustup, `build-essential`, `cmake`, `pkg-config`, `clang`, `libclang-dev`,
  `libasound2-dev`, `libjack-jackd2-dev`, `libpipewire-0.3-dev`.

Adapt the plan to this operating system as follows:

- **Tasks 1–6, 9 and 10** apply as written. The code must build on Windows, macOS and Linux
  whichever machine you are on.
- **Tasks 7 and 8.** Run the hardware checks with this machine's own sound systems:
  - Windows: WASAPI, MME, DirectSound, WDM-KS
  - macOS: Core Audio
  - Linux: ALSA, PipeWire, and JACK if it is present
- **Task 10.** Run the background-context probe script for this operating system.
- **Task 11 (ASIO)** is Windows-only. It needs Chris to download Steinberg's ASIO SDK himself,
  because its licence has to be accepted. Elsewhere, skip it and say so.
- **Task 12** becomes the first bake-off run on *this* machine, covering every backend × sound
  system × output combination it has. Name the write-up after this machine's hostname.

## Ask Chris; don't decide yourself

Stop and ask Chris before any of these:

- installing software or downloading anything, including Rust crates for the first time and the
  PortAudio source
- running anything as administrator or root
- adding a dependency the plan doesn't list. The licence is undecided, so add no GPL
  dependencies, and never commit the ASIO SDK.
- anything the design's open questions leave to Chris: test hardware, open or closed source,
  code signing, or where the code is hosted

The listening checks in Tasks 7, 8 and 9 need Chris at the machine. Tell him when one is coming
up.

## Finish

When the plan is done, report:

- what passed, and the counts from the test runs
- the bake-off write-up, and which backend did better on this machine
- anything you had to change from the plan, and why
- what this machine could not tell us, such as pro cards, Dante, or the operating systems not
  tested yet

Then stop. Plan 2 of project 1, the engine, gets written only after Chris has read these results.
