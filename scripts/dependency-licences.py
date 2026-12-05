#!/usr/bin/env python3
"""Write docs/engine/dependency-licences.md from `cargo metadata` for the current Cargo.lock.

Run from the aired/ folder:  python3 scripts/dependency-licences.py > docs/engine/dependency-licences.md
It reads only what Cargo already has (--offline --locked); nothing is downloaded. Optional
features are included (--all-features), so packages behind a build option (aired-sound's
pipewire and portaudio-jack features) are listed too, matching Cargo.lock.
"""
import datetime
import json
import re
import subprocess
import sys

# Licences we take without asking. Anything else is flagged for a person to look at.
ACCEPTED = {
    "MIT", "MIT-0", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "MPL-2.0", "Unlicense", "Zlib",
    "ISC", "Unicode-3.0", "Unicode-DFS-2016", "0BSD", "CC0-1.0", "BSL-1.0",
}
# What we decided about a flagged package, shown next to it.
DECIDED = {
    "r-efi": "An OR choice; Aired takes it under MIT OR Apache-2.0. Only compiled for UEFI "
             "targets (through getrandom), never for Linux or Windows.",
}
# C libraries a package vendors and builds from source: their own licences, which Cargo's
# metadata does not show (read from the bundled source's COPYING or header).
BUNDLED = {
    "libsqlite3-sys": "SQLite (bundled feature): public domain.",
    "audiopus_sys": "libopus 1.3.1 (static feature): BSD-3-Clause (opus/COPYING; Xiph.Org, "
                    "Skype Limited, Octasic, Jean-Marc Valin and others), subject to the "
                    "royalty-free patent licences of Xiph.Org, Microsoft and Broadcom that "
                    "COPYING names (IETF IPR disclosures 1524, 1914, 1526).",
}
# How the list is made: every package of the lock file's resolve, optional features included.
COMMAND = ["cargo", "metadata", "--format-version", "1", "--all-features", "--offline", "--locked"]
# Exceptions that only widen what a licence allows.
EXCEPTIONS = {"LLVM-exception"}


def flagged(expr):
    """Licence identifiers in an SPDX expression that are not accepted (conservative: every
    identifier is checked, also on the unused side of an OR)."""
    if not expr:
        return ["(no licence field)"]
    ids = [t for t in re.split(r"[\s()/]+", expr) if t and t not in ("OR", "AND", "WITH")]
    return [i for i in ids if i not in ACCEPTED and i not in EXCEPTIONS]


def main():
    out = subprocess.run(
        COMMAND,
        check=True, capture_output=True, text=True,
    ).stdout
    meta = json.loads(out)
    members = set(meta["workspace_members"])
    third = sorted(
        (p for p in meta["packages"] if p["id"] not in members),
        key=lambda p: (p["name"], p["version"]),
    )
    ours = sorted(p["name"] for p in meta["packages"] if p["id"] in members)
    today = datetime.date.today().isoformat()
    lines = [
        "# Dependency licences",
        "",
        "Made by: `python3 scripts/dependency-licences.py > docs/engine/dependency-licences.md` "
        "(from the `aired/` folder), which reads `" + " ".join(COMMAND) + "` for the current "
        "`Cargo.lock`.",
        "",
        f"Generated {today}. Every package Cargo resolves is listed, with every optional feature "
        "switched on (so the packages behind a build option, such as `aired-sound/pipewire`, are "
        "here too), for every target (Linux and Windows), including build and dev dependencies; "
        "some are never compiled on a given host or build. Run the script again after any change "
        "to `Cargo.lock`.",
        "",
        "Accepted without asking: " + ", ".join(sorted(ACCEPTED)) +
        " (with " + ", ".join(sorted(EXCEPTIONS)) + "). A package is flagged when its licence "
        "expression names anything else, even on the side of an OR that we do not use.",
        "",
        f"Our own crates ({len(ours)}, not listed): " + ", ".join(ours) + ".",
        "",
    ]
    flags = [(p, flagged(p.get("license"))) for p in third]
    flags = [(p, f) for p, f in flags if f]
    lines.append("## Flagged")
    lines.append("")
    if flags:
        for p, f in flags:
            note = DECIDED.get(p["name"])
            lines.append(f"- {p['name']} {p['version']}: `{p.get('license')}` (flagged: {', '.join(f)})"
                         + (f". {note}" if note else ". Not yet looked at."))
    else:
        lines.append("None.")
    bundled = [(p, BUNDLED[p["name"]]) for p in third if p["name"] in BUNDLED]
    if bundled:
        lines += ["", "## C libraries built from source", ""]
        for p, note in bundled:
            lines.append(f"- {p['name']} {p['version']}: {note}")
    lines += ["", f"## All third-party packages ({len(third)})", "", "| Package | Version | Licence |", "|---|---|---|"]
    for p in third:
        lic = p.get("license") or "(none)"
        mark = " **(flagged)**" if flagged(p.get("license")) else ""
        lines.append(f"| {p['name']} | {p['version']} | {lic}{mark} |")
    sys.stdout.write("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()
