# The remote core: what the phone app calls

Contract between Project 6 (live audio; design section 9) and Project 4 (the screens; its
design sections 8.11, 11.3 and 12). Written before any code, for the controller to
reconcile the two designs. **Section 6 lists every place they disagree.**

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
| `request_air(when)` | Asks to go on air. The answer is an `air` event: `counting_in` then `on_air`, or a `notice` saying why not ("Ask the studio to put you on air.") |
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
| `pairing` | `state`: `connecting`, `waiting` ("Waiting for someone at WXYZ-FM to press Allow."), `paired`, `refused`, `expired`, `failed` (with `text`: "That code has expired. Ask for a new one.") |
| `connection` | `state`: `idle`, `connecting`, `direct`, `reconnecting`, `failed`; `why`; `text`. Later also `relayed` and `tcp` (**deferred, not built now**: never sent by this build) |
| `air` | `state`: `listening`, `standby`, `counting_in`, `on_air`, `in_break`, `stalled`, `off_dropped`, `off`; `why` (a word: `talent`, `operator`, `window_closed`, `dropped`, `silent`, `muted`, `stopped`, `revoked`, `alert`, `limit`, `restarted`); `countdown_ms`; `by_station` (true when the station said so, false when the phone worked it out because it cannot hear the station); `text` |
| `levels` | `mic_db`, `return_db` (peaks, dBFS), ten times a second. `mic_db` is measured before the mute |
| `quality` | `bars` 0–4, `word` (`GOOD`, `FAIR`, `POOR`), `loss_pct`, `round_trip_ms`, `step` 0–5, `bitrate_kbps`, `delay_to_air_ms`; once a second |
| `station` | the status digest of `remote-link.md` section 11, as it arrives (once a second): what the log is doing, the next break (`break_id`, `in_ms`, `items`, `length_ms`), the next timed item, when the window ends, the station's clock, stopped, on fallback |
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
| (on air: `on_air`, `in_break`) | connected and `air` is `counting_in`, `on_air`, `in_break`. Project 4's list has no word for these in the audio object (it expects them from the control API's `remotes`); here they come from the same object |
| `reconnecting` | `connection: reconnecting`, or `air: stalled` |
| `lost` | `air: off_dropped`, or `connection: failed`; with the reason in plain words |
| `interrupted` | an `interrupted` event that is not over |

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
4. **The QR scanner and the link.** The app scans the code or receives the `aired://pair`
   link and passes the text, unchanged, to `pair`.
5. **Headphones.** The package's own Kotlin tells the core the route. The app must show the
   `route` event: without headphones the return is muted while the microphone is open
   (there is no echo canceller), and the talent must be told why they cannot hear the
   station.
6. **Suggest Do Not Disturb** before going on air. A call that takes the microphone is
   quiet on air and, after 10 s, the station goes back to its log.
7. **Enable buttons from `may`** and show the count-in (`air: counting_in` with
   `countdown_ms`) before the talent speaks.
8. **Never open the microphone or a socket itself**, and never run two `RemoteAudio`s.
9. **Say what the station says.** When `air` says `off_dropped` or `off`, the screen must
   say "You are NOT on air" at once; when `by_station` is false it should add that the
   phone cannot hear the station.
10. **Pass `break_id`** from the latest `station` event to `start_break`.

## 5. What the app may rely on

1. **Nothing is ever put on air automatically after a drop.** After `off_dropped` the only
   way back is `request_air` (where `may.request_air` is true) or the studio.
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

## 6. Where the two designs disagree

For the controller. "P4" is `2026-12-11-aired-screens-and-phone-app-design.md`; "P6" is the
live design and these contract pages. Each has the choice made here and what it would take
to choose the other way.

| # | Subject | P4 says | P6 says | Chosen here |
|---|---|---|---|---|
| 1 | **Who designs "the log waits for the talent"** (live assist: an item does not start until someone presses Start) | 8.2 and 12 F: an engine feature ("needs its own plan"); Aired starts the item itself after 10 s of waiting | 7.3 and 21: not in Project 6; a pause that runs out unless renewed; "to be designed once, jointly with Project 4" | **Nobody has designed it.** It is not in these contracts. A remote in Project 6 covers a log that keeps moving. The controller must give it one owner (it changes what both engines render) |
| 2 | **Hot buttons (carts)** | 8.2 and 12 G: carts play "through the live audio path", built by Project 6 (`cart_play`, status `carts`) | not mentioned anywhere | **Not in these contracts and in no track.** The live ring can carry them (a file player inside `aired-live`, class `over`), but nothing is designed. Needs an owner and a page |
| 3 | **How a remote session is opened** | 11.3: a control-API call with the `remote` right returns "a session id and whatever the audio package needs" | pairing by a QR invite to the station's own key; the phone needs no API token and no account | P6. The phone's remote works with the control API unreachable. If the app also holds an API token (P4 pairing), the two pairings are separate today; one QR for both is possible later |
| 4 | **How the phone sends commands** | control-API commands `remote_go_live`, `remote_start_break`, `remote_hand_back`, naming the session | over the audio link's own control channel, becoming `live_on` / `live_off` / `start_break` at the station | P6's transport and names. `remote_go_live` = `request_air`, `remote_hand_back` = `leave_air`, `remote_start_break` = `start_break` with `break_id` |
| 5 | **"Go live after this song"** | 8.11: the default choice on the phone | no such thing in the design | **Added**: `request_air(when = 1)` and `live_on` `at: "after_item"` (`control-api-live.md` 4.1) |
| 6 | **Who may put a phone on air** | the talent holds a button and is live | an operator, unless the log window or an operator's tick says the talent may start; otherwise the phone's press is a request the studio sees | P6. P4's "Get ready" screen needs a third outcome: "Asked the studio. Waiting…" |
| 7 | **A fixed-time item during a remote** | 8.11: "a fixed-time item always wins; the station takes over then" | a live window ends at its own `until`; a hard item starts silently underneath a cover | P6's rule stays; **added** `until: "next_timed_item"` so an operator or the log can ask for P4's behaviour. The digest carries `next_timed` so the phone can count down either way. The default needs the owner's word |
| 8 | **A phone call arriving** | "treated as a drop" | the microphone is muted by the system; after 10 s the station goes back to its log (`silent`); a call that ends within 10 s changes nothing | P6. The `interrupted` event lets the screen say what P4 wants |
| 9 | **Mute for a long time** | not mentioned (Mute is "one tap") | 10 s of mute on air puts the station back on its log and ends the remote | P6. P4's Mute needs the line "Muting for more than 10 seconds puts the station back on its music" |
| 10 | **"Controls lost but audio still up"** | 8.11 (c): a separate state; START BREAK off | cannot happen: commands and audio share one session | P6. The screen state is unreachable for the remote's own buttons |
| 11 | **States of a remote in the status** | `remotes`: `ready`, `on_air`, `in_break`, `lost` | `live.sources`: `offline`, `connected`, `standby`, `on_air`, `in_break`, `stalled` | both are sent, `remotes` derived (`control-api-live.md` section 6); the controller may strike one |
| 12 | **The shape of the audio object** | a Flutter package `RemoteAudio` with six states, `connect(station, credentials)` | C functions; separate `connection` and `air` events; `connect(station)` after a one-time `pair` | section 1 and 3.1: a package wrapping the functions, the six states computed |
| 13 | **Who owns the lasting notification and background running** | 11.3: the audio package "provides the lasting notification with Mute" | section 9: the app must do it | the **app** (it owns every screen and its words); the core only needs the process kept alive |
| 14 | **Quality in words** | GOOD / FAIR / POOR from thresholds Project 6 gives | 0–4 bars | both: `quality.word` and `quality.bars`; thresholds in 3.2 |
| 15 | **After a drop** | back to "Get ready" with "Go live again?" and the hold button | standby; On Air works only where the rules allow | agree, with #6: the button may be a request |
| 16 | **END REMOTE from the studio** | an operator with the `air` right | `live_off` | agree; rights arrive with P4 |
| 17 | **Alarms** | every alarm has `what`, `doing`, `action`, `needs_person` | one text | P4's four fields are written for every new alarm (`control-api-live.md` section 9) |
| 18 | **Reaching the station from elsewhere** | 11.2: through the relay (Projects 2 and 6) | owner, 2026-12-11: **no relay yet** | LAN only. P4's relayed screens wait for Project 2; the remote's own link needs no relay on the LAN |
| 19 | **"A person presses Allow"** for a new phone | pairing of screens needs the `admin` right | a person at the status page; no assistant may approve | the same intent; it cannot be enforced until P4's rights exist (one token today) |
| 20 | **Budgets** | level figures under 0.3 s old; mute silent at the station within 0.3 s; station on its log within 2 s of a drop | levels 10 a second on the phone, 4 a second in the station's status (up to 0.5 s old there); mute about 0.3 s; log back in 0.5 s | P6's numbers. The studio's meter of a remote is up to 0.5 s old, not 0.3 s |

## 7. The bare test app

Until Project 4's app exists, track F ships a one-screen throwaway Android app (pair,
connect, level meter, On Air, Mute, Start break) built on exactly this interface, so the
audio can be proven on a real phone. It is not the product and shares no code with
Project 4's app beyond the `aired_remote` package.
