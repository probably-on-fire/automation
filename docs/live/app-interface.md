# The remote core: what the phone app calls

Contract between Project 6 (live audio; design section 9) and Project 4 (the screens; its
design sections 8.11, 11.3 and 12). Written before any code. **Reconciled 2026-12-11** with
`docs/api/control-api-v2.md`: this page and that document's section 18 are a matched pair.
Section 6 lists every place the two designs disagreed and how each was settled; section 6A
answers, one by one, what the app's contract asked of Project 6.

Project 6 delivers one thing to the app: the **remote core**. It is the same Rust code the
station runs (`aired-remote`), built for Android first (iPhone later; owner, 2026-12-11),
with the phone's audio and networking inside it. The app never touches audio or sockets.

Phones on the station's own Wi-Fi/LAN only, for now: no relay server. What exists only for
the relay is marked **deferred, not built now**.

Lines starting **Call:** are decisions made here, each with its cost if wrong.

---

## 1. How it is packaged

- A native library, `libaired_remote` (crate `aired-remote-ffi`), with the plain C
  functions of section 2.
- A small Flutter package, `aired_remote`, around it: one Dart class **`RemoteAudio`**
  (the name Project 4's design uses) whose methods are those functions and whose `events`
  is a Dart stream. It contains the few lines of Kotlin (later Swift) that set the phone's
  audio session and report the audio route. No code generator; `dart:ffi` only.

**Call:** both: C functions underneath (design section 9), a Flutter package on top
(Project 4, 11.3). *Cost if wrong:* a thin Dart file to maintain.

There is **one** `RemoteAudio` per app process and it holds at most **one** session.

## 2. Calls

Every function returns at once; results arrive as events. A return of 0 means "taken";
a negative number is one of: −1 not initialised, −2 bad argument, −3 not in a state where
this makes sense (the event stream says what the state is), −4 buffer too small (the
positive size needed is returned by the calls that fill a buffer).

```c
int32_t aired_remote_init(const char *storage_dir);
void    aired_remote_shutdown(void);

int32_t aired_remote_pair(const char *invite_text, const char *my_name);
int32_t aired_remote_stations(char *out_json, uint32_t cap);
int32_t aired_remote_forget(const char *station_id);

int32_t aired_remote_connect(const char *station_id);
int32_t aired_remote_disconnect(void);

int32_t aired_remote_open_mic(const char *options_json);
int32_t aired_remote_close_mic(void);
int32_t aired_remote_set_mic_mute(int32_t muted);
int32_t aired_remote_set_mic_gain(float db);
int32_t aired_remote_set_return_on(int32_t on);
int32_t aired_remote_set_return_volume(float zero_to_one);

int32_t aired_remote_request_air(int32_t when);            /* 0 now, 1 after the item on air */
int32_t aired_remote_leave_air(void);
int32_t aired_remote_start_break(const char *break_id);    /* NULL: the next one */

int32_t aired_remote_next_event(char *out_json, uint32_t cap, int32_t wait_ms);
int32_t aired_remote_set_route(const char *route_json);    /* called by the package's own Kotlin/Swift */
```

| Call | Does |
|---|---|
| `init(storage_dir)` | Loads or makes the phone's identity key and its list of paired stations in the app's private folder. Once per process. Clears any "same session" memory (`remote-link.md`, 9.4): an app that was restarted never resumes on air |
| `pair(invite_text, my_name)` | `invite_text` is exactly what the QR code or the `aired://pair?…` link holds. `my_name` is 1 to 64 characters. Progress and the result come as `pairing` events |
| `stations()` | JSON: `[{"id":"wxyz-fm","name":"WXYZ-FM","paired":"…","last_connected":"…"}]` |
| `forget(station)` | Unpairs on the phone. (The station still lists the phone until someone removes it there.) |
| `connect(station)` | Starts a session: finds the station on the network, handshakes, listens. The microphone stays closed |
| `disconnect()` | Says goodbye and ends the session. If on air, the station goes back to its log at once |
| `open_mic(options)` | Starts sending the microphone: **standby**, heard by nobody on air. `options`: `{"stereo": false}`. Needs the microphone permission already granted |
| `close_mic()` | Stops sending it. If on air this is `leave_air` first |
| `set_mic_mute(bool)` | Takes effect in the phone at once, with no network. Muted for longer than the station's limit (10 s by default) while on air sends the station back to its log |
| `set_mic_gain(db)` | −20 to +20. A convenience; the station's operator has the real trim |
| `set_return_on(bool)`, `set_return_volume(0..1)` | The station in the talent's headphones |
| `request_air(when)` | Asks to go on air. The answer is an `air` event (`counting_in` then `on_air`) where this phone may put itself on air; otherwise a `request` event (`asked`: the studio is being shown the request; then `air: counting_in` if someone there says yes, or `request: lapsed` after a minute); or a `notice` saying why it cannot be asked at all ("'Sam's phone' is connected but silent.") |
| `leave_air()` | Comes off air at once. Always works |
| `start_break(break_id)` | Starts the next break early. Pass the `break_id` from the last `station` event so a late press cannot start a different break |
| `next_event(buf, cap, wait_ms)` | Blocks up to `wait_ms` for the next event; returns its length, 0 for none. The Dart package calls it on a helper isolate and turns it into a stream |

**Call:** events are **pulled** (a blocking call on a helper isolate), not pushed through a
native callback. *Cost if wrong:* one isolate; no dependence on newer `dart:ffi` callback
features.

## 3. Events

Each event is one JSON object with `"event"` and, where there is something to show,
`"text"`: plain words ready for the screen, written by Project 6 so the phone and the
station's page say the same thing. The app may show `text` as it is or use its own words
for the same state.

| Event | Fields |
|---|---|
| `pairing` | `state`: `connecting`, `waiting` ("Waiting for someone at WXYZ-FM to allow this phone."), `paired`, `refused`, `expired`, `failed` (with `text`: "That code has expired. Ask for a new one.") |
| `connection` | `state`: `idle`, `connecting`, `direct`, `reconnecting`, `failed`; `why`; `text`. Later also `relayed` and `tcp` (**deferred, not built now**: never sent by this build) |
| `air` | `state`: `listening`, `standby`, `counting_in`, `on_air`, `in_break`, `stalled`, `off_dropped`, `off`; `why` (a word: `talent`, `operator`, `window_closed`, `dropped`, `silent`, `muted`, `stopped`, `revoked`, `alert`, `limit`, `restarted`); `countdown_ms` (the count-in; the break's time left; while `stalled`, what is left of the grace in which the phone is put back on air by itself: 0 when the station's grace is 0); `by_station` (true when the station said so, false when the phone worked it out because it cannot hear the station); `text` |
| `request` | `state`: `asked` ("Asked the studio. Waiting for someone there to put you on air."), `lapsed` ("Nobody at the studio answered. Ask again, or call the studio."); `ms_left`; `text`. Sent when a `request_air` needs the studio (the station answered 202). It ends with `lapsed`, or with an `air` event when the studio puts the phone on air |
| `levels` | `mic_db`, `return_db` (peaks, dBFS), ten times a second. `mic_db` is measured before the mute |
| `quality` | `bars` 0–4, `word` (`GOOD`, `FAIR`, `POOR`), `loss_pct`, `round_trip_ms`, `step` 0–5, `bitrate_kbps`, `delay_to_air_ms`; once a second |
| `station` | the status digest of `remote-link.md` section 11, as it arrives (once a second): what the log is doing (`log_now`, `log_next`), the next break (`next_break`: `break_id`, `in_ms`, `items`, `length_ms`), the next timed item (`next_timed`: `title`, `in_ms`), when the window ends (`window_ends_in_ms`) and whether that is at the next timed item (`ends_at_next_timed`), the station's clock, `stopped`, `on_fallback`, and who to call (`contact`: `name`, `phone`, or null) |
| `route` | `headphones` (bool), `bluetooth_mic` (bool, with `text`: "A Bluetooth microphone sounds like a phone call. Use the phone's own microphone or a wired one."), `return_muted_no_headphones` (bool) |
| `may` | `request_air` (bool), `start_break` (bool), `why_not` (plain words when false). Sent on every change. **Buttons are enabled from this and from nothing else** |
| `interrupted` | `by`: `call`, `other_app`; `over` (bool). A phone call or another app took the microphone |
| `notice` | `level`: `info`, `warning`; `text` ("Muted for 10 seconds: the station went back to its music.") |

### 3.1 The one state Project 4's screens follow

Project 4's design names six states. The package exposes them as `RemoteAudio.state`,
computed from the events above:

| Project 4's state | When |
|---|---|
| `idle` | no session (`connection: idle`) |
| `connecting` | `connection: connecting` |
| `ready` | connected and `air` is `listening` or `standby` |
| `asking` (added at the reconciliation) | `ready`, and a `request` event said `asked` and has not lapsed: the screen shows "Asked the studio. Waiting…" |
| (on air: `on_air`, `in_break`) | connected and `air` is `counting_in`, `on_air`, `in_break`. Project 4's list has no word for these in the audio object; here they come from the same object |
| `reconnecting` | `connection: reconnecting`, or `air: stalled` |
| `lost` | `air: off_dropped`, or `connection: failed`; with the reason in plain words |
| `interrupted` | an `interrupted` event that is not over |

`RemoteAudio.state` is a convenience. Project 4's screens follow the `connection`, `air`
and `request` events themselves (`control-api-v2.md` 18.2) and may ignore it.

### 3.2 Thresholds for the quality word

GOOD: loss under 3 % and round trip under 300 ms. FAIR: loss under 8 %. POOR: anything
worse, or stalled. The core computes it (`quality.word`); the numbers are here so the
screens' help text can name them.

## 4. What Project 6 needs from the app

The core cannot do these; the app must.

1. **Call `init` once**, with a folder that is private to the app and survives restarts.
2. **Permissions, before `open_mic`:** the microphone; on Android 13 and later,
   notifications (for the lasting notification). On iPhone later: microphone and local
   network. The core reports "no permission" as a `notice`, it never asks.
3. **Keep the process alive with the screen off:** an Android **foreground service of the
   microphone type** started before `open_mic`, with the lasting notification ("You are
   live on WXYZ-FM", **Mute**), and a Wi-Fi lock so the phone does not let Wi-Fi sleep.
   (iPhone later: the background audio mode.) The service's Mute button calls
   `set_mic_mute`.
4. **The link, and a QR scanner if there is one.** The app must take the invite as the
   `aired://pair` link (opened on the phone) **or as text pasted into a box**, and pass
   the text, unchanged, to `pair`. That is enough on its own: no camera is needed. A QR
   scanner is optional and is not in the first app (the usual scanner package is a
   download the owner has not approved: `docs/api/owner-questions.md`). The station always
   offers both the link and the code.
5. **Headphones.** The package's own Kotlin tells the core the route. The app must show the
   `route` event: without headphones the return is muted while the microphone is open
   (there is no echo canceller), and the talent must be told why they cannot hear the
   station.
6. **Suggest Do Not Disturb** before going on air. A call that takes the microphone is
   quiet on air and, after 10 s, the station goes back to its log.
7. **Enable buttons from `may`** and show the count-in (`air: counting_in` with
   `countdown_ms`) before the talent speaks. When `request_air` is answered with a
   `request` event, show **"waiting for the studio"** until an `air` event or `lapsed`.
8. **Never open the microphone or a socket itself**, and never run two `RemoteAudio`s.
9. **Say what the station says.** When `air` says `off_dropped` or `off`, the screen must
   say "You are NOT on air" at once; when `by_station` is false it should add that the
   phone cannot hear the station.
10. **Pass `break_id`** from the latest `station` event to `start_break`.

## 5. What the app may rely on

1. **Nothing is ever put on air automatically after a drop.** After `off_dropped` the only
   way back is `request_air` (where `may.request_air` is true) or the studio. *Before* a
   drop there is the grace: while `air` is `stalled`, the station puts the talent back on
   air by itself if the audio returns within `countdown_ms`, and the screen must say so
   ("If the connection returns in the next few seconds you are back on air."). The grace
   is the station's setting, 5 s unless changed; at 0 there is no `stalled` state at all
   and a blip is a drop (`remote-link.md` 9.4).
2. **"Not on air" is true.** When the core reports `off_dropped` by itself (it could not
   hear the station for the grace), it has already stopped sending the microphone.
3. **Mute is instant and local.** No network is needed and none can undo it.
4. **`leave_air` and `disconnect` always work**, with the supervisor down too.
5. **Works with no internet and no account**: the phone and the station PC on the same
   network are enough.
6. **`air` events are reliable and in order.** `levels`, `quality` and `station` are
   "newest wins" and may skip.
7. **Timing:** levels ten times a second; a mute is silent at the station within about
   0.3 s; the station is on its log 0.5 s after a phone stops sending, and 5 s later the
   remote is dropped for good; a go-live `now` is on air 3 s (the count-in) plus about
   0.1 s after the station allows it.
8. **The return feed never contains the talent's own voice** and, on a normal connection,
   is heard at about the moment it airs.
9. **A fixed set of states and words** (section 3): new ones are only ever added, and an
   app must ignore an event or a field it does not know.
10. **The core survives the app's screens**: as long as the foreground service keeps the
    process, a session carries on when the app is in the background or the phone is locked.
11. **Pairing is per station and stays on the phone**; reinstalling the app means pairing
    again.

## 6. Where the two designs disagreed, and how each was settled

"P4" is `2026-12-11-aired-screens-and-phone-app-design.md`; "P6" is the live design and
these contract pages. Settled 2026-12-11 by the controller's rulings; the two marked
**provisional** have a default that is one setting and are put to the owner in
`docs/api/owner-questions.md`. `docs/api/control-api-v2.md` says the same thing about each
(its sections 18 and 21).

| # | Subject | P4 said | P6 said | Settled |
|---|---|---|---|---|
| 1 | **"The log waits for the talent"** (live assist) | 8.2 and 12 F: an engine feature with its own plan; auto-start after 10 s | 7.3 and 21: not in Project 6; to be designed once, jointly | **The log waits for the talent** (an item that does not start until a person presses Start) is not built now: it belongs to a later plan written jointly by Project 4 and Project 6, and until that plan exists the capability `live_assist` is never listed and nothing in this contract depends on it. |
| 2 | **Hot buttons (carts)** | 8.2 and 12 G: carts play "through the live audio path" | not mentioned | **Hot buttons (carts)** are not built now: they belong to the same later joint plan, and until it exists the capability `carts` is never listed and nothing in this contract depends on them. |
| 3 | **How a remote session is opened** | 11.3: a control-API call with the `remote` right | pairing by a QR invite or link to the station's own key; no API token, no account | **P6.** Invite by QR or link (the link or pasted text is enough on its own). The `remote` right is reserved and unused. A phone's remote pairing and a screen's pairing are separate lists |
| 4 | **How the phone sends commands** | control-API commands `remote_go_live`, `remote_start_break`, `remote_hand_back` | over the audio link's own control channel, becoming `live_on` / `live_off` / `start_break` at the station | **P6.** The three `remote_*` names do not exist anywhere. `request_air` → `live_on`; `leave_air` → `live_off`; `start_break` with `break_id` |
| 5 | **"Go live after this song"** | 8.11: the default choice on the phone | no such thing | **Added:** `request_air(when = 1)` and `live_on` `at: "after_item"` |
| 6 | **Who may put a phone on air** | the talent holds a button and is live | an operator, unless the log window or an operator says this phone may start itself | **P6's rule, plus one setting:** the station's `phones.may_start_themselves` ("paired phones may put themselves on air"), off by default. Where the talent may not start, the press is a request the studio sees, and the phone's screen shows **"waiting for the studio"** (event `request`) |
| 7 | **A fixed-time item during a remote** | 8.11: "a fixed-time item always wins" | a live window ends at its own `until`; a timed item plays underneath a cover | **Both exist; provisional default.** A remote started from the log uses the log item's own `until`. A remote started by a button with no window uses the station's `default_until`, which is `next_timed_item` unless changed: the log stays in charge. The digest's `ends_at_next_timed` tells the phone which it is |
| 8 | **A phone call arriving** | "treated as a drop" | the microphone is muted by the system; after 10 s the station goes back to its log | **P6.** The `interrupted` event lets the screen say what P4 wants |
| 9 | **Mute for a long time** | not mentioned | 10 s of mute on air puts the station back on its log and ends the remote | **P6.** The Mute screen says "Muting for more than 10 seconds puts the station back on its music" |
| 10 | **"Controls lost but audio still up"** | 8.11 (c): a separate state | cannot happen: commands and audio share one session | **P6.** The app drops that state |
| 11 | **States of a remote in the status** | `remotes`: `ready`, `on_air`, `in_break`, `lost` | `live.sources` with six states | **One place: `live.sources`.** `remotes` is not sent (`control-api-live.md` section 6) |
| 12 | **The shape of the audio object** | a Flutter package `RemoteAudio` with six states | C functions; separate `connection` and `air` events | a package wrapping the functions; the screens follow the events; `RemoteAudio.state` is a convenience (3.1) |
| 13 | **Who owns the lasting notification and background running** | the audio package | the app | the **app** |
| 14 | **Quality in words** | GOOD / FAIR / POOR | 0–4 bars | both: `quality.word` and `quality.bars`; thresholds in 3.2 |
| 15 | **After a drop** | "Go live again?" with the hold button, never by itself | standby; On Air works only where the rules allow | agree, with #6: the button may be a request |
| 16 | **END REMOTE from the studio** | an operator with the `air` right | `live_off` | `live_off` needs the `air` right (`control-api-live.md` 4.9) |
| 17 | **Alarm parts** | `what`, `doing`, `action`, `needs_person` | one text | **Plan 4's names:** `happened`, `doing`, `todo`, plus `needs_person`. No sentence names a button |
| 18 | **Reaching the station from elsewhere** | 11.2: through the relay | owner, 2026-12-11: no relay yet | LAN only |
| 19 | **"A person presses Allow"** for a new phone | pairing of screens needs the `admin` right | a person at the station; no assistant may approve | the `admin` right; never the assistant's key (`control-api-live.md` 5.1) |
| 20 | **Budgets** | level figures under 0.3 s old; mute silent within 0.3 s; station on its log within 2 s of a drop | levels 10 a second on the phone, 4 a second in the station's status; mute about 0.3 s; log back in 0.5 s | P6's numbers. The studio's meter of a remote is up to 0.5 s old |
| 21 | **A remote that blips** (from the app's contract) | "when the link comes back the talent is NOT put on air again by itself" | back on air by itself if audio returns within the grace; a person only after it | **P6's rule; provisional default.** The grace is the station's `phones.grace_seconds`, default 5 s; **0 means never back on air by itself**, which is P4's rule |

## 6A. What the app asked for, answered

`docs/api/control-api-v2.md` section 18.2 lists what the phone remote screens and the
studio screens need. This is the other half of that list: every row is answered, and
nothing is left open.

| The app asked for | Answer |
|---|---|
| The invite as a link or pasted text, enough on its own without a QR scanner | **Yes.** `pair(invite_text, …)` takes the text however it arrived; `POST …/live/invites` always answers `link` (section 4, item 4) |
| "Go live after this song" | **Yes.** `request_air(1)` |
| Which bars mean GOOD, FAIR, POOR | `quality.word` is computed by the core; 3–4 bars GOOD, 2 FAIR, 0–1 POOR (3.2; `remote-link.md` section 11) |
| The next break's `break_id`, number of items and length | **Yes.** `station.next_break` (`break_id`, `in_ms`, `items`, `length_ms`) |
| The next timed item's title and the time until it | **Yes.** `station.next_timed` (`title`, `in_ms`), and `ends_at_next_timed` says whether the station takes the air then |
| A ruling on a timed item during a remote | Row 7 above |
| What the screen says while the connection is `stalled` | `air.countdown_ms` is what is left of the grace; row 21 above |
| An event when 10 s of mute sends the station back to its log | **Yes.** `air: off`, `why: muted`, and a `notice` |
| The station's contact ("Call the studio") | **Yes.** `station.contact` (`name`, `phone`) or null |
| A "waiting for the studio" state | **Yes.** Event `request` (`asked`, `lapsed`); `RemoteAudio.state` `asking` |
| Who builds the lasting notification and background running | The app (section 4, item 3) |
| The named fields of the status `live` summary | `live.sources[]`: `source`, `name`, `type`, `state`, `mode`, `title`, `since`, `until`, `peak_db`, `path`, `quality`, `last_event` (`control-api-live.md` section 6) |
| The overview's "remote on air" | `live_on_air` is true when any entry of `live.sources` has `state` `on_air` (built by Project 4's track APP-R1 from that field) |
| Which right each `…/live/…` route and each live command asks | `control-api-live.md` 4.9 and 5.1 |
| Rows for `live_on`, `live_off`, `start_break` in Plan 4's access table | `control-api-live.md` 4.9: they ask a person, exactly like `skip` |
| Mute silent at the station within 0.3 s | **About 0.3 s** (section 5, item 7): instant on the phone; at the station after the jitter buffer, which is at most 0.25 s in the default delay mode |
| The station back on its log after a drop | 0.5 s after the phone's audio stops (the stall); the drop itself is declared when the grace runs out |
| Hot buttons through the live audio path; "the log waits for the talent" | Not built now; rows 1 and 2 above |

## 7. The bare test app

Until Project 4's app exists, track F ships a one-screen throwaway Android app (pair,
connect, level meter, On Air, Mute, Start break) built on exactly this interface, so the
audio can be proven on a real phone. It is not the product and shares no code with
Project 4's app beyond the `aired_remote` package.
