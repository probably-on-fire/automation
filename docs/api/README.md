# Aired contracts: which document decides what

One page. Read this first. It says which document is the authority for each part of
Aired's interfaces, what wins when two disagree, which build track implements which
section, and which lines of the plan and the designs are now out of date.

Written 2026-12-11, when the app's contract (`control-api-v2.md`) and Project 6's contract
pages (`docs/live/`) were reconciled into one set. They had been written at the same time
by two agents who could not see each other's work.

## 1. The documents

| Document | Is the authority for |
|---|---|
| `docs/api/control-api-v2.md` | The control API as a client sees it: address, keys, screen tokens and rights, pairing a screen, versions and the capability list, every route at a glance, the status, the live status (WebSocket), the staleness rules, commands and request ids, the alarm object and its part names, the assistant's switch and requests, the log routes, what aired, the audit, the library, setup and settings, the mock's scenarios. Its section 18 says which screen uses which of Project 6's things; it does not define them |
| `aired/api-examples/*.json` | The exact JSON of every request, answer, live status message and alarm named in either contract, and the mock's scenarios. Tests on both sides read these files |
| `docs/live/control-api-live.md` | Everything Project 6 adds to the station: its settings, its files, the live commands and who may send them (4.9), the live and stream routes and who may call them (5.1), the status fields `live`, `streams`, `live_class`, the live rows of what aired, the silence watch with live sources, Project 6's alarm keys and their sentences |
| `docs/live/app-interface.md` | The phone's remote core (`RemoteAudio`): its calls and events, what Project 6 needs from the app and what the app may rely on. Its sections 6 and 6A are the matched pair of `control-api-v2.md` section 18 |
| `docs/live/remote-link.md` | The phone-to-station protocol, byte by byte: packets, the drop rule and the grace, pairing a phone, the status digest |
| `docs/live/live-ring.md` | How live audio reaches the output: the ring file, the live word, the output's record of live audio |
| `docs/live/log-kinds.md` | The `live` and `record` items of a log (side items) and how the API answers them |
| `docs/live/tracks.md` | Project 6's tracks: files owned, Rust signatures, who waits for whom; the rule for `Cargo.toml`, `Cargo.lock` and `dependency-licences.md` |
| `docs/api/owner-questions.md` | What still needs the owner, in plain words |
| `docs/engine/control-api-plan4.md` | (Not written yet: Plan 4, Task 0.4.) Plan 4's own page for Plan 4's routes. When it exists it must agree with `control-api-v2.md`; where it differs on something Plan 4 builds, it wins and `control-api-v2.md` is corrected |

## 2. What wins when two disagree

1. **The main design**, `docs/superpowers/specs/2026-12-03-aired-design.md`. Above all its
   rules that nothing may break: no assistant can stop or silence a station; the three
   levels of access; the record never credits audio that did not air.
2. **The real code** under `aired/crates`, for the name and shape of anything that exists
   today. (Two places where Project 6's design was wrong against the code were settled
   this way: side items live in `LogFile { log, side }` and not in `Log`; a command's
   `source` field is the audit label, so a live source is named in `live_source`.)
3. **The controller's rulings of 2026-12-11** (listed in section 5). Two are provisional:
   their defaults wait for the owner and each is one value in one table.
4. **Plan 4**, `docs/superpowers/plans/2026-12-11-aired-plan-4-llm-install-soak.md`, for
   what Plan 4 builds: names, shapes and numbers. Where a ruling changes Plan 4, the line
   to amend is in section 6 and the contract already says the amended thing.
5. **The two project designs**, `docs/superpowers/specs/2026-12-11-aired-screens-and-phone-app-design.md`
   (the app) and `…-aired-live-sources-and-phone-remotes-design.md` (Project 6), each for
   what its own project builds.
6. **The contracts** in the table above are written from all of these. Where a contract
   and a design differ and section 6 lists the difference, the contract stands: it
   records a ruling made after the design. Where they differ and section 6 does not list
   it, that is a mistake in the contract: stop and report it.

Between the two contract sets there is no order: they say the same thing. Each thing is
defined in exactly one of them (section 1) and the other points to it.

## 3. Track names

Plan 4, the app design and the live design each call their tracks A, B, C…. Here, in
dispatches and in reports they are written with a prefix:

| Written | Means |
|---|---|
| **P4-0**, **P4-A** … **P4-J**, **P4-Z** | Plan 4's tracks 0, A to J, and Z |
| **APP-0**, **APP-R1** … **APP-R4**, **APP-A1** … **APP-A9** | The app design's tracks (section 16 of that design): the contract, four Rust tracks, nine app tracks |
| **LIVE-A** … **LIVE-I** | Project 6's tracks (`docs/live/tracks.md`) |

Careful with the look-alikes: **P4-A** is access levels in the station; **APP-A1** is the
app's core; **LIVE-A** is the ring and the output.

## 4. Every track and the contract sections it implements

"v2" is `docs/api/control-api-v2.md`; "live" is `docs/live/control-api-live.md`. "Client"
means the track calls those routes and builds none.

### Plan 4

| Track | Delivers | Implements |
|---|---|---|
| P4-0 Shared interfaces | the seams: two keys, principals, `AlarmText`, stubs | v2 2.3 (`code` on a refusal), 3.2 (the two keys; how a local program finds Aired), 3.7 (`source` words `page`, `api`, `cli`, `mcp`), 6.3 (`assistant_on_air`, `waiting` as fields), 11.1 (`happened`, `doing`, `todo` in the alarm object), 14 (`principal`, `confirmed_by` in the audit), 16.1 (`GET /api/v1/system`). Task 0.4 writes `docs/engine/control-api-plan4.md` |
| P4-A Access and confirmation | the three levels, the switch, requests, library search | v2 3.4 (first table), 12.1 to 12.3, 15 (`GET …/library`, **as amended**: section 6 below), 10 (the `taken` rule, Task A4), 14 (audit results `asked`, `declined`, `unanswered`, `withdrawn`, `taken`) |
| P4-B MCP server | `aired-mcp` | Client of v2 3.4, 6, 9.2, 11, 12, 13.1, 14, 15, with the assistant's key |
| P4-C Command line | `aired` | Client of v2 3.2, 6, 9.2, 11, 12.1, 13.1, 14; says `summary` (6.3) |
| P4-D First-run setup | setup page, devices, test sound | v2 16.1, 16.2 (the ten `/api/v1/setup/…` routes); alarm keys `fallback-not-ready`, `device-renamed` (11.2) |
| P4-E Status page and plain words | the page, every alarm in three parts, the Allow band | v2 6.2 (the headline rule), 6.3 (`summary`), 11.1 (the three sentences of every built alarm; **no sentence names a button**: section 6 below), 12 (the band and the switch on the page), 3.2 (`/#key=`) |
| P4-F Running in the background | services, watchdog | v2 16.1 (`run_mode`), 16.2 (`setup/run-mode`); alarm key `keys-readable-by-others` (11.2) |
| P4-G Installers | packages | None. (Where the settings file lives: v2 3.2) |
| P4-H Soak | the 72-hour harness | None |
| P4-I Engine-side carried items | library, output, renderer | None. (Owns `docs/engine/log-format.md`, into which `docs/live/log-kinds.md` is folded later) |
| P4-J Supervisor-side carried items | record, process safety | v2 14 (the record of what aired, unchanged in shape); alarm key `supervisor-slow` (11.2) |
| P4-Z Integration | merge, proof, write-up | Folds Plan 4's routes into `docs/engine/station.md`; checks `control-api-plan4.md` against v2 |

### The app (Project 4)

| Track | Delivers | Implements |
|---|---|---|
| APP-0 Contract | `control-api-v2.md`, the examples | All of v2 (done; reconciled) |
| APP-R1 Station API | the new routes in `aired-station` | v2 2.2 (the 2 MB limit), 3.3, 3.5, 3.6, 3.7 (`who` from the token, `source` `app`), 4 (capabilities), 5 (`/app/`, the 501 stubs, the rights on every route, Project 6's included), 6.4, 6.6, 7.1, 11.1 (`needs_person`, `seen`), 11.3, 11.4, 13.2 to 13.5 (the assistant's limit in 13.4 too), 16.3; wires the audio route of 15 |
| APP-R2 Mock server | `aired-mock` | v2 20 and every example file |
| APP-R3 Engine: live assist | (was: the log waits for a person) | **Waits.** v2 17: not built now; owned by a later joint plan |
| APP-R4 Library API | search extras, audition audio | v2 15 (`id`, `intro_seconds`, `last_aired`, `GET …/library/<id>/audio`) |
| APP-A1 App core | client, models, staleness, command sender | v2 2, 3.2, 3.6, 4, 7, 8, 10; models from the examples |
| APP-A2 Look and parts | theme, buttons, alarm card | v2 8.2 (the marks and bands), 11.1 (the three-sentence card) |
| APP-A3 Board, Simple mode, alarms, what aired | the first screens | v2 6, 8.4, 9.2, 9.5, 11 (the summary sentence in Simple mode), 14 |
| APP-A4 Live assist and carts | (was: assist board, cart wall) | **Waits.** v2 17 |
| APP-A5 Log and library | editor, versions, search, audition | v2 13 (side items carried through: 13.2), 15 |
| APP-A6 Stations, settings, pairing, first run | | v2 3.5, 6.6, 11.4, 16; v2 18.1 (the phones, "Add a phone" and streams screens) with live 5 |
| APP-A7 Phone remote screens | the talent's screens | v2 18.2; `docs/live/app-interface.md` (the "waiting for the studio" state included) |
| APP-A8 Assistant and approvals | Ask, the request band | v2 3.4, 12 |
| APP-A9 Shell and builds | routes, platforms, browser build | v2 3.2 (`/app/#key=`), 5 (`/app/`); the lasting notification of v2 18.2 with APP-A7 |

### Project 6 (live sources, phone remotes, the stream)

| Track | Delivers | Implements |
|---|---|---|
| LIVE-A Ring and output | the live word, the gain ramp, live runs | `docs/live/live-ring.md`; v2 6.5 (`outputs[].live_class`) |
| LIVE-B Live process | `aired-live`, card inputs | `live-ring.md` 2 and 3; live 2.1, 3, 4.2 (who may start), 4.6, 8; `log-kinds.md`; `remote-link.md` 9.4 and 9.5 at the station |
| LIVE-C Remote core | `aired-remote` | `docs/live/remote-link.md` (all) |
| LIVE-D Station integration | settings, commands, routes, status, alarms, what aired | live 2 to 9 (all), 4.9 and 5.1 with APP-R1's rights; `log-kinds.md`; v2 5 (the LIVE table), 6.5, 9.4, 13.2 (`side_items`), 14 (live rows, `covered`), 16.3 (the three `live_…` keys), 18.1 |
| LIVE-E Relay | **deferred, not built now** | `remote-link.md` 12; v2 19 |
| LIVE-F Phone core and the bare test app | the C functions, `RemoteAudio` | `docs/live/app-interface.md`; v2 18.2 |
| LIVE-G Stream | `aired-stream`, `aired-mp3enc` | live 2.2, 3.6, 3.7, the stream routes of 5, the `stream-…` alarms of 9; `live-ring.md` 9 |
| LIVE-H Closures | `aired-gpio` | live 4.7 (`closure`); its own page `docs/live/closures.md`, to be written before its code |
| LIVE-I MCP tools | Project 6's assistant tools | Client of live 4 and 5, held to live 4.9 and 5.1 and v2 3.4 |

## 5. The rulings (controller, 2026-12-11)

| # | Ruling | Where it is written |
|---|---|---|
| 1 | A remote that blips comes back by itself within a grace; the grace is a station setting, default 5 s, 0 = never by itself. **Provisional default** | live 2.1; `remote-link.md` 9.4; v2 18.1 |
| 2 | A fixed-time item during a remote: from the log, the log item's own `until`; by a button with no window, `next_timed_item` by default. **Provisional default** | live 2.1 (`default_until`), 4.1; v2 18.1 |
| 3 | Who may put a phone on air: the log or an operator allows that phone, plus a station setting "paired phones may put themselves on air", default off; the phone shows "waiting for the studio" | live 2.1, 4.2; `app-interface.md` (event `request`); v2 18 |
| 4 | A remote starts by invite (QR or link) and sends `live_on` / `live_off` / `start_break` over its own audio link. No `remote_*` commands | live 4; v2 9.4 |
| 5 | One place for live sources in the status: `live.sources`. No `remotes` | live 6; v2 6.5 |
| 6 | Assistant requests, alarm part names, setup routes: Plan 4's names and shapes | v2 11, 12, 16; live 9 |
| 7 | An assistant may publish changes to hours not on air, with a reason, audited; never anything that stops or silences | v2 3.4, 13.4 |
| 8 | No alarm sentence names a button that only one screen has | v2 11.1; live 9 |
| 9 | One summary sentence: Plan 4's `summary`; the app shows the same | v2 6.3, 11.1 |
| 10 | Library search accepts accented and non-Latin letters | v2 15 |
| 11 | "The log waits for the talent" and hot buttons: not built now; a later joint plan; one sentence each in both contracts; capabilities off | v2 17; live 11; `app-interface.md` 6 |
| 12 | `Cargo.toml`, `Cargo.lock`, `dependency-licences.md`: a track adding an owner-approved crate edits them on its own branch; the controller resolves at merge | `docs/live/tracks.md`, "Rules for every track" |
| 13 | One identity key per station | `remote-link.md` 2 |
| — | Where Project 6's design was wrong against the code, the code-grounded version stands | `log-kinds.md`; live 4 (`live_source`) |

## 6. Amendments: lines of the plan and the designs that are now out of date

Nobody has edited the plan or the designs. Until someone does, the contracts say the
amended thing and these lines do not.

### Plan 4 (`docs/superpowers/plans/2026-12-11-aired-plan-4-llm-install-soak.md`)

| Lines | Says | Must say | Why |
|---|---|---|---|
| 506–508 (Task A3) | "`q` is 1 to 64 letters, digits, spaces written as `+`, `-`, `_` (the API decodes nothing else…)" | `q` and `category` are percent-encoded UTF-8; after decoding, 1 to 64 characters, each a letter or digit of any script, `-`, `_`, `'` or a space; case ignored; a plain Latin letter also matches its accented form by the fixed table of v2 15 | Ruling 10 |
| 515 (Task A3, tests) | `bad_query_is_400` | add `finds_accented_title_typed_without_the_accent`, `finds_non_latin_title`, `query_that_is_not_utf8_is_400` | Ruling 10 |
| 959 (Track E, the alarm rule) | "…one instruction a person with no training can follow, naming the folder or button" | "…naming the folder, device or setting. It never names a button, tab or menu: the same sentence is read on the built-in page, in the app, on the command line and by an assistant" | Ruling 8 |
| 964 (`on-fallback`, pinned) | "…press Copy a report and send it to whoever looks after Aired." | "Nothing yet. If this is still here in two minutes, send a report from Aired to whoever looks after it." | Ruling 8 |
| 999 (Task E1, tests) | `the_six_pinned_texts_are_exact` | the same test with the amended text; add `no_todo_names_a_button` | Ruling 8 |
| 394 (Track A, "Who may do what") | a row for `reload_log` only at the second level | add the row "`PUT …/log`, a change to hours not on air — person: yes — assistant: yes, with a reason; refused whole (403 `on_air_part`) when it touches the part of the log on air" | Ruling 7. Plan 4's text does not forbid this (the route did not exist when it was written); the row is an addition, and APP-R1 enforces it at Plan 4's `Level::Plan` |
| 301 (Task 0.2) | "Accepted `source` values become `page`, `api`, `cli`, `mcp` (anything else is `api`)" | add `app` (APP-R1), `phone` and `closure` (LIVE-D) | v2 3.7 |
| 269 and 449 (`level_of`; the table test) | five commands | when LIVE-D lands: the rows of live 4.9 (`live_on`, `live_off`, `start_break`, `live_level` on air → `OnAir`; `live_level` off air, `record_start`, `record_stop` → `Plan`; `live_may_start`, `closure` → `Person`) | live 4.9. The test already refuses to compile without them |
| 376 (Task 0.4) | writes `docs/engine/control-api-plan4.md` from the plan's tables | it must agree with v2 for: `summary` as `{"colour", "text"}`; `todo` as the sentence "You do not need to do anything."; the answers of `setup/progress`, `setup/test-log`, `setup/new-folder`; the codes `not_this_pc`, `invalid` (v2 section 22, calls 4 to 6) | Two pages for the same routes |

Recommended, not required (they are refusal sentences, not alarms, but an app shows them
too): lines 438–441 (`NeverForAssistant`: "A person can press Stop on the Aired page";
`OnAirOff`: "…from the Aired page, under Assistant"), 572 (`unanswered`: "…pressed Allow on
the Aired page…open the Aired page"), 618–620 (the MCP server's instructions). Suggested: "A person at the station can stop
it."; "A person at the station can turn that on in Aired's settings."; "Nobody at the
station allowed it within 45 seconds…".

### Project 6's design (`…-aired-live-sources-and-phone-remotes-design.md`)

| Lines | Says | Now |
|---|---|---|
| 400, 429 (7.1) | a `live` item with `"timing": "hard"`; "`aired-render` treats `live` exactly like `command`"; "`aired-log` accepts the new kind and fields" | Side items, outside the running order, in `LogFile { log, side }`; `Log`, `Item`, `Kind` unchanged; `aired-render` not edited (`log-kinds.md`) |
| 1645 (23.2, track D) | owns `aired-render` (accept and ignore the new kinds) | no edit to `aired-render` expected |
| 436–457 (7.2), 773–797 (8.10) | an operator puts a phone on air; a button start has no end unless given | plus the station setting "paired phones may put themselves on air"; a button start with no window ends at the next timed item by default (`default_until`); a phone that must ask is answered 202 and shows "waiting for the studio" |
| 744–750 (8.9), 1544 (call 4) | grace 5 s, a setting 0 to 15 s | the same, and **0 means never back on air by itself** (no `stalled` state, no `continues`) |
| 958 (11.4) | "One per station PC" identity key | one per station |
| 1034, 1317, 1405 | alarm `record-failed:<name>` | `recording-failed:<name>` (`record-failed:<process>` exists in the code with another meaning) |
| 1283 (15.1) | `"port": 0` = any free port each start | 0 = take one once and keep it |
| 1293–1302 (15.2) | commands `live_on`, `live_off`, … name the source as `source`; status gains `live` (summary) | commands name it as `live_source`; one more command, `live_may_start`; the status's `live.sources` with the fields of live 6; `GET …/log` gains `side_items` |
| 1304–1320 (15.3) | one text per alarm | `happened`, `doing`, `todo`, `needs_person`; no sentence names a button; six more keys (live call A15) |
| 1324–1371 (16) | `revoke_remote_device` on air: an assistant asks a person | an assistant cannot remove a phone that is on air; it asks for `live_off` first (live 5.1). `live_may_start` and `closure`: never for an assistant |
| 552–558, 588 (8.2, 8.3) | "copy of previous frame" | the copy says which frame it copies, two back by default (`remote-link.md`, call L4) |
| 1638 (23.2) | tracks A to I | written LIVE-A to LIVE-I outside that document; shared `Cargo` files by ruling 12 |

### The app design (`…-aired-screens-and-phone-app-design.md`)

| Lines | Says | Now |
|---|---|---|
| 323–373 (8.2), 1081–1108 (12 F, G), 1399 (R3), 1404 (A4) | live assist and hot buttons, their commands and status fields | not built now; a later joint plan (v2 17). Tracks APP-R3 and APP-A4 wait |
| 625–728 (8.11), 984–988 (11.3) | `remotes` in the status; commands `remote_go_live`, `remote_start_break`, `remote_hand_back`; a `remote` right; a session opened through the control API; the talent holds a button and is live; "controls lost while audio up" | `live.sources`; the phone's own audio link (`RemoteAudio`), arriving as `live_on`, `live_off`, `start_break`; pairing by invite link; a "waiting for the studio" state; no "controls lost" state (v2 18) |
| 690 | "A fixed-time item always wins" | true by default for a remote started by a button; a remote scheduled in the log ends at its own `until` (ruling 2) |
| 716 | "the talent is NOT put on air again by itself" | within the station's grace it is (default 5 s); 0 gives this rule (ruling 1) |
| 868–889 (10) | Simple mode's top line: "EVERYTHING IS FINE" / "AIRED IS HANDLING A PROBLEM" / "THIS NEEDS YOU: …" | Plan 4's `summary` sentence; the `todo` of an alarm that needs a person is shown under it (ruling 9) |
| 1042 | capabilities `live_assist`, `carts` as examples | reserved; never listed in this version |
| 1062 | status adds `mode`, `waiting`, `carts`, `remotes`, `approvals` | `waiting` is Plan 4's (the assistant's requests); `live.sources`; no `mode`, `carts`, `remotes`, `approvals` |
| 1068 | alarm fields `what`, `doing`, `action`, `needs_person` | `happened`, `doing`, `todo`, `needs_person` |
| 1114 | `GET …/library?q=&kind=&limit=&after=` | `?q=&category=&limit=`; letters of any language |
| 1121–1122 | `GET /api/v1/setup`, `/api/v1/sound-outputs` … | Plan 4's `/api/v1/setup/…` routes, on the station PC only |
| 1132, 1332 | `approvals`, `GET …/approvals`, 60 seconds | `waiting`, `…/waiting/<id>`, 45 seconds (read from `expires_at`) |
| 1274–1300 (14) | level 3 lists "Start next" | not built now; level 2 (publishing hours not on air) stands, enforced by Aired (ruling 7) |
| 1389 (16) | tracks 0, R1 to R4, A1 to A9 | written APP-0, APP-R1 … outside that document |
