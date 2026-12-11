# The Aired control API, contract version 2

Written 2026-12-11 by Track 0 of Project 4 (studio screens and phone app). This is the one
document a builder needs to write a client of Aired's control API, or a pretend station (a
"mock") that answers like a real one. It describes:

- what `aired-station` answers **today**, exactly as the code has it;
- what **Plan 4** (AI access, setup, installers) adds, with Plan 4's own names;
- what **Project 4** (the app) needs added, with who builds each piece;
- what **Project 6** (live sources, phone remotes, the stream) adds, by reference to its own
  pages in `docs/live/`, and what is **reserved** for Project 2 (the cloud relay).

**Reconciled 2026-12-11** with Project 6's contract pages (`docs/live/*.md`), which were
written at the same time without sight of this one. The two sets now use one name and one
shape for everything they share. `docs/api/README.md` says which document decides what, in
what order, and which track builds which section; `docs/api/owner-questions.md` lists what
still needs the owner.

Every example is a file in `aired/api-examples/`. A name in `code type` that ends in no
extension, such as `status.on-air`, is the file `aired/api-examples/status.on-air.json`.

Sources: `docs/engine/station.md` and `crates/aired-station/src/{api,commands,status,alarms,ws}.rs`
(what exists); `docs/superpowers/plans/2026-12-11-aired-plan-4-llm-install-soak.md` (Plan 4);
`docs/superpowers/specs/2026-12-11-aired-screens-and-phone-app-design.md` (the app design);
`docs/superpowers/specs/2026-12-11-aired-live-sources-and-phone-remotes-design.md` (Project 6);
`docs/live/*.md` (Project 6's contract pages).
Where they disagree, section 21 says how and what this contract does about it.

## Contents

1. Words, labels and the example files
2. The basics: address, requests, answers, errors
3. Who is asking: keys, tokens, rights, pairing
4. Versions: how old apps and new stations live together
5. Every route at a glance
6. The status
7. Live status (WebSocket)
8. How fresh the picture is (the staleness rules)
9. Commands
10. Request ids and sending again
11. Alarms
12. The assistant: the switch and requests waiting for a person
13. The log: reading, checking, publishing, versions
14. What aired, and the audit
15. The library
16. Setup and settings
17. Not built now: "the log waits for the talent" and hot buttons (carts)
18. Live sources, phone remotes and streams (Project 6): what the app uses
19. Reserved for the cloud relay (Project 2)
20. The mock server's scenarios
21. Where the documents disagree, and what this contract does
22. Calls made writing this contract
23. Index of example files

---

## 1. Words, labels and the example files

**Words.** *Station*: one radio station played by this PC. *Station PC*: the computer Aired
runs on. *Log*: one station's schedule for one day. *Item*: one line of a log. *Timed item*:
an item that must start at an exact time (`"timing": "hard"`). *The part of the log on air*:
what plays from one timed item to the next (the code calls it a stretch). *Fallback audio*:
what Aired plays when the programme fails. *Key* or *token*: a long secret that proves who is
asking. *Screen*: any device running the app (a studio PC, a tablet, a phone). *Assistant*: an
AI connected to Aired.

**Labels.** Every route, field and command carries one of these:

| Label | Means |
|---|---|
| **BUILT** | In `aired-station` today. Described exactly as the code answers. |
| **PLAN 4** *(task)* | Added by Plan 4; the task is named. Plan 4's names and shapes are used unchanged. |
| **NEW** *(track)* | Needed by the app and not in Plan 4. The track that builds it is named: **R1** Station API, **R2** mock server, **R4** library (all Project 4; `docs/api/README.md` writes them APP-R1 and so on); **P7** the assistant team. |
| **LIVE** | Added by Project 6 and defined in `docs/live/control-api-live.md` (routes, commands, status fields, alarms) or `docs/live/app-interface.md` (the phone's remote core). This contract names it, says who may use it, and does not repeat its definition. |
| **RESERVED** *(P2 or later)* | Belongs to Project 2, or to a plan not written yet. Named here so nobody reuses the name. |

**Example files.** Each file in `aired/api-examples/` is one JSON object with these fields:

| Field | Meaning |
|---|---|
| `example` | The file's name without `.json`. |
| `kind` | `http` (one request and its answer), `ws` (one live status message), `alarm` (one alarm object), `scenario` (a timed script for the mock), `catalogue` (a list). |
| `since` | `built`, `plan4`, `app` or `live`: the label above. |
| `builds` | Who builds it, in words. |
| `about` | One sentence on what the example shows. |
| `request` | (`http`) `method`, `path`, `headers` (only the ones that matter), `body` (the JSON sent; left out when there is none). |
| `response` | (`http`) `status`, `headers` (only the ones that matter), `body` (the JSON answered, exactly; `null` when the answer is not JSON). |
| `message` | (`ws`) the JSON text message, exactly. |
| `alarm` | (`alarm`) the alarm object, exactly. |
| `steps` | (`scenario`) see section 20. |

`<token>` in an example stands for the caller's own key. Tests on both sides read
`response.body`, `message` and `alarm`: the Rust tests check that Aired's real answers have
these shapes (the same fields with the same types; values differ), the app's tests build
their models from them. Field order inside an object means nothing.

---

## 2. The basics

### 2.1 Address

- **BUILT.** Plain HTTP/1.1, JSON in and out, on the station PC. By default `127.0.0.1`
  port `8787`. The port actually used is written to the file `api-port` in Aired's runtime
  folder at each start.
- Other computers can reach it only when the settings say `"api": {"allow_lan": true}` (the
  first-run question "Use other screens in this building?"). It is then still plain HTTP,
  not encrypted: only for a network the station trusts.
- **Connect by IP address** (or `localhost` on the PC itself). A request whose `Host` header
  is a name other than `127.0.0.1`, `localhost`, `[::1]` or the address Aired listens on is
  refused with 421, before the key is looked at (`error.421.wrong-host`). When Aired listens
  on every address of the PC, any IP address is accepted as `Host`; a name never is.
- There is no CORS. A web page served from anywhere other than this Aired cannot use the API
  from a browser. The app's browser build works because Aired serves it itself (`/app/`,
  section 5).
- Every path starts `/api/v1`. **The `v1` in the path does not change with this contract.**
  "Version 2" is the version of this document (section 4).

### 2.2 Requests

- One request per connection. Every answer carries `Connection: close`,
  `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`.
- A body must come with a `Content-Length` (411 without; chunked bodies are refused, 411) and
  be at most **64 KB** (413, refused before it is read: `error.413.body-too-large`).
  **NEW (R1):** on `PUT …/log` and `POST …/log/check` only, the limit is 2 MB.
- Request line and headers: at most 16 KB (431), ASCII only, to arrive within 2 seconds of
  connecting; the whole request within 5 seconds (408).
- **Nothing in a path or a query is decoded.** No `%20`, no `+` for a space (the one
  exception is the library search's `q` and `category`, section 15, which carry words in
  any language). Station ids, item ids and dates must be
  written exactly:
  - station id: 1 to 32 of `a-z`, `0-9`, `-`;
  - item id in a path, query or command: `^[A-Za-z0-9_+-]{1,96}$` (a log item's own id is 1
    to 64 of `A-Za-z0-9_-`; the `+` appears in the ids Aired gives to fill, such as
    `w0458+fill1`);
  - date: exactly `YYYY-MM-DD`;
  - request id: `^[A-Za-z0-9_+-]{1,64}$`.
- A query parameter the route does not list, or one given twice, is refused with 400
  (`error.400.bad-query`).
- **Unknown fields in a request body are refused with 400**, never ignored
  (`commands.400-unknown-field`). A client must not send a field or a query parameter to an
  Aired that has not said it knows it (section 4).
- At most 16 requests are served at once; the next is answered 503 at once
  (`error.503.busy`). Of the 16, at most 8 may be connections that have not shown a key yet,
  so a client should send its whole request, key included, in one go.

### 2.3 Answers and errors

- A good answer is 200 with a JSON object (202 when a person is being asked: section 12,
  and a phone's request in section 18).
- **Every error is `{"error": "<plain words>"}`** with the HTTP status, at most 300
  characters, written to be shown to a person exactly as it is.
- **PLAN 4 (Task 0.1):** a refusal may carry a second field, `"code"`: a short fixed word a
  program can test (`never_for_assistant`, `on_air_off`, …). Errors that exist today carry no
  code. A client decides what to do from the **status** first, the `code` second, and never
  from the words. A client must accept an error with fields it does not know.

| Status | Means | Example |
|---|---|---|
| 400 | The request is not well formed: bad JSON, an unknown field or query parameter, a bad date or id, a missing reason. | `commands.400-missing-reason`, `error.400.bad-query` |
| 401 | No key, or one Aired does not know. Carries `WWW-Authenticate: Bearer`. | `error.401.no-token` |
| 202 | Nothing has been done yet: a person is being asked. **PLAN 4:** an assistant's on-air command (section 12). **LIVE:** a phone asking the studio to put it on air. | `commands.assistant.202-waiting`, `commands.live-on.phone.202-asked` |
| 403 | The key is known but may not do this. Today only: another site's page opening the live status. **PLAN 4:** the assistant's key on something it may not do; a setup route from another computer. **NEW (R1):** a screen without the right. | `error.403.not-allowed`, `commands.assistant.403-never-stop` |
| 404 | No such route, station, item, log or record. | `error.404.no-such-route`, `error.404.no-such-station` |
| 405 | Wrong method; the `Allow` header names the right one. | `error.405.wrong-method` |
| 408 | The request did not arrive in time. | |
| 409 | The command does not fit the state: nothing is playing, already stopped, not stopped, the item named is no longer on air. **NEW (R1):** someone else published first. | `commands.skip.409-not-on-air`, `log.put.409-newer-version` |
| 410 | **NEW (R1).** A pairing code that no longer works. | `pairing.claim.410-dead` |
| 411, 413, 431 | No `Content-Length`; body too large; headers too large. | `error.413.body-too-large` |
| 421 | The `Host` header is not this PC. | `error.421.wrong-host` |
| 422 | A log that cannot be played. | `commands.reload-log.422-cannot-play` |
| 426 | A plain request to the live status route. | `ws.events.426-not-a-websocket` |
| 429 | **PLAN 4 (A2).** The assistant asked too often. | `commands.assistant.429-too-many-waiting` |
| 500 | Something failed inside Aired. For a command: it may or may not have been done (section 10). | `commands.500-failed-part-way` |
| 501 | **NEW (R1).** A route of this contract that this Aired does not carry out yet. | `error.501.not-built` |
| 503 | Busy; or the status is not ready or too old; or a command was not taken within 2 seconds (it is then **not** carried out); or the live status connections are all in use. | `error.503.busy`, `commands.503-not-taken` |
| 505 | Not HTTP/1.0 or 1.1. | |

### 2.4 Times and numbers

- Every time is RFC 3339 text. The status's own `time` and the times in audit, alarm and
  what-aired lines are UTC (`…Z`), with as many decimals as are not zero. Times that belong
  to a log item (`started`, `ends`, `planned_start`, `next_hard.time`) carry the UTC offset
  the log wrote for that item: that is the station's own time, and it is the time screens
  show.
- A *block* is 10 ms of audio; block *k* starts at Unix time *k* × 10 ms. `from_block`,
  `playhead_block`, `start_block` are block numbers. Screens never show them.
- Levels are in dBFS (0 is full scale; −120 is the floor; `null` is "not known").

---

## 3. Who is asking: keys, tokens, rights, pairing

### 3.1 Today: one key (BUILT)

Every route except `GET /` needs the header

```
Authorization: Bearer <key>
```

(the word `Bearer` in any case, then one or more spaces). The live status route also accepts
the key as the query parameter `token` (section 7); no other route does. The key is 64 hex
characters in the file `api-token` in Aired's runtime folder, made at the first start. The
runtime folder is emptied when the PC restarts, so **today a restart of the PC makes a new
key**. A missing or wrong key is answered 401 (`error.401.no-token`). The key is never
written to any answer, event line or audit line. Whoever holds it may do everything.

### 3.2 Plan 4: a person's key and an assistant's key (PLAN 4, Task 0.2)

When the settings give a `keys_dir`, Aired knows two keys, each 64 hex characters, each in
its own file there, made when missing and kept across restarts:

| File | Who it is (`principal`) | Held by |
|---|---|---|
| `operator.key` | `operator`: a person | the status page, the `aired` command line, the app on the station PC |
| `assistant.key` | `assistant`: an AI | `aired-mcp` only |

Without `keys_dir`, Aired behaves as in 3.1: one key, and it is a person's. What each key may
do is section 3.4. This contract calls `operator.key` (or the single old key) **the person's
key**.

**How a program on the station PC finds Aired** (PLAN 4, Task 0.3; the app on the station PC
follows the same rule, so nobody copies a key by hand):

1. The settings file: the path in the environment variable `AIRED_SETTINGS` if set; else
   `%ProgramData%\Aired\aired.json` (Windows), `/Library/Application Support/Aired/aired.json`
   (Mac), `/etc/aired/aired.json` (Linux).
2. From it, as JSON: `runtime_dir`, `keys_dir`, `api.listen`, `api.port`.
3. The port: the file `<runtime_dir>/api-port`. The key: `<keys_dir>/operator.key`, or
   `<runtime_dir>/api-token` when there is no `keys_dir`.
4. Read all of this again before each new connection: after a restart the port or the key
   may have changed.

A browser cannot read files. **PLAN 4 (E2):** the status page takes the key from the address
it is opened with, `http://127.0.0.1:8787/#key=<key>`, keeps it for the browser session and
removes it from the address bar. **NEW (R1):** `/app/#key=<key>` does the same for the app's
browser build.

### 3.3 Paired screens (NEW, R1)

A screen that is not the station PC gets **its own token** by pairing (3.5). A screen token
is 64 hex characters, sent exactly like a key. Aired keeps the list of paired screens where a
restart of the PC does not lose it. A screen is always a person (`principal` `operator`), and
holds, **per station**, a set of **rights**:

| Right | Allows |
|---|---|
| `look` | Read the status, the log, what aired, alarms, the audit, the library; open the live status. |
| `air` | Skip, Play now, Stop, Back to log; put a live source on air, take it off, start a break, trim it (LIVE); mark an alarm seen; answer an assistant's request. |
| `log` | Publish a log, go back to a version, reload a log. |
| `admin` | Settings, the contact, pair and remove screens, the assistant's on-air switch; add, allow and remove phone remotes, change streams (LIVE). |
| `remote` | RESERVED and unused. A phone remote is paired by Project 6's own invite and holds no API token (section 18). No route asks for this right, and `rights` never holds it. |

The app offers ready-made sets when pairing; Aired stores only the rights:

| Offered as | Rights |
|---|---|
| Look only | `look` |
| Board operator | `look`, `air` |
| Programme director | `look`, `air`, `log` |
| Station manager | `look`, `air`, `log`, `admin` |

**The person's key is Station manager of every station on the PC**, always, and is the only
key that may use the setup routes (section 16).

A screen without the right a route needs is answered 403 with a sentence and
`"code": "not_allowed"`, and `"needs"` naming the right (`error.403.not-allowed`). A screen
with no right at all on a station is answered 404 "no such station" for that station, and
`GET /api/v1/stations` lists only the stations it holds a right on.

Removing a screen takes effect at once: its token is answered 401 from then on and its live
status connections are closed.

### 3.4 What the assistant's key may do (PLAN 4, Track A)

This table is Plan 4's, unchanged. Nothing else decides.

| | Person's key (and, with the right, a screen) | Assistant's key |
|---|---|---|
| Read (status, log, aired, alarms, audit, library, system) | yes | yes |
| `reload_log` | yes | yes, with a reason |
| `skip` (must name the item), `play_now`, `resume` | yes | only when the station's switch is on, and then only after a person presses Allow (section 12) |
| `stop` | yes | **never** |
| The switch, Allow / Don't allow, every setup route | yes | never |

For what this contract adds, the same rule is extended, on the main design's three levels
(reading: always; changing what has not aired yet: allowed, with a reason; on-air actions:
off unless switched on, and then a person confirms each; nothing that stops or silences:
never):

| | Assistant's key |
|---|---|
| `GET /api/v1/me`, `GET /api/v1/overview`, `GET …/contact`, `GET …/log/versions`, `POST …/log/check`, `GET …/library/<id>/audio` | yes (reading) |
| `PUT …/log` | **yes, with a reason, for changes to hours that are not on air** (the main design's second level). A publish from the assistant's key that changes, adds or removes any item of the part of the log on air (the rows of `on_air` in 13.2) is refused whole, 403 `on_air_part`, and nothing is written (`log.put.assistant.403-on-air`). An accepted one is a version like any other: audited with `principal` `assistant`, listed in Versions with its reason, undone by going back a version (`log.put.assistant`). The log check is the same for everyone, so an assistant can no more publish a log that cannot play than a person can; it can never stop or silence a station this way. |
| pairing, screens, settings, `PUT …/contact`, `POST …/alarms/seen`, `POST …/waiting/<id>` | never |
| Project 6's commands and routes (LIVE) | `docs/live/control-api-live.md` 4.9 and 5.1; summarised in section 18.1. In short: reading yes; `live_on`, `live_off`, `start_break` ask a person exactly as `skip` does; allowing a phone, `live_may_start`, `closure` and deleting a stream never. |

Refusals in this second table carry the NEW code `not_for_assistant` and their own sentence
("Only a person can do this. An assistant cannot."), except the log's, which says what
would work: "An assistant can change only the hours that are not on air. This change
touches the hour on air (3:00 to 4:00 pm). Nothing was published." Plan 4's code
`never_for_assistant` keeps its one fixed sentence, which is about stopping a station; no
new command may fall into that sentence by default.

**For Plan 4:** `PUT …/log` is its `Level::Plan`, the level of `reload_log`. Nothing in
Plan 4's text forbids it (its table gives the assistant "`reload_log` (changes what has not
aired yet)" and has no row for a route that did not exist when it was written); the row to
add is in `docs/api/README.md`, "Amendments".

No screen token is ever an assistant, and the assistant's key can never be given rights.

### 3.5 Pairing a screen (NEW, R1)

1. On a screen that is Station manager: `POST /api/v1/pairing` with the stations and rights
   the new screen is to have. Aired answers a **six-digit code**, good for **5 minutes**, that
   works **once** (`pairing.create`). It also answers the PC's addresses and port, for the
   person to read out. Refused with 409 `lan_off` when other screens cannot reach Aired at
   all (`pairing.create.409-lan-off`).
2. On the new device the person types the address and the code and gives the screen a name.
   The device sends `POST /api/v1/pairing/claim` **with no key** (the only API route that
   takes none): `{"code": "482913", "name": "Studio tablet"}`. Aired answers the new token
   and what the screen may do (`pairing.claim`). The token appears in this one answer and
   never again: the device keeps it in its secure storage.
3. A wrong code is 403 `code_wrong` with `tries_left` (`pairing.claim.403-wrong-code`).
   After **5** wrong tries, after 5 minutes, or once used, the code is dead: 410 `code_dead`
   (`pairing.claim.410-dead`). At most 3 codes are alive at once on a PC; a fourth kills the
   oldest.

`name` is 1 to 40 characters with no control characters. `rights` may hold only `look`,
`air`, `log`, `admin`. `valid_until` (a time, or null) makes a screen stop working by itself.

Managing screens (Station manager only): `GET /api/v1/screens` (`screens.list`),
`PUT /api/v1/screens/<id>` to change name, rights, `pinned_simple` or `valid_until`
(`screens.put`; fields left out stay as they are), `DELETE /api/v1/screens/<id>`
(`screens.delete`). Each takes `who` and `reason` like a command and is written to the audit
of every station concerned, as commands `pair_screen`, `set_screen`, `remove_screen`.

### 3.6 Who am I (NEW, R1)

`GET /api/v1/me` answers who the key is and what this Aired can do:

| Field | Meaning |
|---|---|
| `contract` | `2`: the version of this document the Aired was built to. |
| `kind` | `person_key`, `screen` or `assistant`. |
| `id`, `name` | The screen's id and name (`id` null for the two keys). |
| `this_pc` | True when this connection comes from the station PC itself. |
| `pinned_simple` | A station manager chose "Keep this screen simple". |
| `stations` | The stations this key can see: `id`, `name` (as people write it), `rights`. |
| `capabilities` | What this Aired has built (section 4). |

Examples: `me.person-key`, `me.screen`, `me.assistant`.

### 3.7 `who`, `source` and the audit

- **BUILT.** A command's body may say `who` (free text, "unnamed" when left out) and
  `source` (`page` or `api`; `api` when left out; anything else is refused with 400). Both
  are labels the client gives about itself.
- **PLAN 4 (0.2).** `source` may be `page`, `api`, `cli` or `mcp`; any other value is
  recorded as `api` instead of being refused. The audit line gains `principal` and
  `confirmed_by`.
- **NEW (R1).** With a **screen token**, Aired writes the audit's `who` from the token: the
  screen's name, or `<who from the body> (<screen name>)` when the body gives a `who` (the
  optional "Who's on the board?"). `source` is then `app` whatever the body says. With the
  person's key, `who` and `source` are taken from the body as before; the app on the station
  PC sends `"source": "app"` (only to an Aired that lists the capability `roles`; an older
  one would refuse or mislabel it, so there the app sends no `source`).
- **LIVE.** `source` `phone` for commands that arrive through a phone remote's session
  (`who` is the phone's name), and `closure` for ones from a contact closure. Both come
  from Aired's own programs on the station PC, with the person's key.
- So the whole list is `page`, `api`, `cli`, `mcp`, `app`, `phone`, `closure`. A client
  shows a word it does not know as it is.

---

## 4. Versions: how old apps and new stations live together

There is one rule in each direction.

**Aired promises** (for as long as the path says `/api/v1`):

1. A route, a field of an answer, or a value of a fixed list that exists is never removed,
   renamed or given a new meaning.
2. New things are only added: new routes, new fields in answers, new commands, new optional
   fields in request bodies, new alarm keys, new values in lists.
3. A request that was right for an older Aired is right for a newer one, with the same
   result. (One exception, made by Plan 4 and stated here once: with `keys_dir` set, the
   assistant's key is refused things the single old key could do.)
4. Everything added is announced in `capabilities` (below) from the moment it works.

**A client must:**

1. Ignore fields it does not know, in every answer and every live status message.
2. Show, not crash on, a value it does not know: an unknown alarm key (`alarm.unknown-key`),
   an unknown `outcome`, `ended`, `source`, `kind`, `state`, `code`. The rule for each is
   given where the list is defined; in general: show Aired's own words, and switch off only
   the control that depends on understanding the value.
3. Treat a field that is missing as "this Aired does not have it" and behave as section 6
   says for each field (never as an error).
4. **Never send** a route, query parameter, body field or command to an Aired whose
   `capabilities` do not include it. Aired refuses unknown ones with 400 or 404; the point of
   the rule is that a control is hidden, not that it fails when pressed.

**Finding out what an Aired can do.** On connecting (and again after any reconnect):

1. `GET /api/v1/me`. A 200: use its `capabilities`.
2. A 404 "no such route" (`error.404.no-such-route`): this Aired has no track R1 work yet.
   Ask `GET /api/v1/system` (`system.get`). A 200 means a **Plan 4** Aired: take the
   capabilities to be `alarm_parts`, `assistant_requests`, `library`, `setup`, and the key to
   be the person's key with every right, unless a command is answered 403
   `never_for_assistant`, which means it is the assistant's key.
3. A 404 there too: an Aired **as built today**. The routes of the BUILT label only; one key
   with every right; no capabilities.
4. A 401 at any step: the key is not known (section 8, "Signed out").

**Capabilities.** Each is a fixed word; the list only grows.

| Capability | The Aired has | Section |
|---|---|---|
| `roles` | screen tokens, rights, `who` from the token, `source` `app` | 3 |
| `pairing` | pairing codes and the screens routes | 3.5 |
| `overview` | `GET /api/v1/overview`; `name`, `local_time` in the status | 5, 6 |
| `events_short` | `rate` and `short` on the live status | 7 |
| `alarm_parts` | `happened`, `doing`, `todo` on alarms; `summary` in the status | 11 |
| `alarm_seen` | `needs_person`, `seen`, `POST …/alarms/seen` | 11 |
| `contact` | `GET/PUT …/contact` | 11 |
| `assistant_requests` | `…/access`, `…/waiting/<id>`, `assistant_on_air` and `waiting` in the status | 12 |
| `log_edit` | the edit fields of `GET …/log`, `POST …/log/check`, `PUT …/log`, `log_version` in the status | 13 |
| `log_versions` | `GET …/log/versions`, `GET …/log?…&version=` | 13 |
| `library` | `GET …/library` | 15 |
| `library_audio` | `id`, `intro_seconds`, `last_aired` on library items; `GET …/library/<id>/audio` | 15 |
| `setup` | `GET /api/v1/system`, the `/api/v1/setup/…` routes | 16 |
| `settings` | `GET/PUT …/settings` | 16 |
| `assistant` | `…/assistant`, `…/assistant/messages` | 12 |
| `app_served` | this Aired serves the app's browser build at `/app/` | 5 |
| `live` | LIVE: live sources and phone remotes: `…/live`, `…/live/invites`, `…/live/devices`, the live commands, `live` in the status and `live_class` on outputs, live rows and `covered` in what aired, `side_items` in the log | 18 |
| `streams` | LIVE: `…/streams`, `streams` in the status | 18 |
| `live_assist`, `carts` | RESERVED for a later plan (section 17). **No Aired lists either word in this version**, and no route, field or command depends on them. | 17 |

A capability may be listed for one key and not another (`me.screen`): the app hides what is
not listed.

**The contract's own version.** `contract` in `GET /api/v1/me` is `2`. It goes up only if
rule 1 above ever has to be broken, and then the path changes to `/api/v2` and the old path
keeps working for at least one released version of Aired. An app that reads a `contract`
higher than it knows carries on by the capabilities it does know and shows, under Settings →
About, "This Aired is newer than this app. Update the app to see everything it can do."

---

## 5. Every route at a glance

`…` stands for `/api/v1/stations/<station id>`. "Right" is what a paired screen needs (the
person's key has every right); "Asst." is whether the assistant's key may call it.

### Built today

| Route | Right | Asst. | Answers | Section |
|---|---|---|---|---|
| `GET /` | none (no key) | | The built-in status page (HTML): the "safe board". It holds no station data and no key. | |
| `GET /api/v1/stations` | any | yes | `{"stations": ["wxyz-fm", …]}` (`stations.list`) | |
| `GET …/status` | `look` | yes | The status | 6 |
| `GET …/log?date=YYYY-MM-DD` | `look` | yes | The log in force, with planned times | 13 |
| `GET …/aired[?date=YYYY-MM-DD]` | `look` | yes | What aired that day | 14 |
| `GET …/alarms[?history=1]` | `look` | yes | The active alarms, or their history | 11 |
| `GET …/audit` | `look` | yes | The last 500 commands received | 14 |
| `POST …/commands` | by command | by command | Carries out one command | 9 |
| `GET …/events` | `look` | yes | The live status, as a WebSocket | 7 |

### Added by Plan 4

| Route | Right | Asst. | Task | Section |
|---|---|---|---|---|
| `GET /api/v1/system` | any | yes | 0.2 | 16 |
| `GET /setup` | none (no key) | | 0.2, D3: the setup page (HTML) | |
| `GET …/access` | `look` | yes | A1 | 12 |
| `PUT …/access` | `admin` | never | A1 | 12 |
| `GET …/waiting/<id>` | `look` | yes | A2 | 12 |
| `POST …/waiting/<id>` | `air` | never | A2 | 12 |
| `GET …/library?q=&category=&limit=` | `look` | yes | A3 (with the amendment of section 15: letters of any language) | 15 |
| `POST /api/v1/setup/folders`, `new-folder`, `devices`, `test-sound`, `check`, `apply`, `current`, `progress`, `test-log`, `run-mode` | the person's key, from the station PC only | never | D2 | 16 |

### New for the app

| Route | Right | Asst. | Builds | Section |
|---|---|---|---|---|
| `GET /api/v1/me` | any | yes | R1 | 3.6 |
| `POST /api/v1/pairing` | `admin` on every station named | never | R1 | 3.5 |
| `POST /api/v1/pairing/claim` | none (no key) | | R1 | 3.5 |
| `GET /api/v1/screens`, `PUT /api/v1/screens/<id>`, `DELETE /api/v1/screens/<id>` | `admin` | never | R1 | 3.5 |
| `GET /app/…` | none (no key) | | R1 | below |
| `GET /api/v1/overview` | any (rows for stations with `look`) | yes | R1 | 6.6 |
| `GET …/events?rate=&short=` | `look` | yes | R1 | 7 |
| `POST …/alarms/seen` | `air` | never | R1 | 11 |
| `GET …/contact` | `look` | yes | R1 | 11 |
| `PUT …/contact` | `admin` | never | R1 | 11 |
| `POST …/log/check?date=` | `look` | yes | R1 | 13 |
| `PUT …/log?date=` | `log` | yes, with a reason, hours not on air only | R1 | 13 |
| `GET …/log/versions?date=` | `look` | yes | R1 | 13 |
| `GET …/log?date=&version=N` | `look` | yes | R1 | 13 |
| `GET …/library/<id>/audio[?small=1]` | `look` | yes | R4, wired by R1 | 15 |
| `GET …/settings` | `admin` | never | R1 | 16 |
| `PUT …/settings` | `admin` | never | R1 | 16 |
| `GET …/assistant` | `look` | yes | P7 | 12 |
| `GET …/assistant/messages`, `POST …/assistant/messages` | `look` to read, `air` to ask | never | P7 | 12 |

### Added by Project 6 (LIVE)

Defined in `docs/live/control-api-live.md`, section 5; the rights and the assistant's
limits are its 5.1 and are repeated here so that this table is complete.

| Route | Right | Asst. | Section |
|---|---|---|---|
| `GET …/live` | `look` | yes | 18 |
| `POST …/live/invites` | `admin` | yes, with a reason | 18 |
| `GET …/live/devices` | `look` | yes | 18 |
| `POST …/live/devices/<id>/allow` | `admin` | never | 18 |
| `DELETE …/live/devices/<id>` | `admin` | yes, with a reason, when that phone is not on air | 18 |
| `GET …/streams` | `look` | yes | 18 |
| `PUT …/streams/<name>` | `admin` | yes, with a reason | 18 |
| `DELETE …/streams/<name>` | `admin` | never | 18 |
| `POST …/streams/test` | `admin` | yes | 18 |

### Reserved

| Route | For | Defined in |
|---|---|---|
| `https://<relay>/pc/<pc id>/api/v1/…` and the fleet and push routes | Project 2 | not written yet; section 19 says what the app expects |
| `…/carts` | a later plan | section 17 |

**`GET /app/…` (NEW, R1).** Aired serves the files of the app's browser build from a folder
beside the supervisor, without a key (the files hold no station data and no key; the app asks
the API with a key like any client). `/app/` and any path under it that is not a file answers
`index.html`. Every answer forbids loading anything from elsewhere
(`Content-Security-Policy` with `default-src 'self'` and `connect-src 'self'`), as the
built-in page's does. `GET /` is unchanged. When the folder is missing, `/app/` answers 404
and the capability `app_served` is not listed.

**Not-built-yet stubs (NEW, R1, first step).** Until a route of the "New for the app" table
is carried out, Aired answers it 501 with `"code": "not_built"` (`error.501.not-built`) and
does not list its capability. The mock fills the same routes in.

---

## 6. The status

`GET …/status` (BUILT) answers what one station is playing and how it is, as Aired last saw
it. Aired makes a new one four times a second. The live status (section 7) sends the same
object.

Examples: `status.on-air`, `status.fallback`, `status.stopped`, `status.silence-switched`,
`status.nothing-reaching-output`, `status.not-playing`, `status.no-item`; with everything
this contract adds, `status.v2.everything`; with Project 6's fields, `status.live`.

- 503 until the first status is ready (`status.503.not-ready`).
- 503 "status not available" when the newest is over 3 seconds old
  (`status.503.stale`): an old status is refused rather than served as current.

### 6.1 Fields that exist today (BUILT)

| Field | Type | Meaning |
|---|---|---|
| `station` | text | The station's id. |
| `time` | time, UTC | When this status was made. |
| `age_ms` | whole number | How old the status was when Aired sent it. Never negative. |
| `playhead_block` | whole number or null | Where the furthest sound output is playing; null when no output plays. |
| `stopped` | true/false | Someone pressed Stop; the station is silent until a `resume`. |
| `now` | item or null | The item of the log at this moment (an *item* is described below). Null when nothing is scheduled. **It is "on air" only if the headline rule (6.2) says ON AIR.** |
| `next` | list of items | The next items to start, at most three, in order. |
| `next_hard` | `{"time", "in_ms"}` or null | The next timed item's time (station's offset) and the milliseconds until it. |
| `outputs` | list | Each sound output, the main one first: `name`, `device`, `running` (its program runs), `playing` (it has a sound device open and audio is going to it), `source` (`"a"`, `"b"`: an engine, so the programme; `"fallback"`; `"silence"`; null before any), `peak_l`, `peak_r` (dBFS or null), `offset_ms`, `ppm` (clock detail, for engineers). |
| `engines` | list | The two engines: `role` (`"a"`, `"b"`), `running`, `pid` (or null), `restarts`. |
| `fallback_ready` | true/false | The fallback audio's player runs and has audio. |
| `alarms` | list of alarms | The active alarms (section 11). |
| `disk_free_bytes` | whole number or null | Free space on the audio store's disk. |

An **item** in `now` and `next`:

| Field | Meaning |
|---|---|
| `item_id`, `log_date` | Which item of which day's log. Together they name the item in commands. |
| `kind` | The log's kind (`song`, `voice_track`, `spot`, `imaging`, `liner`, `id`, `sweeper`, `bed`), or `fill` for fill Aired added, or `unknown`. |
| `title`, `artist` | Text or null (always null for fill). |
| `started`, `ends` | When it starts (or started) and ends, in the station's offset. |
| `progress_ms` | Milliseconds played so far; 0 for an item that has not started. |

### 6.2 The headline: what is really on air (BUILT rule; computed by the client)

The big word on a board is worked out from the status in this order; the first that fits
wins. `main` is `outputs[0]`.

| # | If | Headline | Line under it |
|---|---|---|---|
| 1 | `time` is null (section 7) | `STARTING` | Aired is starting; no status yet |
| 2 | there is no `main`, or `main.running` is false | `NOT PLAYING` | The sound output is not running |
| 3 | `main.playing` is false | `NOT PLAYING` | The sound output is not playing (no sound device open) |
| 4 | `stopped` | `STOPPED` | Silent (stopped) |
| 4a | (LIVE; only where `main.live_class` exists) `main.live_class` is `"cover"` or `"priority"` | `LIVE` | "<name> is on air", for the first entry of `live.sources` whose `state` is `on_air` |
| 5 | `main.source` is `"fallback"` | `FALLBACK` | Fallback audio is on air |
| 6 | `main.source` is `"silence"` | `SILENCE` | Nothing is reaching the output |
| 7 | `now` is not null | `ON AIR` | the item's title and artist, with its progress bar |
| 8 | otherwise | `ON AIR` | Nothing is on air |

For rows 2 to 6 (4a included), when `now` is not null the screen adds "The log is at:
<title>" and shows no progress bar. The mock and the app must both follow this table; `GET /api/v1/overview`
(6.6) gives the same word as `state`, worked out by Aired.

**Skip, Play now and the like act on `now` only when the headline is row 7.**

### 6.3 Fields added by Plan 4

| Field | Type | Task | Meaning |
|---|---|---|---|
| `assistant_on_air` | true/false | 0.2, A1 | The station's switch: an assistant may ask to change what is on air. |
| `waiting` | list of `Waiting` | 0.2, A2 | The assistant's requests waiting for a person now (section 12). Empty when none. |
| `summary` | `{"colour", "text"}` | E2 | **The one summary sentence about the station**, the same on the status page, the command line, to an assistant **and in the app** (it is the top line of the app's Simple mode: section 11.1): `colour` is `green`, `amber` or `red`; `text` is for example "ON AIR — everything is normal", "ON AIR — 2 things need attention", "OFF AIR — Fallback audio is on air". (Plan 4 fixes the sentence and that it is sent as `summary`; the two field names inside are this contract's: section 22, call 4.) |
| each alarm: `happened`, `doing`, `todo` | text or null | 0.2, E1 | Section 11. |

A client that does not find `assistant_on_air` treats it as false; no `waiting`, as an empty
list; no `summary`, it makes the same sentence itself by the rule in 11.1.

### 6.4 Fields added for the app (NEW)

| Field | Type | Builds | Meaning | If missing |
|---|---|---|---|---|
| `name` | text | R1 | The station's name as people write it ("WXYZ-FM"). | Show the id. |
| `local_time` | time with the station's offset | R1 | `time` again, in the station's own time zone, for the clock on every screen. | Use the offset of `now.started`, else of `next_hard.time`, else show the time as UTC and say so. Never the device's clock. |
| `log_date`, `log_version` | date, whole number (both null when no log was ever published) | R1 | The station's current log date and the newest published version of it. When `log_version` changes, a screen showing that day reads the log again. | Read the log again every 60 s while it is on screen. |
| each alarm: `needs_person`, `seen` | true/false; `{"by", "at"}` or null | R1 | Section 11. | Section 11. |
| `short` | true | R1 | Present only on a short live status message (section 7). | |

**Name clash, settled:** the app design called the assistant's requests `approvals` and
used `waiting` for something else. Plan 4 already uses `waiting` for the assistant's
requests, so that name is Plan 4's; there is no field called `approvals`. The status has
no `assist`, `mode` or `carts` field in this version (section 17).

### 6.5 Fields added by Project 6 (LIVE)

Defined in `docs/live/control-api-live.md`, section 6, and shown in `status.live`:

| Field | Meaning | If missing |
|---|---|---|
| `live` | Null when the station has no live sources set up. Else `running`, `sources[]`, `window`, `requests`, `late`. **`live.sources` is the one list of live sources and phone remotes**: each entry has `source`, `name`, `type` (`phone`, `card`), `state` (`offline`, `connected`, `standby`, `on_air`, `in_break`, `stalled`), `mode`, `title`, `since`, `until`, `peak_db`, `path`, `quality`, `last_event`. There is no `remotes` field. | No live sources; hide everything of section 18. |
| `streams` | A list: `name`, `title`, `connected` for each internet stream. | No streams. |
| each output: `live_class` | `none`, `over`, `cover` or `priority`: what that output really mixed last. | `none`. |

A client without Project 6 support ignores them.

### 6.6 Overview (NEW, R1)

`GET /api/v1/overview` answers one short row per station this key may look at, in settings
order, in one request (`overview.get`):

| Field | Meaning |
|---|---|
| `time` | When Aired answered (UTC). |
| `stations[].id`, `name` | The station. |
| `state` | The headline of 6.2, as a fixed word: `on_air`, `live` (row 4a), `fallback`, `stopped`, `silence`, `not_playing`, `starting` (no status yet), `stale` (the newest status is over 3 s old). A client shows an unknown word as it is, in capitals, and never as "on air". |
| `live_on_air` | True when any entry of the status's `live.sources` has `state` `on_air` (a covering source or one over the log); false when none has, and on an Aired without Project 6; null when not known. |
| `title`, `artist` | The item on air when `state` is `on_air`, else null. |
| `since` | Since when `state` has been what it is, when Aired knows; else null. |
| `alarms` | `{"count", "worst"}`: how many are active and the worst severity (`critical`, `warning`, `info`, or null). |
| `age_ms` | How old that station's status is; null when there is none. |

The app's Stations screen reads this every 5 seconds while it is showing (never faster), and
applies section 8 to the whole answer: the age of a row is the time since the answer arrived
plus the row's `age_ms`. A row over 3 seconds old is shown as NOT LIVE with "last heard from
<time>", never as on air.

---

## 7. Live status (WebSocket)

`GET …/events` (BUILT) is upgraded to a WebSocket (version 13). Aired then sends the status
as JSON **text messages**: the same object as `GET …/status`, with the alarms as they are at
that moment and `age_ms` (how old the status was when sent).

- **When.** Four times a second; and **at once** when an alarm is raised or cleared, and when
  the client joins. **PLAN 4 (A2):** also at once when an assistant's request starts or stops
  waiting.
- **Before the first status** the message is
  `{"station": "<id>", "time": null, "age_ms": null, "alarms": […]}` (`ws.status.starting`).
- A message whose `age_ms` is over 3000 is not current (`ws.status.stale`).
- **Opening it.** Send `Upgrade: websocket`, `Connection: Upgrade`,
  `Sec-WebSocket-Version: 13` and a `Sec-WebSocket-Key`. Without them the answer is 426
  (`ws.events.426-not-a-websocket`).
- **The key.** An installed app sends the `Authorization` header as on any route. A browser
  cannot put a header on a WebSocket, so this route, and no other, also takes
  `?token=<key>`. An installed app must not use the query form.
- **Origin.** If the request carries an `Origin` header (browsers always send one), it must
  be `http://` followed by the request's own `Host`; anything else is 403
  (`ws.events.403-other-origin`). So in a browser, only a page served by this same Aired can
  open the live status: the built-in page and `/app/`. An installed app sends no `Origin`.
- **Limits.** At most **8 live connections per station and 32 on the PC**; the next is 503
  (`ws.events.503-full`). **A screen opens one connection per station it is showing and
  shares it between everything on that screen.**
- **What a client sends:** nothing. Aired pings every second; the client must answer each
  ping with a pong (WebSocket libraries do this by themselves). A ping unanswered for 5
  seconds, or data that cannot be sent for 5 seconds, ends the connection. A message or frame
  from the client over 4 KB ends the connection; anything else it sends is ignored.
- **Closing.** Aired closes a connection when it stops, and (NEW, R1) when the screen's
  token is removed. A client told nothing more than "closed" connects again (section 8.3);
  if the key is no longer good, the new connection is answered 401.

Examples: `ws.status.on-air`, `ws.status.alarm-raised`.

### 7.1 Slower and shorter (NEW, R1; capability `events_short`)

`GET …/events?rate=1&short=1`

| Parameter | Values | Meaning |
|---|---|---|
| `rate` | `4` (the default) or `1` | Messages a second. Changes (an alarm, a waiting request) are still sent at once. |
| `short` | `1` | The short form: the same object **without** `playhead_block`, `engines`, `disk_free_bytes`, and without `device`, `offset_ms`, `ppm` in each output; plus `"short": true`. Everything else is there, so one reader handles both forms. |

`ws.status.short`. The app asks for `rate=1&short=1` when it is not on the station's own
network (through the relay, or on mobile data), and the full four a second otherwise.
**Today the route refuses any query parameter but `token`** (`ws.events.400-unknown-query`),
so an app sends these only when the capability is listed.

---

## 8. How fresh the picture is (the staleness rules)

A screen must never show an old picture as the present, and must switch off the controls that
act on the picture when it is old. These rules are the same on every screen and are decided
in one place in the app.

### 8.1 Measuring age

```
age = (time since the last live status message arrived) + (that message's age_ms)
```

"Time since it arrived" is measured with the device's steady stopwatch clock (the one that
never jumps), **never** by comparing the device's wall clock with `time` in the status. A
device with the wrong time must not be able to fool this.

### 8.2 The levels

| Level | When | Mark | What the screen does |
|---|---|---|---|
| **Live** | age under 1.5 s | `● LIVE` | Everything on. |
| **Slow** | age 1.5 s to 3 s | `◐ SLOW` | Still treated as live; controls on. Meters hold their last value and say "(slow)". |
| **Not live** | age over 3 s; or no connection; or the last message had `age_ms` over 3000 | `○ NOT LIVE` and an amber band | Everything greyed and headed "as of <time>". Controls by 8.4. Countdowns stop and show the time they were last right. |
| **Long gone** | not live for over 60 s | the same, plus a reason | Progress bars, countdowns and meters are removed, not frozen. The band says which it is (8.5) and offers **Try now**. |
| **Starting** | connected, and the last message had `time` null | amber band "Aired is starting…" | Controls as Not live. |
| **Signed out** | any answer was 401 | full screen | "This screen is no longer paired with <station>." **Pair again**. No controls. (On the station PC the app first reads the key file again, section 3.2, and only shows this if the new key is refused too.) |

3 seconds is the same line Aired itself draws (`GET …/status` refuses older) and the built-in
page uses. The band always carries "Losing this screen does not stop the station."

### 8.3 Reconnecting

When the connection ends or cannot be made, the app tries again after 1 second, then more
slowly, up to once every 10 seconds, for as long as the screen is open; **Try now** tries at
once. Each try starts with the steps of section 4 only if the last answer was a 401 or a
404; otherwise it simply opens the live status again.

### 8.4 Controls while not live

> A control that acts on what the screen shows is off while the screen is not live. A control
> that makes the station safe stays on, and says the display is not live.

| Control (command) | Live or Slow | Not live, Long gone, Starting |
|---|---|---|
| Skip this (`skip`), Play now (`play_now`), Publish (`PUT …/log`), Reload (`reload_log`); putting a live source on air (`live_on`), Start break (`start_break`), allowing a phone (LIVE) | on | **off**, with "Not connected: these are off until the live display is back." |
| Allow, for an assistant's request | on | **off** |
| **Stop** (`stop`) | on | **on**; its sentence adds "The display is not live. Aired will still be asked to stop the station." |
| **Back to log** (`resume`); **End remote** (`live_off`, LIVE: it can only return the station to its log, and always answers 200) | on when it would do something | **on**, with the same added line |
| No, for an assistant's request | on | on |
| Looking at the log, what aired, alarms | on | readable, greyed, headed "as of <time>" |

- A question left open follows the display: if the screen stops being live while "Skip?" is
  showing, the question becomes "Not sent: the display is not live." and nothing is sent.
- **Nothing is queued.** A command that could not be sent is never sent later by itself. The
  person presses again.
- Controls come back by themselves when a live status arrives.

### 8.5 Saying why

When Long gone, the band names the first of these that is true: "This device has no network";
"Can't reach the station PC at <address>" (no connection could be made); "The station PC is
not connected to aired.com (since <time>)" (through the relay only; section 19); "Aired is
not sending live status" (connected, but the messages are old or have stopped). On the
station PC it adds: "If you can hear the station, it is still playing. Open the safe board:
http://127.0.0.1:8787/".

### 8.6 Slow answers

The app measures how long each request takes. When the last few took over 1.5 seconds it
says, beside the controls, "Slow connection: buttons take about 2 seconds." It does not
switch them off for slowness alone. Reading routes are polled no faster than Aired intends:
what aired every 15 seconds while on screen; the log when `log_version` changes; the overview
every 5 seconds.

---

## 9. Commands

`POST …/commands` (BUILT) carries out one command for one station. The body is one JSON
object:

| Field | Needed | Meaning |
|---|---|---|
| `command` | always | The command's name. |
| `reason` | always | Why: 1 to 200 characters, no control characters (no line breaks). Written to the audit. |
| `who` | no | Who: 1 to 200 characters, no control characters. "unnamed" when left out. Section 3.7. |
| `request_id` | no (an app always sends one) | The client's own id for this press: section 10. |
| `source` | no | Section 3.7. |
| `item_id`, `log_date` | by command | The item the command means. |
| `date` | `reload_log` only | The log date to reload. |
| others | by command | Only the ones listed for that command. Any other field is refused (400). |

### 9.1 The answer

200, for every command carried out:

| Field | Meaning |
|---|---|
| `from_block` | The first block the command changes. |
| `heard_at` | When that block is heard (UTC). For screens: "you will hear it at…". |
| `detail` | What was done, in plain words. May have more sentences added after a `;` (a clock that moved back; engines being restarted): show it whole. |
| `duplicate` | True when this `request_id` had been answered before: this is the first answer again and nothing was done a second time. |
| `unchanged` | True only for a `reload_log` (or `PUT …/log`) of a log identical to the one in use. |
| `date` | The log date a `reload_log` loaded; null for every other command. |

A client must accept extra fields here.

**When a command is heard.** At `from_block`: the furthest output's playhead, plus the
engines' look-ahead (0.3 s unless the settings say otherwise), plus 0.1 s. The promise: heard
within the look-ahead plus 0.2 s of being sent, so half a second with the usual settings.

### 9.2 Commands that exist today (BUILT)

| Command | Fields | Right | Does | Refusals |
|---|---|---|---|---|
| `skip` | `item_id` **and** `log_date`, or neither | `air` | Cuts the item on air (20 ms fade) and goes on with the next. With an item named: only if that item is the one on air when the skip takes effect; otherwise nothing is skipped. | 409 the item named is no longer on air (`commands.skip.409-not-on-air`); 404 nothing is on air to skip (`commands.skip.404-nothing-to-skip`); 400 only one of the two fields (`commands.skip.400-half-named`) |
| `stop` | | `air` | Silence from `from_block` (played by the engines, with a 50 ms fade before); the log moves on underneath. | 409 already stopped (`commands.stop.409-already-stopped`) |
| `resume` | | `air` | Back to the log, wherever it is by then. Screens call it **Back to log**. | 409 not stopped (`commands.resume.409-not-stopped`) |
| `play_now` | `item_id`, `log_date` (both needed) | `air` | Plays an item of the part of the log on air that has not started: everything before it is skipped. | 404 already started, or not in the part on air (`commands.play-now.404-already-started`, `commands.play-now.404-another-part`) |
| `reload_log` | `date` (optional) | `log` | Publishes the file `logs/<date>.json` now. Without `date`: the station's current log date, chosen by Aired; the answer's `date` says which. | 404 no such file (`commands.reload-log.404-no-file`); 422 the log cannot be played (`commands.reload-log.422-cannot-play`); 400 no date and no log was ever published |

Good answers: `commands.skip`, `commands.skip.unnamed`, `commands.stop`, `commands.resume`,
`commands.play-now`, `commands.reload-log`, `commands.reload-log.unchanged`.

Refusals any of them can get: 400 a missing or bad field (`commands.400-missing-reason`,
`commands.400-unknown-command`, `commands.400-unknown-field`); 409 "nothing is playing" when
no sound output of the station runs, for every command but `reload_log`
(`commands.409-nothing-playing`); 503 not taken (`commands.503-not-taken`); 500 failed
part-way (`commands.500-failed-part-way`).

**An app always names the item** (`item_id` and `log_date` from the status it is showing)
when it sends `skip`. A `skip` that names nothing skips whatever is on air when it lands; no
screen sends that form.

### 9.3 Commands added for the app

**None in this version.** The app design's new commands were all for "the log waits for
the talent" and hot buttons, which are not built now (section 17). Rules any later on-air
command follows, taken from the ones that exist: it takes `request_id`; it names the item
it means and does nothing, saying so with 409, when that item is no longer the one; it
requires `reason`; it is audited; it answers the fields of 9.1.

### 9.4 Commands added by Project 6 (LIVE)

Defined in `docs/live/control-api-live.md`, section 4; who may send each is its 4.9.

| Command | Fields | Right | Asst. | Does |
|---|---|---|---|---|
| `live_on` | `live_source`; optional `mode`, `until`, `at` (with `item_id`, `log_date` for `"after_item"`) | `air` | asks a person | Puts a live source or a phone remote on air (`commands.live-on`, `commands.live-on.after-item`, `commands.live-on.409-silent`) |
| `live_off` | `live_source` (an id, `phone:<device id>`, or `all`) | `air` | asks a person | Takes it off; the log is heard. Always 200 (`commands.live-off`, `commands.live-off.not-on-air`). Screens call it **End remote** |
| `start_break` | optional `break_id` | `air` | asks a person | Starts the next break early (`commands.start-break`, `commands.start-break.409-not-next`) |
| `live_level` | `live_source`, `gain_db` | `air` | yes with a reason off air; asks a person on air | Trims a source (`commands.live-level`) |
| `live_may_start` | `live_source` (a phone), `until` | `air` | never | "This phone may put itself on air until…" (`commands.live-may-start`) |
| `record_start`, `record_stop` | `live_source`, `name`, `max_seconds`; `name` | `air` | yes, with a reason | Records a feed for later play (`commands.record-start`, `commands.record-stop`) |
| `closure` | `input`, `state` | the person's key only | never | A contact closure, from Aired's own program (`commands.closure`) |

**`live_source`, not `source`:** in a command body `source` is already the audit label of
3.7, so the field that names a live source has its own name. (In the status and everywhere
else the id is under `source`; a board sends `live.sources[].source` as `live_source`.)

A live command is heard about 50 ms after it is taken, not the half second of 9.1
(`start_break` excepted). No other project may use these names. **There are no
`remote_go_live`, `remote_start_break` or `remote_hand_back` commands**: the app design's
three names were never built; a phone remote sends its requests through its own audio link
and they arrive as `live_on`, `live_off` and `start_break` (section 18).

### 9.5 Fixed reasons

The API requires a reason; the app does not make an operator type one for on-air buttons. It
sends a fixed, true sentence naming the control and the screen, for example
"Skip pressed on the board (Studio tablet)", and offers **Add a note** afterwards (a note is
kept by the app with its own record of the press; it is not a second command). Publishing a
log asks for a reason.

---

## 10. Request ids and sending again

These rules are what make a double tap, a slow answer and two people at once harmless.

**What Aired does (BUILT).**

- A `request_id` seen in the last **10 minutes** is answered with the **first answer** (the
  same `from_block`, `"duplicate": true`; a refusal is answered with the same refusal) and is
  not carried out again (`commands.skip.duplicate`).
- A refusal answered for an id is answered again for that id for 10 minutes, even if the
  station has changed since. To try again after a refusal, use a new id.
- An Aired that restarts reads the ids of the commands **done** in the last 10 minutes back
  from the audit, so a repeat after a restart is not carried out twice either.
- **503 for a command means it was not carried out and never will be.** One atomic step
  decides between "taken" and "given up".
- 500 "failed while carrying this out" means **it may or may not have been done**; the same
  id gets that same answer again, never a second go.
- **PLAN 4 (A4):** an Aired killed in the middle of a command answers the same id, after its
  restart, "it may or may not have been done: check the status", and does not carry it out
  again.

**What a client must do.**

1. **Make a new `request_id` at the moment of each press** (random, at least 10 characters of
   `A-Za-z0-9`). One press, one id, for the life of that press.
2. **Switch the button off from the press until Aired answers**, or 10 seconds pass.
3. **Give up waiting after 10 seconds.** Then say "Aired did not answer, so it may not have
   been done." and offer **Try again**.
4. What **Try again** sends, by what happened:

| What came back | Was it done? | Try again sends |
|---|---|---|
| 200 | Yes (or, with `duplicate`, it had been already) | nothing: show "Aired answered: …" |
| 202 (an assistant; or a phone asking the studio) | Not yet: waiting for a person | nothing |
| 400, 403, 404, 409, 410, 422, 429 | No; Aired's sentence says why | only on a new press, with a **new id** |
| 503 | No, and it never will be | a **new id** |
| 500 | Unknown | nothing by itself: show Aired's sentence; the person looks at the status and presses again if needed (a **new id**) |
| No answer in 10 s, or the connection failed | Unknown | the **same id** (Aired answers the first result if it had been done) |
| 401 | No | nothing: Signed out (section 8) |

5. **Never send again by itself.** No automatic retry of a command, ever; and nothing is
   kept to be sent when the connection returns. (Reading routes may be retried freely.)
6. **After a skip is accepted**, keep Skip off until the status shows a different item on
   air, or 2 seconds pass: two fast taps skip one item.
7. **Two screens at the same moment** both name the same item: the first is carried out, the
   second gets Aired's "no longer the item on air" sentence. Nothing else is needed.
8. A **hold-to-confirm** counts only one pointer held inside the button for the whole time;
   sliding off cancels; a key held down does not count.

The same ids and rules apply to `PUT …/log`, to Project 6's commands, and to the relay,
which must pass `request_id` through untouched and never send a command again by itself
(section 19).

---

## 11. Alarms

An alarm is something wrong now, said in plain words for station staff. `GET …/alarms`
(BUILT) answers `{"alarms": [...]}`, the active ones (`alarms.active`); the status and every
live status message carry the same list. With `?history=1` the answer is
`{"history": [...]}`: the last 500 lines of the alarm history, oldest first, each a raise or
a clear (`alarms.history`).

### 11.1 One alarm

| Field | Type | Label | Meaning |
|---|---|---|---|
| `key` | text | BUILT | A stable identifier: a stem (`silence`), or a stem, a colon and a suffix (`output-down:main`, `file-missing:p0415`). The words may change between versions; the key does not. |
| `severity` | `critical`, `warning` or `info` | BUILT | Screens say **URGENT** for `critical` and **WARNING** for `warning`. `info` is shown in the list without a band. An unknown word is shown as WARNING. |
| `text` | text | BUILT | One line for staff. Once Plan 4 lands it is the three parts joined with spaces. |
| `raised` | time, UTC | BUILT | Since when. |
| `count` | whole number | BUILT | How many times it happened while active. |
| `happened` | text or null | PLAN 4 (0.2, E1) | What happened: one sentence naming the thing. |
| `doing` | text or null | PLAN 4 | What Aired is doing about it right now. |
| `todo` | text or null | PLAN 4 | What the person should do: one instruction anyone can follow, or the sentence "You do not need to do anything." (which may be followed by a second sentence beginning "If"). All three are null for an alarm raised the old way. |
| `needs_person` | true/false | NEW (R1) | True when a person must act for this to be put right. Decided per alarm by Aired, not worked out from the words ("Nothing yet. If this is still here in two minutes…" is `false`). |
| `seen` | `{"by", "at"}` or null | NEW (R1) | Someone marked it seen. Clears nothing. |

Examples of the three parts, with the six texts Plan 4 pins (one of them amended, below):
`alarm.on-fallback`, `alarm.output-down-main`, `alarm.no-log`, `alarm.file-missing-p0415`,
`alarm.disk-low`, `alarm.silence`; in a list, `alarms.active.three-parts`. As written today:
`alarm.as-built.silence`, `alarm.as-built.on-fallback`, `alarm.as-built.engine-down`,
`alarm.as-built.no-log`. Project 6's, with the same fields: `alarm.live-dropped`,
`alarm.live-request`, `alarm.pairing-waiting`, `alarm.stream-down`.

**No alarm sentence names a button.** An alarm is read on the built-in page, in the app, on
the command line and by an assistant, and a button that only one of them has ("press Copy
a report") is wrong on the others. So `todo` says the action in words that are true
everywhere: "send a report from Aired", "put this phone on air", "allow this phone", "load
today's log again". It may name a folder, a device, a file or a setting, which are the
same on every screen. Every screen must therefore offer the actions alarms speak of,
under whatever name it likes: a way to send or copy a report, to load the log again, to
put a source on air, to allow or refuse a phone. (Controller's ruling, 2026-12-11. It
changes one of Plan 4's six pinned texts: `on-fallback`'s `todo` is now "Nothing yet. If
this is still here in two minutes, send a report from Aired to whoever looks after it."
The line of Plan 4 to amend is in `docs/api/README.md`, "Amendments".)

**The three-sentence card.** Every screen shows an alarm as:

```
URGENT    since 3:12 pm (2 min)
WHAT HAPPENED        <happened>
WHAT AIRED IS DOING  <doing>
WHAT YOU SHOULD DO   <todo>
```

The sentences are Aired's; a screen never rewrites them, so the app, the built-in page, the
command line and an assistant all say the same thing.

**When the parts are missing** (`happened` null or absent: an Aired without Plan 4, or an
alarm not converted yet), and for a key the app has never heard of without parts
(`alarm.unknown-key`): show `text` under WHAT HAPPENED, leave WHAT AIRED IS DOING out, and
under WHAT YOU SHOULD DO show "Nothing you need to do unless it stays. If it does, call
<contact>." (the contact of 11.4, or "whoever looks after your station's computer").

**When `needs_person` is missing:** take it as true when `todo` is present and does not
begin with "You do not need to do anything."; as false otherwise.

**One summary sentence, everywhere.** The top line of the app's Simple mode **is** the
status's `summary.text`, in `summary.colour` (6.3): the sentence the built-in page, the
command line and an assistant give. The app adds no sentence of its own ("EVERYTHING IS
FINE" and the like, from the app design, are not used). Under it, when any active alarm
has `needs_person`, Simple mode shows that alarm's `todo` (the worst such alarm first):
that is the alarm's own sentence, not a second summary.

When `summary` is missing (an Aired without Plan 4's Task E2), the app makes the same
sentence by Plan 4's rule: the headline of 6.2 is ON AIR or LIVE and there is no active
alarm → green, "ON AIR — everything is normal"; ON AIR or LIVE with *n* active alarms →
amber, "ON AIR — 1 thing needs attention" / "ON AIR — *n* things need attention"; any other
headline → red, "OFF AIR — " and the line under the headline; not live (section 8) → grey,
"Not connected to Aired — showing the last thing known".

**Alarms clear themselves.** No route dismisses an alarm. An Aired that restarts clears every
alarm its predecessor left and raises again whatever is still wrong.

### 11.2 The keys

`alarms.catalogue` lists every key stem: the 34 that exist today with their severities
(the table in `docs/engine/station.md`), the four Plan 4 adds (`fallback-not-ready`,
`device-renamed:<name>`, `supervisor-slow`, `keys-readable-by-others`), and Project 6's
(under `live`: `live-…`, `pairing-waiting`, `recording-failed`, `stream-…`, `closure-down`;
their sentences are in `docs/live/control-api-live.md`, section 9). This contract adds no
key of its own. The list grows; a client must not need to know a key to show its alarm.

`recording-failed:<name>` (LIVE: a feed did not record) is a different key from
`record-failed:<process>` (BUILT: the supervisor could not write a process's child record).
Project 6's design called both `record-failed`; the recording's key was given its own stem.

### 11.3 Seen (NEW, R1)

`POST …/alarms/seen` with `{"key": "<the alarm's key>", "who": "<optional>"}` marks an active
alarm as seen (`alarms.seen`): every screen then shows "Seen by Sam (Studio tablet), 3:14 pm"
on that alarm. 404 `no_such_alarm` when it has cleared (`alarms.seen.404`). It is kept in
memory with the alarm and is gone when the alarm clears. Not written to the audit.

### 11.4 Who to call (NEW, R1)

`GET …/contact` answers `{"name": text or null, "phone": text or null}` (`contact.get`);
`PUT …/contact` with the same two fields changes it (`contact.put`; each at most 80
characters). Aired's own alarm sentences may name the contact; the app uses it for the line
in 11.1 and the **Call** button.

---

## 12. The assistant: the switch and requests waiting for a person

Everything in 12.1 to 12.3 is **PLAN 4 (Track A)**, with Plan 4's names. An app shows it and
lets a person answer.

### 12.1 The switch

`GET …/access` answers `{"assistant_on_air": true/false, "confirm_seconds": 45,
"waiting": [Waiting]}` (`access.get`). `PUT …/access` with
`{"assistant_on_air": true/false, "who", "reason"}` changes the switch (`access.put`); a
person only (`access.put.403-assistant`); audited as command `set_access`. The switch is off
unless someone turned it on, and survives a restart.

### 12.2 A request

When the assistant's key sends an on-air command and the switch is on, the answer is **202**
`{"waiting_id", "expires_at", "say"}` (`commands.assistant.202-waiting`): nothing has
happened on air. The request appears at once in the status (and so in every live status
message) under `waiting`, as a `Waiting`:

| Field | Meaning |
|---|---|
| `id` | The request's id (the `waiting_id` above). |
| `command` | `skip`, `play_now` or `resume`; with Project 6 also `live_on`, `live_off`, `start_break`, `live_level`. A client shows `sentence` and needs no rule per command. |
| `item_id`, `log_date` | The item it means (null for `resume` and for the live commands, whose `sentence` names the source). |
| `sentence` | Ready to show: `Skip "Blue Sky Morning" by The Harbour Lights, which is on air now`. |
| `reason` | The assistant's reason. |
| `asked_by` | Who asked (the name of the assistant or of its app). |
| `asked_at`, `expires_at` | When it was asked and when it lapses (UTC). |

- It waits `confirm_seconds` (**45**) and then is gone. A screen counts down to `expires_at`
  using the stopwatch rule of 8.1 from the moment the message arrived; it never assumes 45.
- At most 3 wait per station, and 6 may be asked in 10 minutes; beyond that the assistant is
  answered 429 (`commands.assistant.429-too-many-waiting`).
- The assistant's other refusals: `commands.assistant.403-never-stop`,
  `commands.assistant.403-on-air-off`, `commands.assistant.400-name-the-item`.

### 12.3 Answering

`POST …/waiting/<id>` with `{"decision": "allow" or "decline", "who": "<the person>"}`; right
`air`; never the assistant's key (`waiting.post.403-assistant`). `GET …/waiting/<id>` reads
it. Both answer:

| Field | Meaning |
|---|---|
| `state` | `waiting`, `allowed`, `declined`, `unanswered` (nobody answered in time) or `withdrawn` (allowed, but the item had ended: nothing was done). |
| `by` | The person who answered, or null. |
| `result` | When allowed: the command's own answer (the fields of 9.1). When withdrawn: Aired's own refusal (`{"error": …}`). Else null. |

`waiting.get.waiting`, `waiting.post.allow`, `waiting.post.decline`,
`waiting.get.unanswered`, `waiting.get.withdrawn`.

- **The first answer wins.** A second answer changes nothing and is told what the first was
  (`waiting.post.second-answer`); the other screens then show "Sam allowed it" or "Sam said
  no" from `state` and `by`.
- A request is readable for 10 minutes after it ends, then 404; an Aired that restarts
  forgets every waiting request (`waiting.get.404-gone`): "that request is gone; nothing was
  done".
- While the display is not live, **Allow** is off (8.4). **No** is always on.
- On Allow the command is carried out as the assistant's, with `confirmed_by` the person; the
  audit has `asked`, then `done`, `declined`, `unanswered` or `withdrawn`
  (`audit.get.plan4`).

### 12.4 The conversation (NEW, P7; an outline for the mock, to be fixed by the assistant team)

- `GET …/assistant` → `{"connected": true/false, "name": text or null, "since": time or null}`
  (`assistant.get`). The on-air switch is **not** here; it is `…/access`.
- `POST …/assistant/messages` with `{"text", "about": {"alarm_key": key or null}, "who",
  "request_id"}` → 202 `{"message_id"}` (`assistant.messages.post`). 409 `not_connected` when
  no assistant is connected.
- `GET …/assistant/messages?after=<message id>` → `{"messages": [...], "more": true/false}`
  (`assistant.messages.get`), oldest first, at most 50. Each message: `id`, `from` (`person`
  or `assistant`), `who`, `time`, `text` (plain text; never shown as HTML or turned into
  controls), `looked_at` (what the assistant read: `what` is `status`, `alarms`, `log`,
  `aired`, `library` or `audit`, with `date`, `from`, `to` and a ready `label`), `did` (what
  it changed: `command`, `detail`, and `version` for a log).

---

## 13. The log

### 13.1 Reading it (BUILT)

`GET …/log?date=YYYY-MM-DD` answers the log of that date **in force now**: the newest
published version the engines can read (`log.get`). 404 when no log of that date is in force
(`log.get.404`); 400 for a missing or badly written date (`log.get.400`).

| Field | Meaning |
|---|---|
| `date`, `version` | Which day, and which version of it. Versions count 1, 2, 3 … and are never rewritten. |
| `from_block` | The block that version has been in force from. |
| `items[]` | Every item of the log, in log order (below). |
| `fill[]` | The fill Aired adds to reach a timed item: `item_id` (such as `w0458+fill1`), `planned_start`, `planned_end`. |

Each item:

| Field | Meaning |
|---|---|
| `item_id` | The item's id in the log. |
| `kind` | `song`, `voice_track`, `spot`, `imaging`, `liner`, `id`, `sweeper`, `bed`, `command`. (Never `live` or `record`: those are *side items*, not part of the running order, and are answered apart: 13.2.) |
| `title`, `artist` | Text or null. |
| `time` | The scheduled start the log wrote, with the station's offset. |
| `timing` | `hard` (a timed item: must start exactly at `time`), `soft`, or `none`. |
| `planned_start`, `planned_end` | Where the engines will really play it, or null when it is not placed (dropped; or the part of the log on air is still an older version's and does not hold it). |
| `outcome` | `as_scheduled`; `cut` (it will be cut short to stay on time); `stand_in` (its file is missing and a fill file plays in its place); null when not placed. |
| `dropped` | Null, or why it will not play: `droppable` (dropped to stay on time, as the log allows), `soft_overrun`, `hard_overrun` (no room before a timed item), `missing` (its file is not in the library and nothing stands in), `skipped` (someone skipped it). |

**How an hour lands** is read from these, never worked out by the app: an hour whose items
are all `as_scheduled` with no fill is "on time"; `dropped` or `cut` items mean "over: Aired
will drop/cut <title>"; `fill` entries mean "short: Aired will add fill".

**A row's state on screen** comes from three places: the item named by the status's `now`
when the headline is ON AIR → "ON AIR"; a row of what aired (section 14) for that `item_id` →
"played", "cut short", "skipped", "dropped" or "did not air"; else from `dropped` → "will be
dropped" (`droppable`, `soft_overrun`, `hard_overrun`), "file missing" (`missing`).

### 13.2 More for the editor (NEW, R1; capability `log_edit`)

`GET …/log` also answers (`log.get.v2`):

| Field | Meaning |
|---|---|
| each item: `audio`, `segue`, `droppable`, `hour`, `break_id`, `command` | The rest of the item exactly as the log file has it (`docs/engine/log-format.md`): the file's path under the audio folder; `cue` or `cut`; may it be dropped to stay on time; the log hour it belongs to; its break; a command item's text. Null where the log has none. |
| each item: `seconds` | How long the item's audio plays, in seconds, or null when its file is not in the library. |
| `side_items` | LIVE (capability `live`; an empty list when the log has none). The log's `live` and `record` items (a window in which a live source is on air; a recording of a feed), each exactly as the log file has it with `id` renamed `item_id`: `kind`, `time`, `until`, `source`, `mode`, `cover_spots`, `talent_may_start`, `name`, `title`, `hour`. They take no time in the running order and have no planned fields. Defined in `docs/live/log-kinds.md`. `log.get.side-items`. |
| `on_air` | Null, or the part of the log on air now: `from`, `to` (times) and `item_ids`. The editor locks these rows: "On air now. To change this hour use the board." `to` is when a change to the rows after it can first be heard. |
| `newest_version` | The newest published version of this date. When it is greater than `version`, a newer version is published and takes over later. |

**Making a log file from this answer.** A log file (the body of the routes below) is
`{"aired_log": 1, "station": "<id>", "date": "<date>", "items": [...]}`; each item is the
answer's item with `item_id` renamed `id`, and only the fields `id`, `kind`, `audio`, `time`,
`timing`, `segue`, `droppable`, `hour`, `break_id`, `title`, `artist`, `command`,
leaving out the ones that are null. A new item's `id` is made by the app: 1 to 64 of
`A-Za-z0-9_-`, unique in the day.

**Side items must be carried through.** After the running items the file holds every entry
of `side_items`, with `item_id` renamed `id` and every other field **exactly as it came**,
fields the app does not know included. An editor that does not show live windows still
copies them: leaving them out would publish a log with the remote broadcast removed. (On
an Aired without the capability `live` there is no `side_items` and nothing to copy.)

### 13.3 Checking a draft (NEW, R1)

`POST …/log/check?date=YYYY-MM-DD`, body: a whole log file (up to 2 MB). Nothing is published
and nothing changes. The answer is 200 whenever the check itself could be made:

| Field | Meaning |
|---|---|
| `ok` | True when Aired would publish this log. |
| `problems[]` | Why not: `item_id` (or null for the whole file) and `say`, a sentence to show beside the item. |
| `warnings[]` | The same shape, for things that do not stop publishing ("This day has no item that must start on time first. Its timing can drift."). |
| `plan` | When `ok`: `date`, `items[]` (`item_id`, `planned_start`, `planned_end`, `outcome`, `dropped`) and `fill[]`, planned as if this log were in force from now. Null when not `ok`. |

`log.check.ok`, `log.check.problems`. The app sends a check after each change to a draft (not
more than once a second) and shows only Aired's answer; it never works timing out itself.

### 13.4 Publishing (NEW, R1)

`PUT …/log?date=YYYY-MM-DD`, right `log`, body (up to 2 MB):

| Field | Meaning |
|---|---|
| `base_version` | The version the draft was made from (0 when the day had no log). |
| `reason` | Why (1 to 200 characters), as for a command. |
| `who`, `request_id`, `source` | As for a command; section 10 applies. |
| `log` | The whole day, as a log file. |

Aired writes the file `logs/<date>.json` and publishes it by the rules that exist. Answer
(`log.put`):

| Field | Meaning |
|---|---|
| `version` | The new version. |
| `from_block` | The block it is in force from. |
| `takes_over_at` | When it is first heard (station's offset): at once where it changes nothing that has played or is playing, otherwise when the part of the log on air ends. |
| `waits` | True when it does not take over at once. |
| `detail` | The sentence to show: "Published as version 4. It starts at 4:00:00 pm, when the part of the log on air ends." |
| `unchanged`, `duplicate` | As for commands. |

Refusals:

- 409 `newer_version` when a version newer than `base_version` exists, with `current`
  (`version`, `by`, `at`, `reason`): nothing is written (`log.put.409-newer-version`). The app
  keeps the draft and offers **See what changed** and **Apply my changes to the new
  version**.
- 422 `log_invalid` with `problems` as in the check: nothing is written
  (`log.put.422-would-not-play`).
- 400, 403, 413 as everywhere.
- **The assistant's key** (3.4): accepted with a reason when the change touches only hours
  that are not on air (`log.put.assistant`); 403 `on_air_part` when it changes, adds or
  removes any item of the part of the log on air, a side item whose window is open now
  included (`log.put.assistant.403-on-air`). Nothing is written when it is refused.

**Going back to a version** is publishing that version's log again as a new version, with
`base_version` the newest: history is never rewritten.

### 13.5 Versions (NEW, R1; capability `log_versions`)

`GET …/log/versions?date=YYYY-MM-DD` → `{"date", "versions": [...]}`, newest first
(`log.versions`): `version`, `in_force` (it is the one the engines play now), `takes_over_at`,
`published_at`, `by`, `principal` (`operator` or `assistant`, so a screen can say "The
assistant changed Fri 4 pm (version 5)"), `source` (`app`, `page`, `api`, `cli`, `mcp`, or
`folder` for a file dropped in the log folder), `reason` (`by`, `principal` and `reason`
are null for `folder`).

`GET …/log?date=YYYY-MM-DD&version=N` answers that version in the shape of 13.2; its planned
fields are null unless it is the version in force.

---

## 14. What aired, and the audit

**`GET …/aired?date=YYYY-MM-DD`** (BUILT) answers `{"date", "rows": [...]}`: the station's
record of what went to air for that log date, **oldest first** (`aired.get`). Without `date`:
the station's current log date, chosen by Aired. 404 when there is no record
(`aired.get.404`); 413 when the day's file is over 50 MB. The answer has no `Content-Length`;
it ends when the connection does.

A row (one per item, written a few seconds after the item ends, never changed):

| Field | Meaning |
|---|---|
| `item_id`, `log_date` | The item. |
| `kind`, `title`, `artist` | From the log. **Not present** on fill and stand-in rows. |
| `path` | The audio file. |
| `start`, `end`, `start_block`, `end_block` | The part of the item that was scheduled to sound (UTC). |
| `played_as` | `scheduled`, `fill`, or `stand_in` (with `for_item`: the missing item it replaced). |
| `ended` | `complete`, `cut`, `skipped`, `dropped`, `not_aired`. Screens say PLAYED IN FULL, CUT SHORT, SKIPPED, DROPPED, DID NOT AIR. LIVE: also `covered` (a live source was on air over it; `aired` is false; screens say COVERED BY LIVE, and it counts as not aired). An unknown word is shown as it is. |
| `on_air_ms` | How much of it the main output really took from an engine. |
| `aired` | True when some of it aired and no more than 500 ms (or a tenth of it, if less) is missing. **A row with `aired` false is marked DID NOT AIR whatever `ended` says.** |
| `faults` | Text notes: `fallback N ms`, `silence N ms`, `stopped`, `output down N ms`, `no record N ms`, `replayed N ms`, `dropped: <reason>`. LIVE: also `covered by live N ms`, `live over N ms`. |

A row may instead be a **gap**: `{"gap": true, "from_block", "to_block", "reason"}` (and
`"clock_moved_back": true` for one kind). A screen shows a gap as a gap, in words, never
hides it. A client skips any row that has neither `item_id` nor `gap`.

**LIVE: a live row.** With Project 6 the record also has a row for each time a live source
was on air: `"kind": "live"`, `source`, `title`, `grant`, `log_item`, `log_date`, `mode`,
`start`, `end`, `start_block`, `end_block`, `on_air_ms`, `ended` (`complete`, `operator`,
`talent`, `dropped`, `silent`, `window_closed`, `break`, `stopped`, `revoked`, `limit`,
`input_lost`, `missing`), `path`, `faults`, `by` (`aired.get.live`; defined in
`docs/live/control-api-live.md`, section 7). **A live row has no `item_id`**, so a client
built before Project 6 skips it by the rule above and is not broken; a client that knows
the capability `live` recognises it by `kind` and shows it ("LIVE: Sam at the stadium,
7:00 to 7:59 pm, ended by the talent").

**`GET …/audit`** (BUILT) answers `{"audit": [...]}`: the last 500 commands received, oldest
first (`audit.get`). Each line: `time`, `station`, `who`, `source`, `command` (null when the
body was not a command), `args`, `reason`, `request_id` (or null), `result`, and with it:
`done` or `duplicate` → `from_block`, `detail`; `refused` or `expired` → `error`.
**PLAN 4:** also `principal`, `confirmed_by`; results `asked`, `declined`, `unanswered`,
`withdrawn`, `taken`; a `code` on refusals (`audit.get.plan4`). The app joins the audit to a
what-aired row by time and item ("Skipped by Sam, reason: wrong song").

---

## 15. The library

**`GET …/library?q=&category=&limit=`** (PLAN 4, A3) searches the station's audio
(`library.search`):

- `q`: the words to look for, **in any language**. Stations play Spanish-language music and
  more, so a search must take "canción", "Beyoncé", "Мумий Тролль" or "周杰倫" as typed
  (`library.search.accented`). On the wire (the request line is ASCII only, 2.2) `q` is
  UTF-8 with every byte outside `A-Z a-z 0-9 - _` written as `%XX`, and words joined with
  `+` (or `%20`). `q` and `category` are the only two places in this API where anything is
  decoded. After decoding, `q` must be valid UTF-8 and 1 to 64 characters, each a letter or
  a digit of any script, `-`, `_`, `'` or a space; anything else (control characters, other
  punctuation, bytes that are not UTF-8) is 400 with a sentence (`library.search.400`).
- **Matching.** Every word must match the title, the artist or the path. Case is ignored
  in every script that has case. A plain Latin letter also matches the same letter with a
  mark, by a small fixed table (á à â ä ã å → a; é è ê ë → e; í ì î ï → i; ó ò ô ö õ → o;
  ú ù û ü → u; ñ → n; ç → c; and their capitals), so "cancion" finds "Canción" and "beyonce"
  finds "Beyoncé". A word typed *with* its mark matches only titles that have it.
- `category`: an exact folder name, decoded the same way ("M%C3%BAsica"). `limit`: 1 to
  50, default 20.

  This replaces Plan 4 Task A3's rule ("letters, digits, spaces written as `+`, `-`, `_`;
  the API decodes nothing else"), which could not search a title by its own letters
  (controller's ruling, 2026-12-11; the amendment to A3 is in `docs/api/README.md`).
  It needs no new crate: percent-decoding and the table are a few lines, and Rust's own
  `char::is_alphanumeric` and `to_lowercase` cover every script.
- Answer: `{"items": [...], "more": true/false}`. Each item: `path` (under the audio folder),
  `category`, `title`, `artist`, `seconds`, `usable`, `why_not` (Aired's reason when it
  cannot use the file).
- Over 2 seconds: 503 "the library is busy; try again" (`library.search.503`).

**NEW (R4; capability `library_audio`)**, each item also has (`library.search.v2`):

| Field | Meaning |
|---|---|
| `id` | An id for the file that can go in a path (`^[A-Za-z0-9_-]{1,96}$`), or null for a file Aired cannot use. It stays the same for as long as the file is in the library. |
| `intro_seconds` | The length of the intro before the vocal, or null. |
| `last_aired` | When it last aired on this station, or null. |

**`GET …/library/<id>/audio`** (NEW, R4; wired by R1) answers the audio of one file, for
listening **on the device, never on air** (`library.audio`). Not JSON: the audio bytes, with
its `Content-Type`. A `Range` header is honoured (206, `Accept-Ranges: bytes`) so a player can
jump around. With `?small=1`: a small compressed copy (Ogg Opus) for phones on slow links.
404 `no_such_file` (`library.audio.404`). The key goes in the header as everywhere: there is
no `token` query form here.

The app turns a search box into `q` itself: it keeps every letter and digit of any
language, `-`, `_` and `'` as typed, replaces each run of other characters with one space,
then writes the result as UTF-8 with `%XX` for every byte outside `A-Z a-z 0-9 - _` and `+`
for each space; if nothing is left it says "Type letters or numbers to search."

---

## 16. Setup and settings

### 16.1 What this Aired is (PLAN 4, 0.2)

`GET /api/v1/system`, either key: `{"version", "os", "setup_needed", "stations": [ids],
"data_dir", "run_mode"}` (`system.get`); `run_mode` is `background`, `signed-in` or
`by-hand`. With no station yet, `setup_needed` is true (`system.get.setup-needed`) and the
app opens first-run.

### 16.2 The setup routes (PLAN 4, D2)

All `POST`, all with a JSON body (folder names cannot go in a query), **the person's key
only, and only from the station PC itself**: from another computer the answer is 403
(`setup.403-not-this-pc`), and to the assistant's key 403 on every one. So first-run, sound
outputs and adding a station are done in the app **on the station PC**; on any other screen
the app says "Do this on the station PC."

| Route | Body | Answer | Example |
|---|---|---|---|
| `/api/v1/setup/folders` | `{"path": text or null}` | `{"path", "parent", "folders": [{"name", "path"}], "audio_files", "kind": "local", "network", "removable" or "unknown", "problems": [sentence]}` | `setup.folders`, `setup.folders.problem` |
| `/api/v1/setup/new-folder` | `{"parent", "name"}` | the new folder, or a sentence | `setup.new-folder` |
| `/api/v1/setup/devices` | `{}` | `{"devices": [{"backend", "host_api", "name", "channels", "usual", "used_by": [{"station", "output", "first_channel", "on_air"}]}], "problems": [sentence]}` | `setup.devices` |
| `/api/v1/setup/test-sound` | `{"backend", "host_api", "device", "first_channel"}` | `{"played": true}`, or `{"played": false, "why": sentence, "hint": "signed_in_only", "busy", "gone", "on_air" or null}` | `setup.test-sound.played`, `setup.test-sound.on-air` |
| `/api/v1/setup/check` | a draft | `{"problems": [{"where", "say"}]}` | `setup.check`, `setup.check.problems` |
| `/api/v1/setup/apply` | a draft | `{"restarting": true}`; Aired then starts itself again, leaving stations on air untouched | `setup.apply` |
| `/api/v1/setup/current` | `{}` | the settings in force, as a draft; a missing device carries `"missing": true` and `"suggest"` | `setup.current` |
| `/api/v1/setup/progress` | `{}` | per station: files seen, ready, refused; fallback ready | `setup.progress` |
| `/api/v1/setup/test-log` | `{"station"}` | makes today's and tomorrow's test log | `setup.test-log` |
| `/api/v1/setup/run-mode` | `{"mode": "background" or "signed-in", "user"}` | `{"changed": true}` or a sentence | `setup.run-mode` |

A **draft**: `{"stations": [{"name", "audio_dir", "logs_dir", "fallback": {"from": "audio" or
"folder", "folder"}, "outputs": [{"backend", "host_api", "device", "first_channel"}]}]}`.
Aired makes each station's id from its name.

Plan 4 fixes the routes, the bodies and the answers of the first five rows; the field names
inside `progress`, `test-log` and `new-folder` in the examples are this contract's reading
and belong to Plan 4's own contract page (`docs/engine/control-api-plan4.md`) to settle
(section 22, call 6). After `apply`, the app expects to lose its connection for a few
seconds; it shows "Aired is starting again. The station keeps playing." and reconnects
(section 8.3).

### 16.3 Settings from a screen (NEW, R1; capability `settings`)

For the handful of settings the app design lets a station manager change from a screen, which
Plan 4's draft does not carry:

`GET …/settings` → `{"settings": [...]}` (`settings.get`). Each: `key`; `value`; `kind`
(`text`, `whole_number`, `number`, `yes_no`, `choice` with `choices`: a list of `value`
and `label`; a kind the client does not know is shown and cannot be changed); `min`,
`max` where they apply; `label` and
`says` (Aired's words for it); `needs_restart` (it takes effect when Aired next starts);
`whole_pc` true for a setting that is the PC's, not the station's. Secrets are never listed.

`PUT …/settings` with `{"changes": {"<key>": value, …}, "who", "reason"}` → the list again,
plus `waits_for_restart` (the keys changed that wait) (`settings.put`). All of the changes
are made or none: 400 `invalid` with `key` (`settings.put.400`). Audited as command
`set_settings`.

The keys in this version: `name`, `silence_seconds`, `target_lufs`, `lookahead_blocks`,
`allow_lan`. On an Aired with the capability `live`, three more, each one of Project 6's
settings (`docs/live/control-api-live.md` 2.1) under a flat name:

| Key | Kind | Default | Project 6's setting | Says |
|---|---|---|---|---|
| `live_phones_grace_seconds` | `whole_number`, 0 to 15 | 5 | `phones.grace_seconds` | "If a phone remote's connection blips, Aired puts the talent back on air by itself when it returns within this many seconds. 0 means never: after any blip a person puts them back on air." |
| `live_phones_may_start_themselves` | `yes_no` | no | `phones.may_start_themselves` | "Paired phones may put themselves on air. When this is off, someone at the station puts each phone on air, unless the log or an operator has allowed that phone." |
| `live_default_until` | `choice`: `next_timed_item`, `max_open_hours` | `next_timed_item` | `default_until` | "When a live source is put on air by hand with no end time: it comes off at the next item that must start on time / it stays on until someone takes it off (4 hours at most)." |

The first and third defaults are provisional (`docs/api/owner-questions.md`, questions 1
and 2); each default is one value in one table of `control-api-live.md` 2.1.
A client shows whatever keys the list holds, by `kind`, with Aired's words. Settings that could take a station off the air (its sound
outputs, removing it) are not here: they are the setup routes, on the station PC.

---

## 17. Not built now: "the log waits for the talent" and hot buttons (carts)

**The log waits for the talent** (an item that does not start until a person presses Start) is not built now: it belongs to a later plan written jointly by Project 4 and Project 6, and until that plan exists the capability `live_assist` is never listed and nothing in this contract depends on it.

**Hot buttons (carts)** are not built now: they belong to the same later joint plan, and until it exists the capability `carts` is never listed and nothing in this contract depends on them.

(The same two sentences are in `docs/live/control-api-live.md`, section 11, and
`docs/live/app-interface.md`, section 6.)

What that means here: the status has no `assist` or `carts` field and the overview no
`mode`; log items have no `after` field; there are no `set_mode`, `set_after`,
`start_next`, `play_next`, `remove_coming`, `cart_play`, `cart_stop` or `carts_stop_all`
commands, no `…/carts` route, no `assist_auto_start_seconds` setting and no
`assist-auto-started` alarm; the app hides live assist and the cart wall; the mock plays
neither. Those names are **held for the joint plan** (nobody else may use them) and are
promised by nothing: that plan may keep or change them. A first draft of this contract
defined them all; they were taken out at the reconciliation (controller's ruling,
2026-12-11), and the app tracks that would have built on them (APP-R3, APP-A4) wait for
the joint plan.

---

## 18. Live sources, phone remotes and streams (Project 6): what the app uses

Project 6 defines all of this in its own pages; this section says which screen uses what
and is the matched pair of `docs/live/app-interface.md` (its sections 4, 5 and 6A). Where
a name appears in both, it is the same name with the same shape. Nothing below is still
open between the two projects.

| For | Read |
|---|---|
| Settings, files, commands, routes, status fields, what-aired rows, alarms | `docs/live/control-api-live.md` |
| The phone's remote core (`RemoteAudio`): calls, events, what each side must do | `docs/live/app-interface.md` |
| The phone-to-station link (for Project 6's own builders) | `docs/live/remote-link.md` |
| The `live` and `record` log items | `docs/live/log-kinds.md` |

### 18.1 On the control API (the studio's screens)

Capabilities `live` and `streams` (section 4). Routes: section 5. Commands: 9.4. Status:
6.5. What aired: section 14. The log's side items: 13.2. Settings a manager can change
from a screen: 16.3. Alarms: `alarms.catalogue` under `live`, each with `happened`,
`doing`, `todo`, `needs_person` like every other alarm.

| The screen shows or does | Uses | Right |
|---|---|---|
| The band "REMOTE ON AIR — Sam's phone" on every board; the headline LIVE | Status `live.sources[]` (an entry with `state` `on_air`; `name`, `type`, `since`, `until`, `quality`); headline row 4a of 6.2 (`status.live`) | `look` |
| "Connection trouble" on that band | The entry's `state` `stalled` | `look` |
| The overview's "remote on air" | `live_on_air` (6.6), made by Aired from `live.sources` | `look` |
| The list of live sources and phones, their levels, the open window, who is asking | `GET …/live` (`live.get`) | `look` |
| **End remote** (hold) | Command `live_off` with the entry's `source` as `live_source`. Always 200; stays on while the display is not live (8.4) | `air` |
| Put a waiting phone or a source on air; "after this song"; with an end time | Command `live_on` (`at`, `until`) | `air` |
| "Sam's phone asks to go on air" | The alarm `live-request:<source>` (`alarm.live-request`), `live.requests`, and `requests` in `GET …/live`; answered by `live_on` for that phone | `air` |
| "This phone may put itself on air until…" | Command `live_may_start` | `air` |
| Start the break early from the studio | Command `start_break` | `air` |
| Trim a source | Command `live_level` | `air` |
| "Add a phone": show the link and the QR code | `POST …/live/invites` (`live.invites.post`) | `admin` |
| The list of phones; allow one that is waiting; remove one | `GET …/live/devices`, `POST …/live/devices/<id>/allow`, `DELETE …/live/devices/<id>`; the alarm `pairing-waiting:<device>` | `look` to see, `admin` to change |
| "Paired phones may put themselves on air"; the grace after a blip; what "no end time" means | `…/settings` keys `live_phones_may_start_themselves`, `live_phones_grace_seconds`, `live_default_until` (16.3) | `admin` |
| When a drop took a remote off the air | The alarm `live-dropped:<source>` (`alarm.live-dropped`) and the entry's `last_event` | `look` |
| Streams: the list, each one's connection, set up, test | `GET …/streams`, `PUT`/`DELETE …/streams/<name>`, `POST …/streams/test`; status `streams` | `look` to see, `admin` to change |
| An assistant asking to put a source on air, take it off, or start a break | A `Waiting` (section 12) whose `command` is `live_on`, `live_off` or `start_break`; answered like any other | `air` |
| A live window in the log editor | `side_items` (13.2); carried through unchanged by an editor that does not show them | `log` |

**Three rules the studio's screens show.** Each is Project 6's behaviour; each has a
station setting; the first two defaults are provisional and are put to the owner.

1. **A remote that blips.** When a phone's audio stops, the log is heard within half a
   second. If the audio returns within the grace, the talent is back on air by itself;
   after the grace it is a drop and only a person puts them back. The grace is
   `phones.grace_seconds`, **default 5 s; 0 means never back on air by itself**.
2. **A timed item during a remote.** A remote started from the log ends at its log item's
   own `until`. A remote started by a button with no window ends at the next timed item
   unless the command says otherwise (`default_until`, **default `next_timed_item`**: the
   log stays in charge). Breaks interrupt a remote either way unless the window says
   `cover_spots`.
3. **Who may put a phone on air.** The log (a window with `talent_may_start`), or an
   operator (`live_may_start` for that phone), or the station setting "paired phones may
   put themselves on air" (`phones.may_start_themselves`, **default off**). Otherwise the
   talent's press is a request the studio sees for a minute (the station answers the
   phone's `live_on` with 202 and the code `asked_studio`:
   `commands.live-on.phone.202-asked`), and the phone shows "waiting for the studio".

### 18.2 On the phone (the remote screens)

The phone remote screens (app design, section 8.11) use **only** the remote core,
`RemoteAudio`, while a remote is running: no control-API token, no WebSocket of section 7.
A phone is paired as a remote by Project 6's invite (a link or a QR code), not by the
six-digit code of 3.5; the two pairings are separate. Every row below is provided by
`docs/live/app-interface.md`; none is still asked for.

| The screen shows or does | Uses |
|---|---|
| Pair a phone | `pair(invite_text, my_name)`; event `pairing`. The invite is the `aired://pair` link, opened on the phone or pasted into a box: **that is enough on its own**. The first app has no QR scanner (the usual scanner package is not approved); it can be added later without changing anything here |
| The list of stations this phone can do a remote for | `stations()` |
| "Get ready": connect, hear the station, open the microphone | `connect(station)`, `disconnect()`, `open_mic(options)`, `close_mic()`; event `connection` |
| The state the screens follow | event `connection` (`idle`, `connecting`, `direct`, `reconnecting`, `failed`; later `relayed`, `tcp`), event `air` (`listening`, `standby`, `counting_in`, `on_air`, `in_break`, `stalled`, `off_dropped`, `off`, with `why`, `countdown_ms`, `by_station`) and event `request`. The app design's own state names are not used; `RemoteAudio.state` is a convenience the screens may ignore |
| "Connection: GOOD (direct)" | event `quality`: `word` (`GOOD`, `FAIR`, `POOR`, worked out by the core: 3 or 4 bars, 2 bars, 0 or 1), `bars`, `loss_pct`, `round_trip_ms` |
| "Delay to the station: 0.2 s" | `quality.delay_to_air_ms` |
| Your microphone level, the station's level | event `levels`, ten times a second |
| Hear the station: on/off and volume | `set_return_on(bool)`, `set_return_volume(0..1)` |
| "Plug in headphones to hear the station while your microphone is on." | event `route` |
| **HOLD TO GO LIVE**, lit only when it will work | `request_air(when)`; event `may` (`request_air`, `why_not`) |
| "Go live **after this song**" (the app's default) or "now" | `request_air(1)` or `request_air(0)` |
| **"Asked the studio. Waiting…"** (new state on the "Get ready" screen) | event `request`: `asked` with `ms_left`, then an `air` event when the studio says yes, or `lapsed` ("Nobody at the studio answered. Ask again, or call the studio.") |
| 3-2-1 before going live | `air`: `counting_in` with `countdown_ms` |
| **MUTE**, at once, with no network | `set_mic_mute(bool)`. The screen says "Muting for more than 10 seconds puts the station back on its music"; when that happens: `air`: `off`, `why` `muted`, and a `notice` |
| **START BREAK**, showing what the break is first ("3 spots, 1:30") | `start_break(break_id)`; `may.start_break`; event `station`: `next_break` (`break_id`, `in_ms`, `items`, `length_ms`) |
| "BREAK: 1:12 left — you are back on in 1:12" | `air`: `in_break` with `countdown_ms` |
| "Next timed item: News in 12:40" and its two-minute warning | event `station`: `next_timed` (`title`, `in_ms`), `window_ends_in_ms`, `ends_at_next_timed`. **"The station takes over then" is shown only when `ends_at_next_timed` is true**; when it is false the screen counts down to `window_ends_in_ms` and says the news plays underneath |
| **HOLD: BACK TO THE STATION** | `leave_air()` |
| "CONNECTION TROUBLE. You may not be on air." | `air`: `stalled`, with `countdown_ms` the grace left. The screen adds "If the connection returns in the next *n* seconds you are back on air." (never shown when the station's grace is 0: there is then no `stalled`) |
| "CONNECTION LOST. You are NOT on air." | `air`: `off_dropped`; when `by_station` is false, "this phone cannot hear the station" |
| After a drop: "You're reconnected. Go live again?" (never by itself) | `air`: `standby`; `may`; the press may again be a request (`request`) |
| A phone call takes the microphone | event `interrupted`; the mute rule above |
| "Call the studio: 555-0142" | event `station`: `contact` (`name`, `phone`), the contact of 11.4, or null |
| Plain-words messages | event `notice` |
| Unpair | `forget(station)` |
| The lasting "You are live on WXYZ-FM" notification with Mute; running with the screen locked | **Built by the app** (tracks APP-A7 and APP-A9): a foreground service of the microphone type on Android, calling `set_mic_mute`. The core only needs the process kept alive |

Not shown, because it cannot happen: "Controls are not connected, but you are still on
air". A phone's commands ride its audio link, so the two are never lost separately.

**Numbers the screens assume** (wording changes if they differ, not layout): levels ten a
second on the phone, and up to 0.5 s old on the studio's meter of a remote; mute silent at
the station within about 0.3 s; the station back on its log 0.5 s after a phone's audio
stops, and the drop declared when the grace runs out.

---

## 19. Reserved for the cloud relay (Project 2)

Not designed yet. The app is built to treat the relay as "the same API, further away", and
expects:

1. **A device token** from a pairing code typed from aired.com (or a sign-in), with the list
   of station PCs and stations it may reach and the rights for each.
2. **The same routes and the same JSON** as this contract, under one HTTPS address per
   station PC, such as `https://<relay>/pc/<pc id>/api/v1/stations/<id>/status`. The relay
   adds nothing to and removes nothing from an answer.
3. **The same live status** over a secure WebSocket, asked for with `rate=1&short=1`.
4. **"Is the station PC connected?"**: a way to tell "this phone has no internet" from "the
   station PC is not connected to aired.com", and since when (section 8.5).
5. **A fleet summary**: one request answering the overview rows of 6.6 for every station the
   account can see, each with its age.
6. **Push messages** for urgent alarms and for an assistant's waiting requests. Opening one
   shows the same screen as in the app; nothing can be allowed from the notification itself.
7. **The same safety:** `request_id` and item names pass through untouched, and the relay
   never sends a command a second time by itself.

Budgets the app is designed around: a live status usually under 1 s old on arrival; a command
answered within 1 s usually and 2 s 95 times in 100; the app gives up on a command after 10 s.

---

## 20. The mock server's scenarios

The mock (track R2, `aired-mock`) is a pretend station on top of the real API server, so it
answers with the real limits, refusals and JSON. It must be able to play each `scenario` file,
by itself or from a button on its own page `/mock`. A scenario file has `mock_button` (the
words on that button, or null) and `steps`, each with:

| Field | Meaning |
|---|---|
| `at_ms` | Milliseconds from the start of the scenario. |
| `what` | What happens, in words. |
| `ws_message` | The live status message the mock is sending from this moment (it keeps sending it four times a second, moving `time`, `playhead_block` and `progress_ms` on, until the next step). |
| `ws_drop` | True: the mock ends the live connection without a close frame. |
| `refuse_connections_ms` | For this long the mock accepts no connection at all. |
| `ws_delay_ms`, `http_delay_ms` | From this step the mock holds every message, or every answer, back this long. A held-back status carries the `age_ms` it has when it leaves. |
| `http_example` | The example file whose answer the mock gives to the matching request at this step. |
| `app_must_show` | What the app shows once this step has happened: the connection mark, the band, the headline, which controls are on and off, and exact sentences. The app's tests check these. |

| Scenario | Button on `/mock` | Shows |
|---|---|---|
| `scenario.normal-day` | | Items following one another; a skip. |
| `scenario.silent` | **Make it go silent** | 20 s of silence, the switch to the fallback, the alarm in three sentences, the return. `scenario.silent.as-built`: the same alarm as Aired writes it today. |
| `scenario.engines-stopped` | **Stop the engines** | The fallback within a third of a second, `on-fallback` and `engine-down`, the engines back. `scenario.engines-stopped.as-built`: today's alarm texts. |
| `scenario.connection-dropped` | **Drop the connection** | LIVE → SLOW → NOT LIVE → Long gone; Stop still works; nothing is sent later by itself; controls return on their own. |
| `scenario.slow` | **Slow connection** | The SLOW mark, "buttons take about 2 seconds", a button off until its answer, NOT LIVE when statuses arrive over 3 s old. |
| `scenario.starting` | Start Aired afresh | "Aired is starting…" |
| `scenario.status-stale` | Freeze the status | Messages keep coming but grow old: "Aired is not sending live status". |
| `scenario.token-changed` | Change the token | 401: "This screen is no longer paired". |
| `scenario.stopped` | | Stop (hold) and Back to log. |
| `scenario.assistant-asks` | Make the assistant ask | A request unanswered for 45 s; a request allowed. |

The first slice needs the first five and only BUILT routes. The mock also serves `/app/`.
Scenarios for the log editor ("someone else published": `log.put.409-newer-version`), two
stations (`overview.get`) and a remote going live and dropping (with a fake `RemoteAudio`;
the studio's side from `status.live`, `alarm.live-dropped` and `alarm.live-request`) are
built from the examples named, by the tracks that need them. In every scenario
`app_must_show.top_line` is the summary sentence of 11.1.

---

## 21. Where the documents disagree, and what this contract does

"App" is the app design; "P4" is Plan 4; "P6" is Project 6's design; "code" is what
`aired-station` does today. The rule given to this track: Plan 4 wins for what Plan 4 builds;
Project 6 wins for what Project 6 builds; the code's real names win over any document.
"Settled (controller)" marks a ruling made at the reconciliation of 2026-12-11; the full
order of authority is in `docs/api/README.md`.

| # | Disagreement | Resolution here |
|---|---|---|
| 1 | **Who is asking.** App: every screen has its own token with five rights; one "first token". P4: two keys (`operator.key`, `assistant.key`), `principal` operator or assistant, no rights. | Both. P4's two keys stand exactly. Screen tokens (R1) are a third kind of key: always a person, with rights per station. The person's key is Station manager everywhere (the app design's "first token"). Section 3. |
| 2 | **The assistant's requests.** App: `approvals` in the status, `GET …/approvals`, `POST …/approvals/<id>` with Allow/Refuse, lapse after **60 s**. P4: `waiting` in the status, `GET/POST …/waiting/<id>` with `{"decision": "allow"/"decline"}`, **45 s**, `…/access`. | P4 wins on every name and number. No `approvals` anywhere. The app counts down to `expires_at`. Section 12. |
| 3 | **The word `waiting`.** App uses it for live assist ("waiting for a person to start the next item"); P4 for the assistant's requests. | `waiting` is P4's. Live assist is not built now (item 13), so there is no second use. Section 6.4. |
| 4 | **Alarm parts.** App: `what`, `doing`, `action`, `needs_person`. P4: `happened`, `doing`, `todo` (type `AlarmText`), nothing like `needs_person`. | P4's three names. `needs_person` is kept as a NEW field for R1, because Simple mode shows the `todo` of an alarm that needs a person, push messages are sent only for those, and it cannot be worked out safely from the words. Project 6's alarms carry it too. Section 11. |
| 5 | **Alarm sentences name the status page's buttons.** P4's pinned texts say "press Copy a report"; its refusals say "press Stop on the Aired page", "turn that on from the Aired page, under Assistant". The app has other names for those controls. | **Settled (controller): an alarm sentence never names a button that only one screen has**; it says the action in words true on the built-in page and in the app. One pinned text changes (`on-fallback`); Project 6's alarms were reworded the same way. Section 11.1. The refusal sentences of Task A1 are not alarms and stay Plan 4's; rewording them the same way is recommended in `docs/api/README.md`, "Amendments". |
| 6 | **Two one-line summaries.** P4 (E2): `summary` "ON AIR — everything is normal / N things need attention / OFF AIR — …". App (Simple mode): "EVERYTHING IS FINE / AIRED IS HANDLING A PROBLEM / THIS NEEDS YOU: …". | **Settled (controller): one sentence, Plan 4's.** The app's Simple mode shows `summary.text`; the app design's three sentences are not used. Sections 6.3 and 11.1. |
| 7 | **Library search.** App: `?q=&kind=&limit=&after=`, items with `id`, `kind`, `length`, `intro`, `last aired`. P4 (A3): `?q=&category=&limit=`, items `path`, `category`, `title`, `artist`, `seconds`, `usable`, `why_not`, and `more`; `q` ASCII only. | P4's route and fields. `id`, `intro_seconds`, `last_aired` are NEW additions (R4). There is no `after`: with `more` true the app says "More than 50 match. Add a word." **`q` takes letters of any language** (controller: stations play Spanish-language music); that amends Task A3. Section 15. |
| 8 | **Setup.** App: `GET /api/v1/setup`, `GET /api/v1/sound-outputs`, `POST /api/v1/sound-outputs/test`, `GET/PUT /api/v1/settings`, `POST /api/v1/stations`; usable from "a wide screen on the LAN". P4: ten `POST /api/v1/setup/…` routes and `GET /api/v1/system`, the person's key only, **from the station PC only**. | P4 wins. The app's five routes do not exist. First-run, sound outputs and adding a station are done on the station PC only. What P4's draft does not carry (engineer contact, silence time, loudness, look-ahead, allow screens on the network) goes through NEW routes `…/contact` and `…/settings`. Section 16. |
| 9 | **A remote that blips.** App: "when the link comes back the talent is NOT put on air again by itself". P6: no audio for 0.4 s → the log fades up (`stalled`); audio back within the grace → the talent is faded back on air by itself; after it, a drop needing a deliberate press. | **Settled (controller; the default is provisional): P6's rule, with the grace a station setting**, `phones.grace_seconds`, default 5 s, where **0 means never back on air by itself** (the app design's rule). The screen says, while `stalled`, how many seconds are left. Section 18.1, rule 1; owner question 1. |
| 10 | **A timed item and a remote.** App: "a fixed-time item always wins; the remote is told, not asked". P6: a covering remote is ended by its window's `until`, a drop, `live_off` or 4 hours; a timed item that is not a spot plays underneath, covered. | **Settled (controller; the default is provisional): both exist.** From the log: the log item's own `until`. By a button with no window: the station's `default_until`, which is `next_timed_item` unless changed, so the log stays in charge. The phone is told which (`ends_at_next_timed`). Section 18.1, rule 2; owner question 2. |
| 11 | **Remote commands and pairing.** App: control-API commands `remote_go_live`, `remote_start_break`, `remote_hand_back` naming a session; a `remote` right; pairing a phone by the same typed code as a screen; "go live after this song"; the talent holds a button and is live. P6: `live_on`, `live_off`, `start_break` naming a source; sent through the phone's own audio session; pairing by QR code or link plus a person's Allow; an operator puts a phone on air unless the log or an operator allows that phone. | **Settled (controller): P6's.** The three `remote_*` names do not exist; `remote` is reserved and unused. "After this song" was added by P6. Who may put a phone on air is P6's rule plus the station setting "paired phones may put themselves on air" (default off), and the phone shows "waiting for the studio". Section 18. |
| 12 | **Carts.** App: hot buttons play "through the live audio path" that Project 6 builds. P6: no mention of carts. | **Hot buttons (carts)** are not built now: they belong to the same later joint plan, and until it exists the capability `carts` is never listed and nothing in this contract depends on them. Section 17. |
| 13 | **Who designs "the log waits for the talent".** App: track R3, "needs its own plan". P6: "belongs with Project 4's live assist … the two designs should agree it once". | **The log waits for the talent** (an item that does not start until a person presses Start) is not built now: it belongs to a later plan written jointly by Project 4 and Project 6, and until that plan exists the capability `live_assist` is never listed and nothing in this contract depends on it. Section 17. |
| 14 | **`source` values.** Code: `page` or `api`, anything else 400. P4: `page`, `api`, `cli`, `mcp`, anything else becomes `api`. P6: adds `phone` and `closure`. App: needs `app`. | The list is `page`, `api`, `cli`, `mcp` (P4), `app` (R1), `phone`, `closure` (P6). R1 and Project 6's station track must each add their words to the accepted list, or P4's rule turns them into `api`. Section 3.7. |
| 15 | **`record-failed`.** Code: alarm `record-failed:<process>` (a child record could not be written). P6's design: `record-failed:<name>` for a failed recording of a feed. | **Settled: the recording's key is `recording-failed:<name>`** (the code's key keeps its meaning). Section 11.2; `docs/live/control-api-live.md` section 9. |
| 16 | **When a changed log is heard.** App: "a change takes over at the end of the stretch on air, never in the middle of it". Code and `log-format.md`: a new version that plays the same up to now takes over at once, so an edit further down the hour on air **is** heard this hour; only a change to what has played or is playing waits. | The contract follows the code: `PUT …/log` answers `takes_over_at` and `waits`, and the app shows Aired's sentence. The editor still locks the rows of `on_air` (the app design's choice), which is stricter than Aired and safe. |
| 17 | **Status addition names.** App: `mode`, `waiting`, `carts`, `remotes`, `approvals`, `log_version`. P6's first draft: both `live` and a second list `remotes`. | `live.sources` is the one place for live sources and remotes (controller: no built client reads `remotes`, so it is not sent); `waiting` (P4); `log_date` + `log_version`. No `mode`, `assist` or `carts` in this version (section 17). |
| 18 | **`GET …/assistant`.** App: "whether an assistant is connected, and whether on-air requests are switched on". P4: the switch is `…/access`. | `…/assistant` says only whether one is connected; the switch is P4's `…/access`. |
| 19 | **Stop asks twice / typed reasons.** The built-in page asks for a typed reason and confirms Stop twice; the app sends a fixed reason and uses a one-second hold. | No API difference: both send `reason`. Recorded so reviewers do not take the app for wrong. |
| 20 | **Two contract pages.** P4 Task 0.4 writes `docs/engine/control-api-plan4.md`; this is `docs/api/control-api-v2.md`. | This document copies P4's routes from the plan. When P4's page exists and differs from the plan, P4's page wins for P4's routes and this one is corrected. |
| 21 | **Who provides the lasting notification on a phone.** App: the audio package. P6: the app. | The app (18.2). |
| 22 | **An assistant publishing a log.** App: an assistant may publish changes to hours not on air. P4: its table gives the assistant `reload_log`; `PUT …/log` did not exist when it was written. | **Settled (controller), by the main design's three levels:** publishing a change to hours not on air is "changing what has not aired yet": allowed, with a reason, audited; never anything that stops or silences. Plan 4 does not forbid it; one row is added to its table. Sections 3.4 and 13.4. |
| 23 | **The alarm part names in Project 6's pages.** P6's first draft used the app design's `what`, `doing`, `action`. | Plan 4's `happened`, `doing`, `todo` everywhere, plus `needs_person`. |
| 24 | **A hard `live` item, and new fields on `Log` / `Item` / `Kind` / `TapRecord`.** P6's design: treat `live` "exactly like `command`", and let the log types gain the new kind and fields. Code: a hard `command` item is a real anchor, and those types are built field by field in crates no track may edit. | **The code-grounded version stands** (`docs/live/log-kinds.md`): side items are kept out of the running order in `LogFile { log, side }`; the API answers them as `side_items` (13.2). |
| 25 | **One identity key per station or per PC** (P6's design says both). | Per station (`docs/live/remote-link.md`, section 2). |
| 26 | **The word `source` in a live command.** P6's first draft: `{"command": "live_on", "source": "phone:…"}`. Code: every command body already has `source`, the audit label. | **The code's meaning stands.** A command names a live source in `live_source`. Section 9.4. |

---

## 22. Calls made writing this contract

Each is a decision the documents left open, with what it costs if it is wrong.

1. **Example files are envelopes** (`request`, `response`, `message`), not bare bodies. *If
   wrong:* tests on both sides change one line to read a different field.
2. **Not-built routes answer 501 `not_built`**, and 410 and 429 are used for dead codes and
   asking too often. *If wrong:* a client keys off the capability list anyway; only the mock
   and R1's stubs change.
3. **A screen with no right on a station gets 404 for it**, not 403, so a guest screen cannot
   learn which stations exist. *If wrong:* a confusing "no such station" for a manager who
   took a right away by mistake; change to 403.
4. **`summary` is `{"colour", "text"}`.** Plan 4 fixes the sentence and the three colours but
   not the JSON. *If wrong:* one model in the app and the example change; P4's own page
   decides.
5. **`todo` is the sentence "You do not need to do anything." when there is nothing to do**,
   and null only for alarms raised the old way. Plan 4 can be read either way. *If wrong:*
   the app's fallback rule for a missing `needs_person` mislabels some alarms as needing a
   person until R1 sends the field.
6. **Field names inside `setup/progress`, `setup/test-log`, `setup/new-folder` answers, and
   the codes `not_this_pc` and `invalid`, and the sentences of the 403s for the switch, for
   answering a request and for setup, are this contract's guesses.** Plan 4 gives those in
   words only, or not at all. *If wrong:* examples and two models change; no behaviour.
7. **Library search takes letters of any language**, percent-encoded, with a small fixed
   table so a plain letter finds its accented form (section 15). The first draft kept Plan
   4's ASCII-only rule; the controller ruled it out. *If wrong:* a station whose titles are
   in a script with other folding needs (Turkish dotless i, German ß) misses some matches
   until the table grows; nothing else changes.
8. **Audition audio takes the key in the header only**, never in the address. *If wrong:* the
   browser build must fetch a file before playing it instead of streaming it (slower start);
   the alternative puts keys in addresses, which get logged.
9. **What the assistant's key may do with what is new** (section 3.4): publishing a log is
   allowed for hours not on air, with a reason, and refused whole (403 `on_air_part`) when
   it touches the part on air; Project 6's on-air commands ask a person. *If wrong:* an
   assistant that wants to fix one item later in the hour on air must ask a person; loosening
   is one rule, tightening later would break a promise.
10. **Reload is the `log` right; marking an alarm seen and answering the assistant are `air`;
    the on-air switch and the contact are `admin`; Project 6's on-air commands are `air` and
    its phones and streams `admin` to change, `look` to see.** *If wrong:* a
    board operator cannot press Reload; a station manager changes that screen's rights.
11. **Pairing codes: six digits, 5 minutes, 5 wrong tries, 3 alive at once.** The app design
    gives the first two. *If wrong (too weak):* on a trusted LAN the exposure is 5 guesses in
    a million per code; lengthen the code without changing the route.
12. **`who` with a screen token is `<person> (<screen>)`**, built by Aired. *If wrong:* audit
    readers see a slightly different name; nothing else depends on it.
13. **`local_time`, `name`, `log_date`, `log_version` are added to the status** rather than
    fetched separately. *If wrong:* a few dozen bytes four times a second.
14. **The short live status is the full one with fields left out**, not a different shape.
    *If wrong:* it is larger than a purpose-made one (about 1 KB a second, still under the
    2 MB an hour the app design asks for).
15. **`PUT …/log` does not refuse a change to the hour on air**; it answers when the change
    will be heard, as a file dropped in the folder would. The app locks those rows itself.
    *If wrong:* a client bug could publish a change to the hour on air, which Aired handles
    by its existing rule (it waits, with the `log-edit-waits` alarm).
16. **Going back to a version is a normal publish** of the old log; there is no "revert"
    route. *If wrong:* nothing; one fewer route.
17. **Settings from a screen are a short fixed list** (`…/settings`), separate from Plan 4's
    setup draft. *If wrong:* two ways to change `name`; R1 can make `…/settings` write
    through Plan 4's `apply`.
18. **Marking an alarm seen is not audited** and is forgotten when the alarm clears. *If
    wrong:* no record of who saw what; add an audit line.
19. **Severity `info` is shown without a band; an unknown severity as WARNING.** *If wrong:*
    cosmetic.
20. **The overview is polled every 5 seconds**, not pushed. *If wrong:* the Stations screen
    is up to 5 s behind; it says how old each row is.
21. **Quality in words comes from the remote core** (`quality.word`; 3 or 4 bars GOOD, 2
    FAIR, 0 or 1 POOR). *If wrong:* a word on one screen.
22. **The app's fixed reasons and "Add a note" need no API**: a note is the app's own record.
    *If wrong:* notes are not in Aired's audit; a `note` command can be added later.
23. **`GET …/log` answers side items apart, as `side_items`**, and an editor must copy them
    into what it publishes (13.2). *If wrong:* an old editor publishes a day without its
    remote broadcast; the alternative, mixing them into `items`, would break every reader
    that expects planned times on each item.
24. **Settings of Project 6 that a manager changes from a screen get flat keys**
    (`live_phones_grace_seconds` and two more, 16.3) and a new setting kind `choice`. *If
    wrong:* three labels and one widget.
25. **Versions carry `principal`** so a screen can say "the assistant changed this". *If
    wrong:* one field.

---

## 23. Index of example files

All in `aired/api-examples/`, each `<name>.json`.

**Errors any route can give:** `error.400.bad-query`, `error.401.no-token`,
`error.403.not-allowed`, `error.404.no-such-route`, `error.404.no-such-station`,
`error.405.wrong-method`, `error.413.body-too-large`, `error.421.wrong-host`,
`error.501.not-built`, `error.503.busy`.

**Stations and status:** `stations.list`, `status.on-air`, `status.fallback`,
`status.stopped`, `status.silence-switched`, `status.nothing-reaching-output`,
`status.not-playing`, `status.no-item`, `status.503.not-ready`, `status.503.stale`,
`status.v2.everything`, `overview.get`.

**Live status:** `ws.status.on-air`, `ws.status.starting`, `ws.status.alarm-raised`,
`ws.status.stale`, `ws.status.short`, `ws.events.426-not-a-websocket`,
`ws.events.403-other-origin`, `ws.events.503-full`, `ws.events.400-unknown-query`.

**Commands:** `commands.skip`, `commands.skip.duplicate`, `commands.skip.unnamed`,
`commands.skip.409-not-on-air`, `commands.skip.404-nothing-to-skip`,
`commands.skip.400-half-named`, `commands.stop`, `commands.stop.409-already-stopped`,
`commands.resume`, `commands.resume.409-not-stopped`, `commands.play-now`,
`commands.play-now.404-already-started`, `commands.play-now.404-another-part`,
`commands.reload-log`, `commands.reload-log.unchanged`, `commands.reload-log.404-no-file`,
`commands.reload-log.422-cannot-play`, `commands.400-missing-reason`,
`commands.400-unknown-command`, `commands.400-unknown-field`,
`commands.409-nothing-playing`, `commands.503-not-taken`, `commands.500-failed-part-way`.

**Alarms:** `alarms.active`, `alarms.active.three-parts`, `alarms.history`, `alarms.seen`,
`alarms.seen.404`, `alarms.catalogue`, `alarm.on-fallback`, `alarm.output-down-main`,
`alarm.no-log`, `alarm.file-missing-p0415`, `alarm.disk-low`, `alarm.silence`,
`alarm.as-built.silence`, `alarm.as-built.on-fallback`, `alarm.as-built.engine-down`,
`alarm.as-built.no-log`, `alarm.unknown-key`, `contact.get`, `contact.put`.

**The assistant:** `access.get`, `access.put`, `access.put.403-assistant`,
`commands.assistant.202-waiting`, `commands.assistant.403-never-stop`,
`commands.assistant.403-on-air-off`, `commands.assistant.400-name-the-item`,
`commands.assistant.429-too-many-waiting`, `waiting.get.waiting`, `waiting.post.allow`,
`waiting.post.decline`, `waiting.post.second-answer`, `waiting.get.unanswered`,
`waiting.get.withdrawn`, `waiting.get.404-gone`, `waiting.post.403-assistant`,
`assistant.get`, `assistant.messages.post`, `assistant.messages.get`,
`log.put.assistant`, `log.put.assistant.403-on-air`.

**The log, what aired, the audit:** `log.get`, `log.get.404`, `log.get.400`, `log.get.v2`,
`log.get.side-items`, `log.check.ok`, `log.check.problems`, `log.put`,
`log.put.409-newer-version`, `log.put.422-would-not-play`, `log.versions`, `aired.get`,
`aired.get.404`, `aired.get.live`, `audit.get`, `audit.get.plan4`.

**The library:** `library.search`, `library.search.accented`, `library.search.v2`,
`library.search.400`, `library.search.503`, `library.audio`, `library.audio.404`.

**Who am I, pairing, screens:** `me.person-key`, `me.screen`, `me.assistant`,
`pairing.create`, `pairing.create.409-lan-off`, `pairing.claim`,
`pairing.claim.403-wrong-code`, `pairing.claim.410-dead`, `screens.list`, `screens.put`,
`screens.delete`.

**Setup and settings:** `system.get`, `system.get.setup-needed`, `setup.folders`,
`setup.folders.problem`, `setup.new-folder`, `setup.devices`, `setup.test-sound.played`,
`setup.test-sound.on-air`, `setup.check`, `setup.check.problems`, `setup.apply`,
`setup.current`, `setup.progress`, `setup.test-log`, `setup.run-mode`,
`setup.403-not-this-pc`, `settings.get`, `settings.put`, `settings.put.400`.

**Live sources, phone remotes and streams (Project 6):** `status.live`, `live.get`,
`live.invites.post`, `live.invites.409-phones-off`, `live.devices.list`,
`live.devices.allow`, `live.devices.allow.409-not-waiting`, `live.devices.delete`,
`commands.live-on`, `commands.live-on.after-item`, `commands.live-on.409-silent`,
`commands.live-on.phone.202-asked`, `commands.live-off`, `commands.live-off.not-on-air`,
`commands.live-level`, `commands.live-may-start`, `commands.start-break`,
`commands.start-break.409-not-next`, `commands.record-start`, `commands.record-stop`,
`commands.closure`, `streams.get`, `streams.put`, `streams.put.422`, `streams.delete`,
`streams.test.ok`, `streams.test.refused`, `alarm.live-dropped`, `alarm.live-request`,
`alarm.pairing-waiting`, `alarm.stream-down`.

**Scenarios for the mock:** `scenario.normal-day`, `scenario.silent`,
`scenario.silent.as-built`, `scenario.engines-stopped`, `scenario.engines-stopped.as-built`,
`scenario.connection-dropped`, `scenario.slow`, `scenario.starting`, `scenario.status-stale`,
`scenario.token-changed`, `scenario.stopped`, `scenario.assistant-asks`.
