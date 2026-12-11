# Aired Project 4 — studio screens and phone control: design (2026-12-11)

Status: **draft for Chris's approval.** Nothing here is built. When approved it belongs at
`aired/docs/superpowers/specs/2026-12-11-aired-screens-and-phone-app-design.md`.

Lines marked **(my call)** are Claude's proposals. They are collected, each with what it costs
if it is wrong, under "Claude's calls". Real blockers are under "Needs Chris".

Read with: `aired/docs/superpowers/specs/2026-12-03-aired-design.md` (the product design) and
`aired/docs/engine/station.md` (the control API as built). A sibling design covers Project 6
(live sources and the **audio** of phone remotes, plus the relay). This document covers the
**screens**. Where the two meet, this document names what it expects and designs none of the
audio.

Words used here:

- **Control API**: the way a screen talks to Aired on the station PC. It already exists
  (`aired-station`, port 8787). Every screen, the command line and any AI use this one door.
- **Log**: one station's schedule for one day.
- **Fixed-time item**: an item that must start at an exact time (the log calls it `hard`).
- **Stretch**: the part of the log from one fixed-time item to the next. Usually an hour.
- **Relay**: a service on the internet that passes messages between a phone and a station PC,
  so the station never has to open a port on its router.
- **Token**: a long secret a device shows to prove it may use the control API.
- **Mock server**: a pretend station that answers exactly like a real one, for building and
  testing the app with no station and no sound card.
- **LAN**: the station's own local network (the studio Wi-Fi and cables).
- **Fallback audio**: the emergency audio Aired plays if the normal programme fails.

---

## 1. Intent and why

Aired's engine already plays a station unattended and survives crashes. Today the only screen
is one built-in web page for one person at the station PC who has a secret token copied from a
file. That is enough to prove the engine. It is not enough to run a radio station.

Project 4 is the part of Aired people touch. The owner's bar: "the best most stable radio
automation around", "easy to use for all skill levels", controllable by AI, and "don't forget
phone streaming and the phone app for live remotes".

For screens, "stable" means three things:

1. **A screen can never take the station off the air by accident.** Not by a double tap, a
   stale display, a pocket press, a confused volunteer, or an AI.
2. **A screen failing changes nothing on air.** The app is a remote control. If it crashes,
   freezes or loses its connection the station plays on.
3. **A screen never lies.** If what it shows may be out of date, it says so and switches off
   the controls that depend on it.

"Easy" means a volunteer who has never seen automation can sit down, understand that the
station is fine, and know the one thing to do when it is not.

## 2. Goals

- One app for the studio PC, a tablet and a phone, on Windows, Mac, Linux, Android and iPhone.
- A beginner sees a station that "just runs" with five controls. An expert reaches everything.
- Nothing beyond what first-run asks is needed to get on air.
- Works fully on the station PC and the studio LAN with the internet down.
- Works from anywhere through the relay, honestly showing how fresh its picture is.
- The phone screens for a live remote: go live, levels, hear the station, start breaks, and a
  clear, calm screen when the connection drops.
- An assistant (AI) in the app under the same three access levels as the MCP design.
- A written contract for the control API additions, and a mock server, so the Rust side and
  the app side can be built at the same time by separate agent teams.

## 3. Non-goals

- The audio of phone remotes, the relay itself, satellite and other live sources (Project 6).
- The music scheduler and traffic screens. They are web apps on aired.com (Projects 2 and 5).
  The log editor here changes a day that already exists; it does not schedule music by rules.
- Aired cloud accounts, fleet storage and push-notification sending (Project 2). This design
  names what the app needs from them.
- Voice tracking in place. It gets a reserved spot and an outline (section 8.12); it needs
  its own design.
- Running or paying for an AI. The station connects its own (the product design's non-goal).
- Making the app a mixing desk. One programme feed per station was decided; there are no
  faders.

## 4. Anti-goals

- **A control that can cause dead air with one accidental touch.**
- **Controls that act on a picture that may be out of date.**
- A setting that must be found and changed before a station can go on air.
- A screen that needs the internet to control a station in the same building.
- The app holding anything the station needs to keep playing. All truth lives on the station
  PC; the app keeps only what it needs to reconnect.
- An AI that can silence a station, approve its own request, or change who may do what.
- Sound from the app reaching the air by accident (an alarm beep or a song being auditioned
  playing through the on-air sound card).
- Colour as the only sign of anything.
- Copying code or artwork from the LRN talent app. Aired is a separate product. Only general
  habits are borrowed (section 13).

## 5. Constraints

**The control API as built** (`aired/crates/aired-station/src/{api,commands,status,ws}.rs`,
described in `docs/engine/station.md`):

- Routes today: list stations; per station: status, log for a date (with planned times), what
  aired, alarms (active and history), audit, one commands route, and a live status WebSocket
  (a connection that stays open; Aired pushes the status four times a second).
- Commands today: `skip`, `stop`, `resume` (back to the log), `play_now`, `reload_log`. Each
  needs a `reason`; `who` is free text; `request_id` makes a repeat harmless for 10 minutes;
  a skip can name the item it means and does nothing if another is on air by then.
- A command is heard about 0.4 s after it is sent (promise: look-ahead plus 0.2 s).
- **One token with full access.** No roles. The token lives in the runtime folder, which is
  emptied at reboot, so today a reboot makes a new token.
- Listens on `127.0.0.1` only unless `api.allow_lan` is set; then plain HTTP (not encrypted).
- Only answers to the PC's IP address or `localhost`, not to names (a safety rule).
- No access from web pages served elsewhere (no CORS; the live route checks `Origin`).
- Small, bounded server: 16 requests at once, one request per connection, 64 KB request
  bodies, at most 8 live connections per station and 32 in all.
- Status older than 3 s is refused rather than served as current.
- **A change to the log takes over at the end of the stretch on air**, never in the middle of
  it. This shapes the whole log editor (section 8.4).
- Settings changes take effect the next time the supervisor starts.

**Not built yet on the Rust side, and this design depends on it:** roles; live assist (waiting
for a person to start the next item); hot buttons (decided to go through the live audio path);
library search over the API; saving a log over the API; the MCP server and the three access
levels (the next engine plan); the relay (Projects 2 and 6).

**Build machine.** The build server is Linux with no display and no Flutter. It is a live
production machine for another system: nothing may be installed system-wide without need,
nothing heavy may run unthrottled, and no ports may be opened to the network. Its `/tmp` is
emptied at reboot.

**Owner's test hardware.** A Windows 11 workstation with everyday audio. Rust is not
installed there. No Mac is identified. Phones: unknown (see Needs Chris).

**Licences.** Permissive only (MIT, Apache-2.0, BSD, MPL-2.0, public domain and the like).
No GPL. Whether Aired is open or closed source is undecided, so nothing may be chosen that
forces either.

**Shops.** iPhone apps can only be installed through Apple (an Apple Developer account, about
US$99 a year, and a Mac to build). Android apps can be installed directly from a file.

---

## 6. Approaches considered

### A. One Flutter app for desktop, tablet and phone (the earlier decision)

Flutter is a toolkit from Google for writing one app that runs on Windows, Mac, Linux,
Android, iPhone and in a browser. It draws its own screen, so the app looks the same
everywhere.

- *Stability:* a real app in its own window. No browser tab to close by mistake, no browser
  update changing behaviour overnight, no browser putting a background tab to sleep. On a
  phone it can keep running with the screen locked and hold the microphone, which a live
  remote needs.
- *Ease of use:* one design, identical on every device. Full control of big touch targets
  and keyboard handling.
- *Time for an agent team:* good. Its unit, widget and "golden" (picture-comparison) tests
  all run with no display, which suits the build server. One code base means one set of
  tests. Cost: a large toolkit download, and each platform's final build needs that
  platform's own tools (Windows needs a Windows PC, iPhone needs a Mac).
- *Offline / LAN:* installed on the device; talks straight to the station.
- *Risks:* the browser version of a Flutter app is heavy (several megabytes, slow to start on
  a weak tablet) and weaker with screen readers. Each desktop system needs an installer and
  code signing, which Aired's station software needs anyway.

### B. Grow the built-in web page into a full web app, plus a thin phone wrapper

The supervisor already serves one self-contained page. Grow it into the whole product, served
by the supervisor; wrap it in a small native shell for phones.

- *Stability:* nothing to install or update on studio devices, which is attractive. But the
  studio's main screen would live in a browser tab: tabs get closed, slept, zoomed, and
  logged out. A studio would need a locked-down "kiosk" browser to be safe, which is the
  engineer's job this product is trying to remove.
- *Ease of use:* fine on a PC. On a phone the wrapper still has to be a real app from the
  app shops, so nothing is saved there.
- *Time for an agent team:* fastest to a first screen; the build server already has a
  browser. But a product this size in hand-written page script becomes hard to keep correct,
  so it would need a web framework and its build tools, which are their own downloads.
- *Offline / LAN:* excellent for looking and pressing buttons.
- *The deciding problem:* browsers only allow the microphone on secure (encrypted) pages. The
  station's LAN address is plain HTTP, so a page served by the station PC can never use a
  microphone on the LAN. On iPhone, a web page also loses the microphone when the screen
  locks. **A live remote cannot be done well this way**, and the owner said not to forget
  it. Voice tracking in place has the same problem.

### C. A separate native app for each platform

Windows, Mac, Linux, Android and iPhone each written in that platform's own language.

- *Stability and feel:* the best possible on each device.
- *Time:* five apps, five sets of tests, five chances for a safety rule to differ. For an
  agent team this is several times the work and the review. The safety rules in section 9
  must behave identically everywhere; five implementations is how they drift.
- Not recommended.

### Recommendation: A, with two pieces of B kept on purpose

**Build one Flutter app for all three form factors. This confirms the earlier decision; it
overrules nothing.** The evidence that decides it is the phone: a live remote needs a real
app that holds the microphone with the screen locked, and once a real phone app is needed,
one code base for phone, tablet and desktop is the least work and the least risk of safety
rules differing between screens.

Two things from approach B are kept:

1. **The existing built-in page stays as it is: the "safe board".** It is 42 KB, has no
   dependencies, is part of the supervisor, and works in any browser on the station PC. It
   is the screen of last resort if the app is broken or not installed. It is not grown.
2. **The Flutter app's browser build is served by the supervisor at `/app/`** (my call). It
   gives any device on the LAN the full app with nothing to install, lets the build server
   test the real app headless, and is how the owner clicks the first slice. It is the
   convenience route. The installed app is the recommended one for a studio's main screen
   and the only one for phone remotes.

---

## 7. Who uses it

For each: the three things they do most, and what must never be more than one tap away.

| Person | Does most | One tap away, always |
|---|---|---|
| **Volunteer at a small station**, never used automation | 1. Looks to see the station is all right. 2. Skips a song that should not be playing. 3. Plays a prepared announcement (a hot button). | "What's wrong?" in plain words, and **Back to log**. |
| **Board operator doing live assist** | 1. Starts the next item by hand. 2. Fires hot buttons (jingles, beds, IDs). 3. Watches the countdown to the next fixed-time item. | **Start next**, **Stop**, the hot buttons, and "let Aired take over" (back to automatic). |
| **Programme director editing tomorrow's log** | 1. Opens a day and reads an hour. 2. Swaps, inserts, removes and reorders items. 3. Checks the hour still lands on time and publishes. | **Undo**, and "what will actually go to air" (the planned times, not just the scheduled ones). |
| **Talent on a phone at a remote** | 1. Goes live. 2. Watches their level and hears the station. 3. Starts a break and comes back. | **Mute**, **Start break**, **Back to the station** (hand back to the log). |
| **Owner checking four stations from home** | 1. Glances at all stations: on air or not. 2. Reads an alarm and what Aired is doing about it. 3. Looks up what aired. | Every station's state on one screen, and the phone number or person to call for each. |

Skill level sets the default, never the limit: every device starts in **Simple** and anyone
with the right can switch to **Full** (section 10).

---

## 8. The screens

All sketches are structure and wording, not artwork. Words in **bold** are the exact words on
controls. Three layouts:

- **Wide** (studio PC, tablet on its side): everything for the job on one screen, no scrolling
  for the top band.
- **Tall** (phone, tablet upright): one column; the top band and the main controls stay
  fixed, the rest scrolls.
- **Wall** (a screen across the room, look-only): the top band of the board, huge.

### 8.0 Parts on every screen

```
+--------------------------------------------------------------------------+
| WXYZ-FM  v   ● LIVE            3:14:07 pm            [ ! 1 alarm ]  [ = ] |
+--------------------------------------------------------------------------+
```

- **Station name** with a switcher when the device has more than one station.
- **Connection mark** in words and shape: `● LIVE`, `◐ SLOW`, `○ NOT LIVE` (section 11).
- **Station time**, from Aired's own clock, never the device's.
- **Alarm button**: a count and the worst alarm's level in words (`1 alarm`, `URGENT: 2`).
  Opens Alarms (8.7). Hidden when there are none.
- **Menu** `[ = ]`: Board, Live assist, Log, Library, What aired, Alarms, Stations, Ask,
  Settings. Simple mode shows Board, What aired, Alarms, Ask, and **Show more controls**.

Under it, when needed, a full-width **band**. Only one shows; the highest in this list wins:

1. Red: `STOPPED — the station is silent until someone presses Back to log.`
2. Red: alarm headline for an urgent alarm (tap to open).
3. Amber: `NOT LIVE — showing what was on air at 3:13:52 pm. Losing this screen does not stop the station.`
4. Amber: `Aired is starting…` / `Aired is not sending live status.`
5. Blue: `LIVE ASSIST — Aired waits for you to start each item.`
6. Blue: `REMOTE ON AIR — Sam (phone).`

### 8.1 On-air board

The home screen. Wide layout:

```
+--------------------------------------------------------------------------+
| WXYZ-FM v   ● LIVE             3:14:07 pm             [ ! 1 alarm ] [ = ] |
+--------------------------------------------------------------------------+
| ON AIR                                             | NEXT TIMED ITEM     |
| Blue Sky Morning                                   |                     |
| The Harbour Lights                    song         |     45:53           |
| [##############------------------]  1:52 gone  2:07 left   News at 4:00 pm|
+----------------------------------------------------+---------------------+
| NEXT                                               | LEVEL  (main)       |
| 3:16:14  Station ID                    id          | L [#########--] -12 |
| 3:16:20  Take It Slow — Marta Reyes    song        | R [#########--] -11 |
| 3:19:48  Weather sponsor               spot        | OK                  |
+----------------------------------------------------+---------------------+
| [ SKIP THIS ]  [ PLAY NOW… ]  [ STOP ]  [ BACK TO LOG ]                   |
+--------------------------------------------------------------------------+
| HOT BUTTONS   [ Station ID ] [ Weather bed ] [ Storm warning ] [ More… ] |
+--------------------------------------------------------------------------+
| Aired answered: Skipped. You will hear the next item in under a second.  |
+--------------------------------------------------------------------------+
```

- **Headline** says what is really reaching the main sound output, as the built-in page does:
  `ON AIR`, `FALLBACK` ("Fallback audio is on air"), `STOPPED`, `SILENCE` ("Nothing is
  reaching the output"), `NOT PLAYING` ("The sound output is not running"). When it is not
  `ON AIR`, a line under it says `The log is at: <title>` and there is no progress bar.
- **Next**: three items in Simple, the rest of the stretch in Full. Times are the planned
  start in the station's own time zone.
- **Next timed item**: the countdown and what it is. This is the number a board operator
  lives by.
- **Level**: left and right, a bar, the figure in dB, and a word: `OK`, `QUIET`, `TOO LOUD`,
  `SILENT`. One meter for the main output in Simple; all outputs in Full.
- **Controls**
  - **SKIP THIS**: cuts what is on air and goes on with the next item. Names the item.
  - **PLAY NOW…**: opens the items left in this stretch; picking one skips to it. (The API
    allows only items of the stretch on air that have not started.)
  - **STOP**: silence until **BACK TO LOG**. Hold to confirm (section 9).
  - **BACK TO LOG**: play again from where the log is now. Lit only when it would do
    something (stopped); otherwise it reads `On the log` and is off.
- **Hot buttons**: up to four on the board, the rest behind **More…** (the cart wall, 8.2).
  Shown only when the station has them (section 12).
- **Result line**: always says whether Aired answered, in Aired's own words, as the built-in
  page does: `Aired answered: …`, or `Aired did not answer, so it may not have been done.`
  with **Try again**.

Tall layout (phone): band, On air, countdown, the four controls as a 2 × 2 grid fixed at the
bottom, then Next, Level and Hot buttons scrolling between.

Wall layout: station, headline, title, artist, progress, countdown, level word. No controls.

### 8.2 Live assist

For an operator running the station by hand. Live assist is a **mode of the station**, not of
one screen: in it, Aired waits for a person before starting each item marked to wait.

```
+--------------------------------------------------------------------------+
| WXYZ-FM v  ● LIVE   LIVE ASSIST         3:14:07 pm            [ ! ] [ = ] |
+--------------------------------------------------------------------------+
| ON AIR   Blue Sky Morning — The Harbour Lights        2:07 left          |
| ends in  [##############--------]  outro starts in 1:55                   |
+--------------------------------------------------------------------------+
| THEN                                    after it      | NEXT TIMED ITEM  |
| > Station ID                 0:06       [ GO ON ]     |    45:53         |
|   Take It Slow — M. Reyes    3:28       [ WAIT  ]     | News  4:00 pm    |
|   Weather sponsor            0:30       [ GO ON ]     | This hour is     |
|   …                                                   | 0:40 LONG        |
+--------------------------------------------------------------------------+
| [        START NEXT        ]   [ SKIP THIS ]   [ STOP ]                   |
| [ LET AIRED TAKE OVER ]                                                   |
+--------------------------------------------------------------------------+
| CARTS  page 1 2 3                                                         |
| [ Station ID ] [ Jingle 1 ] [ Jingle 2 ] [ News bed ]                     |
| [ Weather bed] [ Applause ] [ Sweeper  ] [ Storm warn]                    |
| [ STOP CARTS ]                                                            |
+--------------------------------------------------------------------------+
```

- **START NEXT**: the biggest control on the screen. Starts the item marked `>`. It names
  that item to Aired, so a late press cannot start a different one.
- **After it: GO ON / WAIT** on each coming item. **GO ON** means the next item starts by
  itself when this one ends (a segue). **WAIT** means Aired stops after this item until
  someone presses **START NEXT**. Tapping the button flips it. This is "segue or stop".
- **This hour is 0:40 LONG / SHORT / ON TIME**: how the hour will land on the next
  fixed-time item if nothing changes. Aired will still cut or fill to hit the fixed time;
  this tells the operator before it happens.
- **LET AIRED TAKE OVER**: back to automatic at once. One tap, no question: it is always the
  safe direction.
- **If nobody presses Start.** A station waiting is a silent station. So **Aired starts the
  next item itself after 10 seconds of waiting, raises an alarm in plain words, and says so
  on screen** ("You did not start the next item, so Aired did.") (my call; the time is a
  setting, and an admin can turn it off for a station that really wants open-ended waits.)
  A countdown shows while waiting: `Waiting for you — Aired starts it in 7`.
- **Cart wall**: big buttons that play a short sound over the programme. Pages of 8 on a
  tablet, 12 on a wide screen. Each shows its name and length; while playing it shows time
  left and a second tap **stops that cart**. **STOP CARTS** stops them all. Carts go through
  the live audio path (decided 2026-12-04), so they are heard at once, not after the
  look-ahead.
- Entering live assist is a change to what goes to air: it asks once (section 9). Leaving it
  never asks.

### 8.3 Log view

```
+--------------------------------------------------------------------------+
| Log   WXYZ-FM   < Fri 11 Dec 2026 >   [ Today ]   version 3    [ EDIT ]  |
+--------------------------------------------------------------------------+
| 3 pm   ON AIR NOW — changes to this hour start at 4:00 pm                 |
|   3:00:00 *  Top-of-hour ID            id      0:10   played              |
|   3:00:10    Harbour Lights — Blue…    song    3:59   ON AIR              |
|   3:04:09    Station ID                id      0:06                       |
|   …                                                                       |
| 4 pm   lands 0:12 over: Aired will drop "Sweeper 4"                       |
|   4:00:00 *  News                      spot    3:00                       |
|   4:03:00    …                                                            |
+--------------------------------------------------------------------------+
| * = must start on time                                                    |
```

- Grouped by hour. Each hour's header says how it lands: `on time`, `lands 0:12 over: Aired
  will drop "<title>"`, `0:20 short: Aired will add fill`. This comes from the planned times
  the API already returns (`planned_start`, `outcome`, `dropped`, `fill`).
- Each row: planned start, a `*` and the word "timed" for a fixed-time item, title and
  artist, kind, length, and a state in words: `played`, `ON AIR`, `skipped`, `did not air`,
  `will be dropped`, `file missing`.
- The stretch on air is marked as such, with the time a change to it would start.
- Tapping a row: details, **Play now** (if allowed), **Listen** (audition, 8.5).

### 8.4 Log edit, and how an edit becomes a published log

The rule the engine already has: **a log is published as a numbered version, and a new version
takes over when the stretch on air ends.** The editor is built on that rule rather than hiding
it.

1. **EDIT** makes a **draft** of that day on the device. Nothing has changed on air and
   nothing has been sent. The screen says `DRAFT — not on air. 0 changes.`
2. The person edits the draft:
   - **Reorder**: drag a row by its handle; or, with keys, select and press **Move up** /
     **Move down**.
   - **Insert**: **Add…** opens library search (8.5); the chosen item goes in below the
     selected row.
   - **Remove**: **Remove** on a row; it shows struck through until published.
   - **Mark fixed-time**: on a row, **Must start at…** with a time; or **No fixed time**.
   - **After it: Go on / Wait** (for live assist) and **May be dropped to stay on time**.
   - **Undo** and **Redo** for every step.
3. After each change the app asks Aired to **check** the draft (a dry run: nothing is
   published). Aired answers with any errors in plain words and the planned times, so the
   hour headers update: `4 pm — lands 0:40 over: Aired will drop "Sweeper 4"`. The app does
   not work timing out itself; only the engine's own answer is shown, so the editor can never
   disagree with what goes to air.
4. **REVIEW AND PUBLISH** shows:

```
+------------------------------------------------------------+
| Publish changes to Fri 11 Dec 2026?                         |
|                                                             |
|  4 pm   removed   Sweeper 4                                 |
|  4 pm   added     Take It Slow — Marta Reyes   after News   |
|  5 pm   moved     Weather sponsor   5:20 -> 5:40            |
|                                                             |
|  Starts: 4:00:00 pm (when the hour now on air ends).        |
|  Nothing changes in the hour on air.                        |
|                                                             |
|  Why?  ( ) Fixing a mistake  ( ) Programme change           |
|        ( ) Request           ( ) Other: [______________]    |
|                                                             |
|  [ Cancel ]                              [ PUBLISH ]        |
+------------------------------------------------------------+
```

5. **PUBLISH** sends the whole day with the number of the version the draft was made from.
   - If someone else published in the meantime, Aired refuses and the app says
     `Sam published a newer version at 3:12 pm. Your changes are kept as a draft.` with
     **See what changed** and **Apply my changes to the new version**. Nothing is ever
     overwritten silently.
   - If the log would not play (a missing file, times going backwards) Aired refuses with
     its own sentence and nothing is published.
   - On success: `Published as version 4. It starts at 4:00:00 pm.`
6. **Versions**: the day's versions with who, when and why, and **Go back to this version**
   (which publishes that older log as a new version; history is never rewritten).

**The hour on air cannot be edited here**, by the engine's rule. The editor shows it locked:
`On air now. To change this hour use the board: Skip, Play now, or live assist.` Changes
needed inside the stretch on air (play this next, take that out) are on-air actions and live
on the board and live assist screens with on-air confirmation rules, not in the editor.

**A log should start with a fixed-time item** (an existing engine warning). The editor says so
when it does not: `This day has no item that must start on time first. Its timing can drift.`
with **Fix it** (marks the first item fixed at its scheduled time).

Drafts are kept on the device until published or thrown away, and survive the app closing.

### 8.5 Library search and audition

```
+--------------------------------------------------------------------------+
| Library   [ harbour lights____________ ]  [ All kinds v ]                 |
+--------------------------------------------------------------------------+
| Blue Sky Morning — The Harbour Lights     song   3:59   [ > Listen ]     |
|   intro 0:11   last aired Tue 3:22 pm                                     |
| Night Ferry — The Harbour Lights          song   4:12   [ > Listen ]     |
| harbour-lights-promo.wav                  NOT USABLE: the file is cut off|
+--------------------------------------------------------------------------+
```

- Search as you type (after a short pause) over title, artist, file name and kind.
- Each result: title, artist, kind, length, intro length, when it last aired, and whether
  Aired can use it. A file Aired rejected shows why in Aired's words.
- **Listen** (audition): plays the file **on this device, never on air**, with a bar to jump
  around and buttons **Start**, **Intro end**, **Last 10 seconds**.
- **Audition must never reach the air.** A phone or tablet plays through itself. On the
  station PC the app might share a sound card with the station, so there: **Listen is off
  until a "listening output" has been chosen in Settings, and the app refuses to use any
  device a station output uses** (my call). The screen says why: `Choose where to listen in
  Settings first, so this can never play on air.`
- From a draft log, results show **Add to log**. From live assist, **Play next** (section 12).

### 8.6 What aired

```
+--------------------------------------------------------------------------+
| What aired   WXYZ-FM   < Fri 11 Dec >   [ Go to time: 3:15 pm ]  [Search]|
+--------------------------------------------------------------------------+
| 3:19:48 pm  Weather sponsor            spot   PLAYED IN FULL              |
| 3:16:20 pm  Take It Slow — M. Reyes    song   CUT SHORT (skipped by Sam) |
| 3:16:14 pm  Station ID                 id     PLAYED IN FULL              |
| 3:12:30 pm  Acme Tyres                 spot   DID NOT AIR                 |
|             fallback audio played for 1.2 s                               |
+--------------------------------------------------------------------------+
```

- Newest first. Each row ends in words: `PLAYED IN FULL`, `CUT SHORT`, `SKIPPED`, `DROPPED`,
  `DID NOT AIR`. `DID NOT AIR` rows are also marked with a symbol and are filterable
  (**Only problems**), because this record becomes proof of play for advertisers.
- **Go to time** jumps to an exact time ("what aired at 3:15?").
- A row opens the detail: scheduled and actual time on air, how it ended, any fault, and who
  did what from the audit ("Skipped by Sam, reason: wrong song").
- A gap in the record is shown as a gap in words, never hidden.

### 8.7 Alarms, in plain words

Every alarm is three sentences and nothing else on first sight:

```
+--------------------------------------------------------------------------+
| URGENT    since 3:12 pm (2 min)                                           |
| WHAT HAPPENED       The station went silent for 20 seconds.               |
| WHAT AIRED IS DOING Playing the fallback audio until the programme is     |
|                     heard again.                                          |
| WHAT YOU SHOULD DO  Nothing yet. If this is still here in 5 minutes,      |
|                     call your engineer: Pat, 555-0142.                    |
| [ I'VE SEEN THIS ]   [ Ask about this ]   [ Details ]                     |
+--------------------------------------------------------------------------+
```

- **The three sentences come from Aired, not the app** (section 12), so the screen, the
  built-in page, the command line and an AI all say the same thing. For an alarm the app has
  never heard of (a newer Aired), it shows Aired's one sentence and `Nothing you need to do
  unless it stays. If it does, call your engineer.`
- Levels are **URGENT** (the station is, or may soon be, off its programme) and **WARNING**
  (something needs attention; the station is playing). Word, symbol and colour together.
- "What you should do" is often **Nothing**, and says so. A volunteer who knows they need do
  nothing is the goal.
- The engineer's name and number come from first-run (optional there; when missing, the line
  says "call whoever looks after your station's computer").
- **I'VE SEEN THIS** marks it seen (with who) so the next person knows; the alarm stays until
  Aired clears it. Alarms clear themselves; nobody can dismiss a live problem.
- **Details** is for the engineer: the alarm's key, count, history, related events.
- **History**: past alarms with when each started and cleared.
- **Sound**: the app makes no alarm sound by default, because a beep in a studio can go out
  on an open microphone. A setting turns sound on for devices outside the studio.

### 8.8 Multi-station overview

```
+--------------------------------------------------------------------------+
| Stations                                    ● all 4 reporting   3:14 pm  |
+--------------------------------------------------------------------------+
| ● WXYZ-FM   ON AIR     Blue Sky Morning — Harbour Lights      no alarms  |
| ● KABC-AM   ON AIR     News hour                              1 warning  |
| ▲ WQQQ-FM   FALLBACK   since 3:12 pm                          URGENT: 1  |
| ○ KLMN-FM   NOT LIVE   last heard from 2:58 pm (16 min ago)   unknown    |
+--------------------------------------------------------------------------+
```

- One row per station, worst first. State in a word and a shape: `ON AIR`, `FALLBACK`,
  `STOPPED`, `SILENCE`, `NOT PLAYING`, `LIVE ASSIST`, `REMOTE ON AIR`, `NOT LIVE`.
- **`NOT LIVE` is its own state and never shown as "on air".** The row says when the station
  was last heard from. A station that cannot be reached is not assumed to be fine.
- No controls on this screen. Tapping a station opens its board, where the usual rules apply.
- Stations on this PC and LAN come straight from the control API; stations elsewhere come
  through the relay (section 11). The owner at home sees one list.

### 8.9 First run and pairing

**First run on the station PC** (after the installer; no setting beyond these is needed to
get on air):

1. `What is your station called?` → name (the id is made from it).
2. `Where is your music?` → a folder. `Aired copies and checks every file. This can take a
   while; you can carry on.`
3. `Where should it play?` → a list of sound outputs, each with **Play a test tone**. `Did
   you hear it?` **Yes** / **No, try another**.
4. `Who should people call if something goes wrong?` → name and number. **Skip**.
5. `Use other screens in this building?` → **Yes, allow screens on this network** / **Not
   now**. (This is the existing `allow_lan` setting. It says plainly: `Only on a network you
   trust.`)
6. `Connect to aired.com?` → **Not now** is fine. (Project 2.)

Then: the board, in Simple mode, with either the programme playing or one alarm that says
exactly what is missing (`There is no log for today yet`) and what to do.

On the station PC the app needs no code or token: it finds Aired on the same PC by itself
(my call; section 12).

**Pairing another device** (a code instead of a secret token):

- On a screen that is already an admin: **Settings → Screens and people → Add a screen**.
  Choose what it may do (section 9), and Aired shows:

```
  On the new device, open Aired and choose "Join a station".
  Address:  192.168.1.5
  Code:     482 913          (good for 5 minutes, works once)
```

- On the new device: **Join a station** → **In this building** (address and code) or **Over
  the internet** (a code from aired.com; Project 2). It then asks `What should this screen be
  called?` ("Studio tablet", "Sam's phone").
- The device stores what it is given in the phone's or PC's secure storage. An admin can see
  every paired screen and **Remove** any of them at once.

### 8.10 Settings

Grouped, in this order; Simple mode shows only the first two.

- **This screen**: Simple / Full; dark / light / daylight (high contrast for outdoors); text
  size; keep screen awake; keyboard shortcuts on/off; alarm sound; listening output.
- **About**: versions, what this screen may do, connection details, **Copy details for
  support**.
- **Station** (admin): name, engineer contact, silence time, loudness target, look-ahead,
  live assist auto-start time. Each setting says in words what it does and whether it
  `takes effect when Aired next starts`.
- **Sound outputs** (admin): devices, test tone.
- **Hot buttons** (admin or programme director): name, file, page, colour and symbol.
- **Screens and people** (admin): paired screens, what each may do, add and remove.
- **Assistant** (admin): connect an AI, and the on-air switch (section 14).
- **aired.com** (admin): connect, remote access on/off. (Project 2.)

Settings that could take a station off air (changing the main output, removing a station) are
not on a phone at all (my call); they need the station PC or a wide screen on the LAN.

### 8.11 The phone remote screens

For talent at a live remote. The audio is Project 6's; these are the screens and the rules.
The phone layout only. One job per screen, thumb-sized controls, usable in daylight.

**(a) Before: "Get ready"**

```
+----------------------------------+
| WXYZ-FM remote        ● LIVE     |
| Station: ON AIR                  |
| Blue Sky Morning  2:07 left      |
+----------------------------------+
| Your microphone                  |
| [########------]  GOOD           |
| Connection:  GOOD  (direct)      |
| Delay to the station: 0.2 s      |
| Hear the station:  [ ON ]        |
+----------------------------------+
| ( ) Go live after this song      |
| ( ) Go live now                  |
|                                  |
| [   HOLD TO GO LIVE   ]          |
+----------------------------------+
```

- The audio link is connected and checked **before** going live: the talent sees their own
  level and a connection quality in a word (`GOOD`, `FAIR`, `POOR`), and hears the station.
- `Connection: POOR` adds: `You can go live, but you may drop out. Move closer to Wi-Fi or
  find better signal.` Going live is never blocked by the app's guess, only warned.
- **HOLD TO GO LIVE**: hold for one second while the button fills. A press in a pocket does
  nothing. Default is **after this song** (my call): it is the less jarring one.

**(b) During: "You're live"**

```
+----------------------------------+
| ◉ YOU ARE LIVE on WXYZ-FM  4:12  |
+----------------------------------+
| YOU   [##########----]  GOOD     |
| STATION [######------]           |
| Connection: GOOD   Delay 0.2 s   |
+----------------------------------+
| Next break: 3 spots, 1:30        |
| Next timed item: News in 12:40   |
+----------------------------------+
| [  MUTE  ]     [ START BREAK ]   |
|                                  |
| [ HOLD: BACK TO THE STATION ]    |
+----------------------------------+
```

- **YOU ARE LIVE** with a shape and a running time; the whole top turns to the "live" style.
  The screen stays awake.
- **Levels**: their own (with `QUIET` / `GOOD` / `TOO LOUD`) and the station's return.
- **Hear the station**: on by default, a volume slider behind it. What they hear is the
  station without their own voice, so they do not hear themselves late (Project 6 provides
  it; it is called a "mix-minus").
- **MUTE**: one tap, instantly, turns the whole screen's border to `MUTED — nobody can hear
  you`. One tap back.
- **START BREAK**: plays the next break in the log and returns to the remote when it ends.
  Shows what the break is before it is pressed. While it runs: `BREAK: 1:12 left — you are
  back on in 1:12`, counting down, with a clear `YOU ARE NOT ON AIR` during it and a
  three-second `Back on in 3… 2… 1…`.
- **Next timed item**: the countdown, with a warning from two minutes: `News in 2:00 — the
  station takes over then`. A fixed-time item always wins; the remote is told, not asked.
- **HOLD: BACK TO THE STATION**: hands back to the log. Hold, because it ends the broadcast.

**(c) When the connection drops**

The rule is Project 6's and already decided: **a dropped phone sends the station straight
back to the log.** The screen's job is to make that calm and obvious.

```
+----------------------------------+
| ✕ CONNECTION LOST   0:07         |
+----------------------------------+
| The station has gone back to     |
| its log. Listeners hear music,   |
| not silence.                     |
|                                  |
| Trying to reconnect…             |
|                                  |
| You are NOT on air.              |
+----------------------------------+
| [ Call the studio: 555-0142 ]    |
+----------------------------------+
```

- The phone vibrates and shows this at once. It says the three things the talent needs: what
  listeners hear, what the app is doing, and that they are not on air.
- **When the link comes back the talent is NOT put on air again by itself** (my call). The
  screen returns to "Get ready" with `You're reconnected. Go live again?` and the hold
  button. Coming back on air without choosing to is how someone broadcasts a private remark.
- If the phone loses the **control** connection but the audio is still up (the app can tell
  the two apart), the screen says: `Controls are not connected, but you are still on air.`
  **MUTE** still works (it acts on the phone itself). **START BREAK** is off until controls
  return. Project 6 decides what the station does if controls stay lost.
- A phone call arriving, or another app taking the microphone, is treated as a drop.
- If the app is closed or the phone locks, the remote carries on (that is why it is a real
  app); a lasting notification says `You are live on WXYZ-FM` with **Mute** on it.

**What this design expects from Project 6** is in section 11.3.

### 8.12 Voice tracking in place — outline only; needs its own design

Voice tracking means recording the talk between songs ahead of time, hearing the end of the
song before and the start of the song after while recording. It belongs in this app (a
**Record** button on a voice-track row in the log, a microphone, the two songs either side)
but it is a design of its own because it raises questions this one does not: recording and
level rules; how a recording becomes a file in Aired's library; how the log picks it up; what
happens on a slow link; and how it sits beside LRN's voice-tracked content, which is what
Aired exists to bring stations to. **This design only reserves the place**: a "Voice tracks"
menu entry that is hidden until built, and the rule that the app's audio layer must be able
to record as well as play. It should be designed after the phone remote audio (Project 6),
since both need the same microphone plumbing.

---

## 9. Safety of the controls

### 9.1 Confirmation rules

The rule in one line: **the more a control can hurt and the less it can be undone, the more
it asks; the safe direction never asks.**

| Kind of control | Examples | Simple mode | Full mode |
|---|---|---|---|
| **Safe direction** (towards the log, towards automatic, towards quiet-for-me) | Back to log, Let Aired take over, Mute (phone), Stop carts | One tap | One tap |
| **Changes what is on air, soon undone** | Skip this, Play now, Start next, a hot button | One question naming the item: `Skip "Blue Sky Morning"?` **Skip it** / **No** | One tap. The button itself names the item it acts on. |
| **Makes silence or takes the station off its log** | Stop, Go live (remote), Back to the station (remote), entering live assist, turning live-assist auto-start off | Hold for 1 second, with a sentence saying what will happen | Hold for 1 second, same sentence |
| **Changes what has not aired** | Publish a log, Go back to a version, edit hot buttons | (not in Simple) | Review screen, a reason, then **Publish** |
| **Changes who can do what, or how the station is set up** | Pair or remove a screen, station settings, the assistant's on-air switch | (not in Simple) | Admin only; a question; some say `takes effect when Aired next starts` |

Notes:

- **Stop** stays visible on the board in both modes (an emergency stop must not be hidden),
  but always needs the hold. The sentence: `Stop the station? It will be SILENT until
  someone presses Back to log.` The built-in page asks twice; a deliberate one-second hold
  replaces the second question (my call).
- **A reason is always recorded**, because the API requires one and the audit needs it. The
  person is not made to type for on-air buttons: the app sends a fixed, truthful reason
  (`Skip pressed on the board (Studio tablet)`) and offers **Add a note** afterwards.
  Publishing a log does ask for a reason, with quick choices. (my call: the built-in page
  makes people type a reason for every Skip, which is right for a proving tool and wrong for
  live assist.)
- **Who** comes from the paired screen ("Studio tablet") plus, when set, the person on shift
  ("Sam"). The app offers `Who's on the board?` once per session; it is optional.

### 9.2 When the display is stale or the connection is lost

One rule, the same on every screen, carried over from the built-in page:

> **A control that acts on what the screen shows is off while the screen is not live. A
> control that makes the station safe stays on, and says the display is not live.**

| Control | While NOT LIVE |
|---|---|
| Skip this, Play now, Start next, hot buttons and carts, Wait/Go on, Publish, Reload | **Off.** A line says why: `Not connected: these are off until the live display is back.` |
| **Stop** | **On.** Its sentence adds: `The display is not live. Aired will still be asked to stop the station.` |
| **Back to log**, **Let Aired take over** | **On**, with the same added line. |
| Phone: **Mute** | **On** (it acts on the phone itself). |
| Phone: **Start break** | **Off.** |
| Phone: **Back to the station** | **On.** If it cannot be delivered, hanging up the audio has the same effect (a dropped phone returns the station to the log). |
| Looking (log, what aired, alarms) | Stays readable, greyed, headed `as of 3:13:52 pm`. |

- A question left open follows the display: if the screen stops being live while "Skip?" is
  showing, the question changes to `Not sent: the display is not live.`
- Controls come back by themselves when the live status does. Nothing is queued: **a command
  that could not be sent is never sent later on its own.** The person presses again.
- "Not live" is decided in one place in the app (section 11.4) and every screen obeys it.

### 9.3 Double taps, slow answers and two people at once

- **Every press gets its own `request_id`, made at the moment of the press.** A retry of that
  press reuses it, so Aired carries it out once however many times it arrives.
- **A button is off from the press until Aired answers** (or 10 seconds pass).
- **Every on-air command names the item it means** (`item_id` and `log_date`), as Skip does
  today. Start next names the item it expects to start; Play now names its item. If the
  station has moved on, Aired does nothing and says so: `"Blue Sky Morning" is no longer on
  air, so nothing was skipped.` The new on-air commands in section 12 must follow this rule.
- **Skip does not re-arm until the screen has seen the result**: after a skip is accepted the
  button stays off until the status shows a different item on air (or 2 seconds pass). Two
  fast taps skip one song, not two.
- **Two screens, same moment**: both name the same item; the first wins, the second gets
  Aired's "no longer on air" sentence. No extra locking is needed.
- **No answer within 10 seconds**: `Aired did not answer, so it may not have been done.` with
  **Try again**, which resends the same `request_id` (answered "this had been done already"
  if it had). After Aired says it was busy and did nothing, **Try again** uses a new id.
  This is the built-in page's behaviour, kept exactly.
- **A hold-to-confirm cannot be triggered by a second finger, a palm or a key repeat**: it
  needs one pointer held inside the button for the full time; sliding off cancels.
- **Hot buttons** carry a `request_id` too, and a second tap on a playing cart means "stop
  this cart", so a nervous double tap gives a blip, not two overlapping jingles.

### 9.4 Roles: who may do what

What a screen may do is a set of **rights**, kept by Aired and checked by Aired on every
request. The app hides what a screen may not do, but hiding is a courtesy; the refusal is
Aired's.

| Right | Allows |
|---|---|
| `look` | Status, log, what aired, alarms, library search. |
| `air` | Skip, Play now, Start next, Stop, Back to log, hot buttons, live assist on/off, mark an alarm seen, answer an assistant's on-air request. |
| `log` | Publish and go back to versions of logs not yet on air; edit hot buttons. |
| `remote` | Open a phone remote, go live, start breaks, hand back. Sees only what the remote screens show. |
| `admin` | Settings, sound outputs, pair and remove screens, the assistant's switches. |

Ready-made sets offered when pairing:

| Offered as | Rights | For |
|---|---|---|
| **Look only** | `look` | Wall screen, owner's glance, a guest. |
| **Board operator** | `look`, `air` | Volunteer, live assist operator. |
| **Programme director** | `look`, `air`, `log` | Editing logs; may also run the board. |
| **Remote talent** | `remote` | Talent's phone. Can be limited to dates. |
| **Station manager** | all | Owner, engineer. |

Rights are per station: one phone can be Station manager of one station and Look only on
another.

An **assistant** (AI) is not a role a person holds. It has its own kind of token with the
three access levels in section 14, and no token of that kind can ever send Stop, hold `admin`,
or answer an on-air request.

**Mapped to the API's token model.** Today: one token, full access, in a folder emptied at
reboot. To be added on the Rust side (section 12): a list of paired screens, each with its own
token, name and rights per station; pairing by short code; every route checks the right it
needs; `who` in the audit comes from the token, not from what the client claims; the list is
kept somewhere that survives a reboot. The first token (the station PC's own) remains and is
Station manager.

---

## 10. Simple mode and Full mode

**Simple** is what every screen opens in. The station "just runs", with **five controls**:

```
+--------------------------------------------------------------------------+
| WXYZ-FM                 ● LIVE                              3:14:07 pm   |
+--------------------------------------------------------------------------+
|   ✔  EVERYTHING IS FINE                                                   |
|                                                                           |
|   ON AIR   Blue Sky Morning                                               |
|            The Harbour Lights                    2:07 left                |
|   NEXT     Station ID, then Take It Slow                                  |
|   Level    OK                                                             |
+--------------------------------------------------------------------------+
| [ SKIP THIS ]  [ PLAY A MESSAGE ]  [ WHAT'S WRONG? ]                      |
| [ STOP ]       [ BACK TO LOG ]                                            |
+--------------------------------------------------------------------------+
```

1. **SKIP THIS** — asks once, naming the song.
2. **PLAY A MESSAGE** — opens the hot buttons (hidden if the station has none).
3. **WHAT'S WRONG?** — alarms in three sentences. When nothing is wrong it reads
   **EVERYTHING IS FINE** and opens a page that says so and shows the last few things that
   aired.
4. **STOP** — hold; says what will happen.
5. **BACK TO LOG** — lit only when it would do something.

The top line is a plain sentence about the station: `EVERYTHING IS FINE`, `AIRED IS HANDLING
A PROBLEM — nothing for you to do`, or `THIS NEEDS YOU: <what to do>`. It is made from the
alarms' "what you should do" sentences: if every active alarm says "nothing", it is the
second; if any asks for action, the third.

**Full** is everything in section 8. To get there: **Menu → Show more controls**. It is a
per-screen choice, remembered, with no password, because the rights already limit what a
screen can do. A manager can pin a screen to Simple (**Keep this screen simple**) so a shared
studio tablet stays that way.

Full mode is never needed to get on air. First-run (8.9) asks for the station's name, its
music, its sound output, and nothing else that is required. Everything in Settings has a
default that works.

---

## 11. Connection

### 11.1 On the station PC and the LAN

- **On the station PC**: straight to the control API on `127.0.0.1`. No internet, no relay,
  no pairing code.
- **On the LAN**: straight to the station PC's IP address, after pairing. This needs "Allow
  screens on this network" (first-run step 5). It is plain HTTP: anyone on that network who
  captured the traffic could steal a screen's token. That is the existing, documented
  limit of the API ("only on a network you trust"); encrypting LAN traffic is listed under
  Claude's calls as not in this project.
- The app connects by IP address, because the API refuses names by design.
- Live status over the WebSocket; everything else by ordinary requests. The API allows 8 live
  connections per station, so the app opens **one** per station per screen and shares it.
- The app never polls faster than the API intends: what aired every 15 s (as the page does),
  the log when its version changes.

### 11.2 From elsewhere: what this design expects from the relay (Projects 2 and 6)

The app must be able to treat the relay as "the same API, further away". The interface it
expects:

1. **Pairing code.** The person types a short code from aired.com (or signs in to an Aired
   account; Project 2 decides which, the app supports "something that ends in a device
   token"). The app receives a device token and the list of stations it may reach, with
   rights for each.
2. **Relayed requests.** The same routes and the same JSON as the local API, under one
   secure (HTTPS) address per station PC, for example
   `https://<relay>/pc/<pc-id>/api/v1/stations/<id>/status`. The relay adds nothing to and
   removes nothing from the answers.
3. **Relayed live status.** The same WebSocket messages over a secure WebSocket. Over the
   relay the app asks for **one status a second, in a short form** (section 12), not four:
   four a second is about 30 MB an hour on a phone plan; one short one a second is under
   2 MB.
4. **"Is the station PC connected?"** The relay must tell the app the difference between
   "your phone has no internet" and "the station PC is not connected to aired.com", and
   since when. The two need different words on screen.
5. **Fleet summary.** One request that returns the overview row (8.8) for every station the
   account can see, with how old each is.
6. **Push messages** to a phone when the app is closed: urgent alarms and the assistant's
   on-air requests. Sent by the cloud (Project 2); the app registers the phone for them.
7. **The same safety on the far side.** `request_id` and "name the item" pass through
   untouched. The relay never retries a command by itself.

**Latency budget** (what the app is designed around; Project 2/6 to confirm):

| Step | Budget |
|---|---|
| Live status, station PC to phone | usually under 1 s old on arrival |
| A command, phone to Aired's answer | under 1 s usually; under 2 s 95 times in 100 |
| Then heard on air | 0.5 s more (the engine's existing promise) |
| The app gives up on a command | 10 s (as today) |

If the app measures the round trip at over 1.5 s it says so beside the controls: `Slow
connection: buttons take about 2 seconds.` It does not switch them off for slowness alone.

### 11.3 What this design expects from Project 6 for the phone remote

Named so both designs can be checked against each other. None of the audio is designed here.

**In the app: one object, supplied by Project 6 as a Flutter package** (called here
`RemoteAudio`):

- `connect(station, credentials)` and `disconnect()`.
- A state the screens follow: `idle`, `connecting`, `ready` (linked and checked, not on air),
  `reconnecting`, `lost` (with a reason in plain words), `interrupted` (a phone call or
  another app took the microphone).
- Whether the link is `direct` or `relayed`.
- Live figures, at least 5 times a second: microphone level, return (station) level.
- A quality word source: delay in ms and loss, which the app turns into GOOD / FAIR / POOR
  using thresholds Project 6 gives.
- `setMuted(true/false)`, taking effect on the phone at once, with no network needed.
- `setReturnVolume()` and return on/off.
- It keeps running with the screen locked and the app in the background, and provides the
  lasting notification with Mute.

**On the control API (built by Project 6, same rules as every other route):**

- Open a remote session for a station (right: `remote`) → a session id and whatever the audio
  package needs to connect.
- In the status: `remotes`: who, state (`ready`, `on_air`, `in_break`, `lost`), since when,
  level. This is how the studio's board shows the blue `REMOTE ON AIR — Sam (phone)` band and
  how the phone knows what the station thinks.
- Commands, each with `request_id` and naming the session: `remote_go_live` (now, or after
  the item on air), `remote_start_break` (naming the break it expects), `remote_hand_back`.
- The decided behaviour: **a dropped phone sends the station straight back to the log**, and
  a fixed-time item takes the air from a remote on time. The status must say when either
  happened so the phone and the studio can show it.
- A studio operator with `air` can take a remote off air from the board (**END REMOTE**,
  hold). Project 6 confirms.

**Budgets the screens assume:** level figures under 0.3 s old; Mute silent at the station
within 0.3 s; the station back on its log within 2 s of a drop being noticed. If Project 6's
numbers differ, the wording on the screens changes, not the layout.

### 11.4 What the app shows at each level of staleness

"Age" is how old the app's picture is: time since the last status arrived, plus the age Aired
stamped on it. It is measured with the device's stopwatch-style clock, never by comparing
wall clocks, so a phone with the wrong time cannot fool it.

| Level | When | Mark | What the screen does |
|---|---|---|---|
| **Live** | under 1.5 s | `● LIVE` | Everything on. Meters move. |
| **Slow** | 1.5 to 3 s | `◐ SLOW` | Still treated as live. Meters fade to their last value and say `(slow)`. Controls on. |
| **Not live** | over 3 s, or no connection | `○ NOT LIVE` + amber band | Everything greyed and headed `as of <time>`. On-air controls off; Stop and Back to log on, with the warning line (9.2). Countdowns stop and show the time they were last right. |
| **Long gone** | over 60 s | same, plus a reason | Progress bars, countdowns and meters are removed, not frozen (a frozen countdown looks alive). The band says which of these it is: `This device has no network`; `Can't reach the station PC at 192.168.1.5`; `The station PC is not connected to aired.com (since 2:58 pm)`; `Aired is not sending live status`. Offers **Try now**. On the station PC itself it adds: `If you can hear the station, it is still playing. Open the safe board: http://127.0.0.1:8787/` |
| **Starting** | connected, no status yet | amber band | `Aired is starting…` On-air controls off. |
| **Signed out** | the token was refused | full screen | `This screen is no longer paired with WXYZ-FM.` **Pair again**. |

3 seconds is the same line the API and the built-in page already draw. The app reconnects by
itself: after 1 s, then more slowly, up to every 10 s, as the page does.

The band always carries the sentence `Losing this screen does not stop the station.` People
unplug things when a screen looks dead; this line is there to stop them.

---

## 12. API additions needed from the Rust side

The existing routes are used as they are. Everything below is **new**. "Who builds" names the
team: **Station** = `aired-station` (the supervisor and its API); **Engine** = the rendering
engines and what they read; **Library** = `aired-library`; **Assistant** = the MCP server and
access levels (the next engine plan); **Cloud** = Project 2; **Live** = Project 6.

Rules for every new route and command, taken from the ones that exist:

- A command that changes what is on air takes `request_id`, takes the item it means, does
  nothing and says so if that item is no longer the one, requires `reason`, and is audited.
- Errors are `{"error": "<plain words>"}`, written to be shown to a person as they are.
- Additions to the status only ever add fields. A client must ignore fields it does not know.
- A capability list (below) tells the app what this Aired can do, so the app hides what is
  not built yet instead of showing buttons that fail.

**A. Identity, rights and pairing — Station**

| Route | Purpose |
|---|---|
| `GET /api/v1/me` | Who this token is: screen name, rights per station, and `capabilities` (for example `roles`, `live_assist`, `carts`, `library`, `log_edit`, `assistant`, `remotes`). |
| `POST /api/v1/pairing` | (admin) Make a one-use code, good for 5 minutes, for a named set of rights. |
| `POST /api/v1/pairing/claim` | (no token) Code and a screen name in; a new token out. Few tries allowed, then the code is dead. |
| `GET /api/v1/screens`, `DELETE /api/v1/screens/<id>`, `PUT /api/v1/screens/<id>` | (admin) List, remove, change rights. Removing takes effect at once, including open live connections. |
| (change) every route | Checks the right it needs; 403 with a sentence when the screen may not. `who` in the audit comes from the token. |
| (change) token storage | Paired screens are kept where a reboot does not wipe them. (`station.md` already flags this for the next plan.) |
| (change) station PC's own app | A way for the installed app on the same PC to get the local token without a person copying it (my call: it reads the token file as the same user). |

**B. Serving the app's browser build — Station**

| Route | Purpose |
|---|---|
| `GET /app/…` | Serves the files of the app's browser build from a folder beside the supervisor, with a strict rule that it loads nothing from anywhere else. The existing page at `/` is unchanged. |

**C. Overview and lighter live status — Station**

| Route | Purpose |
|---|---|
| `GET /api/v1/overview` | One short row per station on this PC (state word, title on air, worst alarm, age) in one request, for 8.8. |
| `GET /api/v1/stations/<id>/events?rate=1&short=1` | The live status once a second in a short form (no engine or clock detail), for relayed and phone use. Default stays four a second, full. |
| (change) status | Adds `mode` (`auto`/`assist`), `waiting` (since when, and when Aired will start it itself), `carts` playing, `remotes`, `approvals` waiting, and the station's `log_version` for today, so a screen knows when to re-read the log. |

**D. Alarms in three sentences — Station**

| Route | Purpose |
|---|---|
| (change) every alarm | Besides `text`, three fields: `what` (what happened), `doing` (what Aired is doing), `action` (what you should do, or "Nothing."), and `needs_person` true/false. Written once on the Rust side for every alarm in `station.md`'s table. |
| `POST /api/v1/stations/<id>/alarms/seen` | Mark an alarm seen, with who. Shown to other screens; clears nothing. |
| `GET/PUT /api/v1/stations/<id>/contact` | The "who to call" name and number. |

**E. Saving and checking logs — Station (with Engine's planner, which exists)**

| Route | Purpose |
|---|---|
| (change) `GET …/log?date=` | Also returns the `version`, every field of each item needed to edit it (`audio`, `segue`, `droppable`, `hour`, `break_id`), each item's length, and which items are in the stretch on air and when that stretch ends. |
| `POST …/log/check?date=` | A dry run. A whole day's log in; errors in plain words and the planned times out. Publishes nothing. |
| `PUT …/log?date=` | A whole day's log, the `base_version` it was edited from, and a reason. Refused (409) with who and when if a newer version exists. Otherwise written to `logs/<date>.json` and published by the existing rules. The answer says the new version and **when it takes over**. Needs a larger body limit than today's 64 KB on this route only (my call: 2 MB). |
| `GET …/log/versions?date=` and `GET …/log?date=&version=N` | The day's versions with who, when, why; and any one of them, for "Go back to this version". |

**F. Live assist — Engine (the large one), wired by Station**

| Command or change | Purpose |
|---|---|
| `set_mode` `auto` / `assist` | Turn live assist on or off for a station. |
| log item field `after`: `go_on` / `wait` | "Segue or stop" per item. In `auto` mode `wait` is ignored. |
| `set_after` (item, `go_on`/`wait`) | Flip it for an item of the stretch on air without publishing a log. |
| `start_next` (naming the item expected) | Start the waiting item. |
| auto-start | If the station has waited the set time (default 10 s), the engines start the item themselves and an alarm says so. |
| `play_next` (a library file) | Put a file after the item on air, in the stretch on air. |
| `remove_coming` (item) | Take a not-yet-started item out of the stretch on air. |

These change what both engines render, so they must be decided the same way by both, like
skips are today. This is real engine work and needs its own plan; the app only needs the
contract.

**G. Hot buttons / carts — Live (the audio), Station (the list)**

| Route or command | Purpose |
|---|---|
| `GET/PUT /api/v1/stations/<id>/carts` | The hot buttons: name, file, page, position, symbol. |
| `cart_play` (cart, `request_id`), `cart_stop` (cart), `carts_stop_all` | Play through the live audio path, heard at once. |
| status `carts` | Which are playing and time left. |

Carts were decided (2026-12-04) to use the live path, which Project 6 builds. Project 4's
order comes first, so either a first, small piece of the live path is built early for carts,
or the cart wall ships dark until Project 6. That is a sequencing choice for Chris's plan,
noted under Claude's calls.

**H. Library — Library (the search), Station (the routes)**

| Route | Purpose |
|---|---|
| `GET …/library?q=&kind=&limit=&after=` | Search. Returns id, title, artist, kind, length, intro, usable or why not, last aired. |
| `GET …/library/<file>/audio` | The audio for audition, with jumping around supported. On the LAN, Aired's own copy as it is. With `?small=1`, a small compressed copy for phones over the relay (Library builds this; an Opus encoder is already among Aired's approved libraries). |

**I. Setup — Station / installer**

| Route | Purpose |
|---|---|
| `GET /api/v1/setup` | What first-run still needs. |
| `GET /api/v1/sound-outputs`, `POST /api/v1/sound-outputs/test` | List devices; play a test tone on one that is not on air. |
| `GET/PUT /api/v1/settings` | Read and change settings, each marked with whether it needs a restart. Secrets are never returned. |
| `POST /api/v1/stations` | Create a station from first-run's answers. |

**J. Assistant — Assistant team (the next engine plan and Project 7)**

| Route | Purpose |
|---|---|
| `GET …/assistant` | Whether an assistant is connected, and whether on-air requests are switched on. |
| `POST …/assistant/messages`, `GET …/assistant/messages` | Send a question; read the conversation, including what the assistant did and why. |
| status `approvals`, `GET …/approvals` | On-air requests waiting for a person: what, on which item, why, and when it lapses. |
| `POST …/approvals/<id>` | **Allow** or **Refuse** (right: `air`; never an assistant token). The first answer wins. It lapses by itself, and is void if its item is no longer on air. |

**K. From the cloud and the live project** — section 11.2 (Cloud) and 11.3 (Live).

### The contract and the mock server

- **The contract** is one document, `aired/docs/api/control-api-v2.md`, plus a folder of
  example messages, `aired/api-examples/` (one JSON file per answer and per situation:
  on air, fallback, stopped, waiting, an alarm of each kind, each refusal). It is written
  first. The Rust tests check that Aired's real answers have the shape of the examples; the
  app's tests read the same files. Neither side can drift without a test failing.
- **The mock server** (my call: written in Rust as `aired/crates/aired-mock`, on top of the
  real API server). `aired-station`'s API already talks to the station through a small
  interface (`Backend`), with the supervisor as one implementation. The mock is a second
  implementation: a pretend station with a scripted day. So the mock shares the real
  server's limits, refusals, token check and JSON, and cannot answer differently from the
  real thing.
  - It needs no sound card, no library and no engine.
  - It runs **scenarios**: a normal day; fallback; stopped; an alarm of each kind; Aired
    starting; status going stale; the connection dropping; the token changing; a slow link;
    two stations; a log refused; someone else publishing first; a remote going live and
    dropping (with a fake audio object on the app side).
  - It has its own page, `/mock`, with buttons like **Make it go silent** and **Drop the
    connection**, so a person can try the app's behaviour by hand.
  - It serves the app's browser build at `/app/`, like the real supervisor will.
  - It cross-builds for Windows from Linux by the method already in
    `aired/docs/engine/building.md`, so the owner can run it on his PC with nothing
    installed.
  - First step for the Station team is therefore small and comes first: add the new routes
    to the API as stubs that answer "not built yet", so the mock can fill them in.

---

## 13. Technology

**Flutter**, as decided. How the app is organised (habits from the owner's existing Flutter
app, **with no code or assets copied from it**):

- One Flutter project, `aired/app/`. Routing with one "shell" per kind of user, chosen from
  what the token may do (as the existing app chooses a shell by account type).
- "Providers" (small objects that hold state and tell screens when it changes) per feature;
  a screen never talks to the network directly.
- Secrets (tokens) in the device's secure storage.
- No screen may act until the connection layer says the session is good. The existing app
  learned this the hard way ("all screens must gate on session verified"); here it is the
  staleness rule of 9.2 and it lives in one place.
- Things the existing app does that this one must **not**: no "show it as done before the
  server answers" for anything on air (Aired's answer is the truth); and tests are required
  from the first commit (the existing app has none).
- All words in one file, so the wording can be reviewed by the owner and translated later.
- As few third-party packages as will do the job.

### What can be built and tested where

| Work | On the build server (Linux, no display) | Needs the owner's PC / phone |
|---|---|---|
| Unit tests (connection rules, staleness, request ids, drafts) | **Yes** | |
| Widget tests (every screen driven by fake data, taps and holds checked) | **Yes** — Flutter's test runner needs no display | |
| Golden tests (a picture of each screen compared with an approved picture) | **Yes** | The owner approves the pictures once |
| Browser build of the app | **Yes** | |
| App against the mock server, end to end, in the server's existing headless browser | **Yes**, on `127.0.0.1` only | |
| Mock server for Windows | **Yes**, cross-built by the engine's documented method (its two tools may need installing again; see Downloads) | Run by double-click |
| Windows desktop app | No | **A Windows PC** with Flutter and Microsoft's C++ build tools |
| Android app | Possible, but heavy; **not on a production machine** (my call) | A PC with Android's build tools; any Android phone |
| iPhone app | No | **A Mac with Xcode**, an Apple Developer account, an iPhone |
| Mac desktop app | No | A Mac |
| Linux desktop app | Not until its licence question is answered (below) | |
| Touch feel, readability at 2 m, a dark studio, a slow tablet | No | Real devices |
| Microphone, background running, lock screen, phone-call interruption | No | Real phones (with Project 6) |

Care on the build server, because it runs another system's production: Flutter goes in a
folder under the home directory (not `/tmp`, which is emptied at reboot), nothing is installed
system-wide, tests run at low priority on a few cores, and the mock listens on `127.0.0.1`
only.

### Downloads Chris must approve

Nothing below has been downloaded. Licences are as Claude knows them; **before first use the
builder must read each package's own licence file and generate a licence list by script, as
the Rust side does (`docs/engine/dependency-licences.md`), including everything each package
pulls in.** Anything outside the accepted list stops and comes back to Chris.

**1. To build and test on the build server (needed for the first slice)**

| What | Why | Licence | Size, roughly |
|---|---|---|---|
| Flutter SDK, current stable, version pinned in the repo (includes the Dart language) | Builds and tests the app | BSD-3-Clause (its bundled parts are permissive: Skia BSD-3, ICU Unicode licence, and others; Flutter lists them all) | 1.5 to 3 GB on disk with its caches |
| Dart packages, fetched by Flutter from pub.dev: | | | a few MB each |
| – `flutter_riverpod` | State ("providers") | MIT | |
| – `go_router` | Moving between screens | BSD-3-Clause | |
| – `http` | Requests to the API | BSD-3-Clause | |
| – `web_socket_channel` | Live status | BSD-3-Clause | |
| – `flutter_secure_storage` | Keeping tokens safe | BSD-3-Clause | |
| – `shared_preferences` | Remembering per-screen choices | BSD-3-Clause | |
| – `path_provider` | Where to keep drafts | BSD-3-Clause | |
| – `wakelock_plus` | Keeping a studio screen awake | BSD-3-Clause | |
| – `intl` | Times and dates | BSD-3-Clause | |
| – `audioplayers` | Audition on the device | MIT | |
| – `flutter_local_notifications` | The "you are live" and alarm notices | BSD-3-Clause | |
| – `flutter_lints`, `mocktail` (testing only, not shipped) | Checks and test doubles | BSD-3-Clause, MIT | |
| Fonts: Roboto and Roboto Mono, bundled in the app | The app must not fetch fonts from the internet | Apache-2.0 for the classic files (to verify; newer releases use the SIL Open Font Licence, a font licence that is not on the accepted list: ask before using those) | under 1 MB |
| Icons: Material Icons (come with Flutter) | Symbols on buttons | Apache-2.0 | 0 |

Already on the server, no download: a headless browser (Chromium, for the end-to-end check)
and Rust.

One more, for the first slice's Windows mock: the engine's documented way of cross-building
for Windows from Linux (`docs/engine/building.md`) uses **zig** and **cargo-zigbuild** (both
MIT). Neither was found on the server's program path on 2026-12-11, so they may need
installing again (in the home folder). If Chris would rather not, the mock is built on his
Windows PC instead, which then needs Rust there.

**2. To build the installed apps (not on the build server)**

| What | Where | Licence / terms |
|---|---|---|
| Flutter SDK (same version) | Owner's Windows PC, or a build PC | BSD-3-Clause |
| Visual Studio Build Tools, "Desktop development with C++" | Windows PC | Microsoft's terms (a build tool; not shipped). Already listed as needed for the native Windows engine build. |
| Android SDK, build tools and a Java 17 kit | Build PC | Google's SDK terms (not open source; a build tool) and, for Java, OpenJDK (GPL with the Classpath exception: a tool that is run, not shipped). **Needs a plain yes.** |
| Xcode, CocoaPods | A Mac | Apple's terms; CocoaPods MIT |
| Apple Developer Program | — | About US$99 a year; required to put the app on any iPhone |
| Google Play developer account (optional) | — | One-off fee; only if the Android app goes on the Play shop rather than being installed from a file |

**3. Things looked at and deliberately not chosen, for licence reasons**

- A camera QR-code scanner for pairing: the usual Flutter package uses a closed Google
  library on Android. Pairing is by typed code instead.
- Media players built on `libmpv` (GPL/LGPL): not used. `audioplayers` uses each system's own
  player.
- **Linux desktop app**: Flutter's Linux desktop builds link the GTK toolkit, which is LGPL
  (not on the accepted list), and `audioplayers` on Linux uses GStreamer (LGPL). Both are
  libraries the user's system already has, not something Aired would ship, but that is a
  ruling for Chris. **Until he rules, Linux users use the browser build**, which needs
  neither.
- Code generators for data models: not used; models are written by hand to keep downloads
  and build steps few.

**4. Not ours to download here:** whatever the phone-remote audio needs is Project 6's list.

---

## 14. AI in the app

Aired does not run or pay for an AI; a station connects its own (decided). When one is
connected, an assistant appears in the app. When none is, nothing in the app is broken or
missing: every answer below has a non-AI screen too.

**Where it appears**

- **Ask**: a button on every screen (a tab on a phone). Opens a conversation.
  Starter questions are shown as buttons: **What's wrong?**, **What aired at…?**, **What's
  coming up?**, **Build me an hour of…**
- **Ask about this** on an alarm card: asks with that alarm already attached.
- **Build this hour…** in the log editor: the assistant fills a **draft**.
- With no assistant connected, **Ask** offers the first three starters and answers them by
  opening the right screen (Alarms; What aired at that time; the Log). **Build me an hour**
  reads `Connect an assistant in Settings to use this.`

**The three access levels, the same as the MCP design**

| Level | What the assistant may do | How it looks in the app |
|---|---|---|
| **1. Read** — always | Status, alarms, log, what aired, library | It answers. Each answer shows what it looked at (`Looked at: what aired, 3:00 to 3:30 pm`), with a link to that screen so a person can check. |
| **2. Change what has not aired** — allowed, with a reason | Draft and publish changes to hours not on air | Inside the editor it only fills the draft, and the person publishes as usual. Asked from **Ask**, it may publish itself; the app then shows a notice on the board and log: `The assistant changed Fri 4 pm (version 5): "<its reason>".` **See changes** / **Undo** (go back a version). Every such change is in Versions with its reason. |
| **3. On air** — off unless a station manager switches it on, and then **a person confirms each one** | Skip, Play now, Start next, Back to log | An on-air request (below). Never carried out without a person's Allow. |
| **Never** | **Stop**, or anything that makes the station silent; settings; pairing; rights; answering its own request | Not offered to the assistant at all. If asked, it says: `I can't stop a station. Press and hold STOP on the board.` |

These limits are enforced by Aired (the assistant's token simply cannot do these things), not
by the app or by trusting the AI. The app is only the place where they are visible.

**How the person-confirms prompt appears on a phone**

```
+----------------------------------+
| THE ASSISTANT IS ASKING          |
| WXYZ-FM                          |
+----------------------------------+
| It wants to:                     |
|   SKIP  "Blue Sky Morning"       |
|   (on air now, 2:07 left)        |
|                                  |
| Why: "This song is on the        |
|  do-not-play list for today."    |
|                                  |
| Asked by: Sam, from Ask          |
| Lapses in 0:42                   |
+----------------------------------+
| [   HOLD TO ALLOW   ]            |
| [        NO         ]            |
+----------------------------------+
```

- Full screen, over whatever was open. It names the action, **the exact item**, the reason,
  who asked the assistant, and a countdown.
- **HOLD TO ALLOW** (one second) and **NO** (one tap; the safe direction never needs a hold).
- It goes to every open screen with the `air` right; the first answer wins and the others
  show `Sam allowed it` / `Sam said no`. When the app is closed it arrives as a push message
  (Project 2), and opening it shows this same screen. Allowing is never possible from the
  notification itself.
- It lapses after 60 seconds, or at once if the item is no longer on air: `This no longer
  applies. Nothing was done.` Lapsing is the same as No.
- While the display is not live the Allow button is off, by the rule in 9.2.
- While on-air requests are switched on, the board carries a steady mark: `Assistant may ask
  to act on air`.

**Safety of the conversation itself**

- Song titles, alarm text and log contents are shown to the assistant as data. Whatever a
  title says, it cannot grant the assistant a level it does not have, because the levels are
  in the token.
- The assistant's answers are shown as plain text. It cannot draw buttons. The only controls
  that come from it are the ones this design defines (Undo, See changes, Allow, No).
- Everything it does is in the audit with `assistant` as the source and its reason.

---

## 15. Accessibility and studio conditions

Requirements, each checkable in a test or on a device:

- **Targets**: on-air controls at least 64 points square on studio layouts and 56 on phones,
  with at least 12 points between them. Stop is never next to Skip without a gap.
- **Readable at 2 m**: on Wide and Wall layouts the title on air and the countdown are each
  at least one fifteenth of the screen's height. State words (ON AIR, FALLBACK) are in
  capitals and at least half that.
- **Dark studio**: dark theme by default; no large white areas; nothing flashes. An urgent
  alarm is a steady band, with at most one slow pulse on arrival. A **daylight** theme (very
  high contrast, light) for phones outdoors.
- **Contrast**: main text at least 7 to 1 against its background; everything else at least
  4.5 to 1.
- **Colour is never the only signal.** Every state has a word and a shape (`●`, `◐`, `○`,
  `▲`, `✕`, `✔`) as well as a colour. Meters show a figure and a word. Kinds of log item are
  words. Golden tests are also run in greyscale to prove the screens still read.
- **Keyboard**: every control reachable and usable by keyboard with a clear focus mark.
  Single-key shortcuts for on-air actions exist for live assist (for example Space for Start
  next, F1 to F12 for carts) but are **off until switched on** for that screen, and there is
  never a single key for Stop. A cat on a keyboard must not be able to take a station off
  the air.
- **Touch**: no action needs a double tap, long press menu, swipe or two fingers, except the
  deliberate hold-to-confirm. Drag-to-reorder always has a button alternative.
- **Screen readers**: every control and state labelled; alarms announced when they change;
  meters have text values. The existing page does this; the app keeps it.
- **Text size**: follows the device's setting up to double size without losing controls.
- **Reduced motion**: honoured; the only motion that remains is the progress bar and meters.
- **A slow tablet** (a budget Android tablet several years old is the test device): opens to
  a live board in under 4 seconds; meters update at 10 a second at most and drop to 4 on a
  slow device; long lists draw only what is visible; nothing on the board waits for a
  picture or font to download.
- **Always on**: the board can keep the screen awake. Nothing on it stays in exactly one
  place at full brightness for hours (the clock ticks, bars move) to limit screen burn.
- **Sound**: none by default (8.7). Audition never on a station output (8.5).
- **Words**: plain, short, the same word for the same thing everywhere ("log", not "log /
  schedule / playlist"; "Back to log", not "resume"). The owner reviews the word list.

---

## 16. Build breakdown for an agent team

Each track owns its own folders and touches no one else's. Shared things (the contract, the
word list, the shell) each have exactly one owner.

| Track | Owns | Can prove without hardware |
|---|---|---|
| **0. Contract** (first; one agent) | `aired/docs/api/control-api-v2.md`, `aired/api-examples/` | Reviewed by both sides before anything else starts. |
| **R1. Station API** (Rust) | `aired/crates/aired-station/**` | Route stubs first. Then roles and pairing, `/app/` serving, overview, three-sentence alarms, log check/save/versions: all by the crate's existing style of tests against the examples. |
| **R2. Mock server** (Rust) | `aired/crates/aired-mock/**` | Every scenario answers like the examples; cross-build for Windows. |
| **R3. Engine: live assist** (Rust; its own plan) | `aired-render`, `aired-engine`, the commands they read | Both engines agree block for block in assist mode; auto-start; nothing lost at a fixed-time item. |
| **R4. Library API** (Rust) | `aired/crates/aired-library/**` (functions only; R1 wires the routes) | Search results and audition audio from generated test content. |
| **A1. App core** | `aired/app/lib/core/`, `test/core/` | The API client, the models (read from the examples), the one staleness state machine, the command sender (request ids, retries, re-arming), pairing storage, drafts. Unit tests for every row of the tables in 9.2, 9.3 and 11.4. |
| **A2. Look and parts** | `aired/app/lib/ui/`, the word list `lib/words/` | Theme, big button, hold-to-confirm, meter, alarm card, bands. Golden pictures in dark, light, daylight, greyscale, double text size. |
| **A3. Board, Simple mode, alarms, what aired** | `lib/features/board/`, `alarms/`, `aired/` | Widget tests against fake data for every headline state and every staleness level. |
| **A4. Live assist and carts** | `lib/features/assist/` | Widget tests; waiting countdown; cart second-tap. |
| **A5. Log and library** | `lib/features/log/`, `library/` | Draft, undo, check, publish, "someone else published", versions; audition refusing a station's device. |
| **A6. Stations, settings, pairing, first run** | `lib/features/stations/`, `settings/`, `setup/` | Whole first-run and pairing flows against the mock. |
| **A7. Phone remote screens** | `lib/features/remote/` | Every state of 8.11 against a fake `RemoteAudio` and the mock: ready, live, break, drop, reconnect-without-going-live, control lost while audio up. |
| **A8. Assistant and approvals** | `lib/features/assistant/` | Scripted assistant in the mock; approval lapse, first-answer-wins, void when the item changes. |
| **A9. Shell and builds** (one owner) | `lib/app.dart`, routes, `android/ ios/ windows/ macos/ web/`, build scripts, the licence-list script | Browser build; end-to-end run in the headless browser against the mock. |

**Order**

1. Track 0, then its review.
2. In parallel: R1 (stubs first), R2, A1, A2.
3. **First slice** (below): A3 with A9's browser build, on R2.
4. In parallel: A4, A5, A6, A7, A8 on the app side; R1's real routes, R3, R4 on the Rust side.
   App tracks need only the mock, so none waits for Rust.
5. As each Rust piece lands, that feature's end-to-end tests are pointed at a real
   `aired-station` with the null sound backend (as the engine's own proof run does).
6. Last, on real devices: the Windows app, then Android, then iPhone; studio readability;
   the phone remote with Project 6's audio.

**The first slice — something the owner can click on his own PC**

One zip file for Windows. He unzips it and double-clicks `aired-mock.exe`. A browser opens on
his own PC showing the real app's **board in Simple mode** running against a pretend station:
songs advancing, the countdown, the level, the five controls working with their real
confirmation rules. A second tab (`/mock`) has **Make it go silent**, **Stop the engines**,
**Drop the connection**, **Slow connection**, so he can watch the alarm in three sentences,
the NOT LIVE band, and the controls switching off and coming back. Nothing is installed on
his PC and no station or sound card is involved. It needs: track 0, the existing routes only
(no new Rust API), R2, A1, A2, A3, A9, and the Flutter download on the build server.

What it proves early, and cheaply: the wording, the size of things, the five controls, and
the safety rules, in the owner's hands, before the larger screens are built on top of them.

---

## 17. Left to the builder

- Exact sizes, spacing, colours and symbols, within section 15.
- The names and JSON shapes of the new routes and fields, within section 12 (track 0 writes
  them down; both sides review).
- How state is held inside the app, within "one staleness rule in one place" and "no screen
  talks to the network directly".
- How the mock scripts its day and scenarios.
- Which starter reasons are offered when publishing a log.
- The thresholds for QUIET / OK / TOO LOUD (starting from the built-in page's −18 and −6 dB).
- How drafts are stored on the device.
- Installer and code-signing details for each platform (with the station software's own).
- The order of screens inside tracks A4 to A8.

---

## 18. Claude's calls (each with the cost if it is wrong)

1. **Keep Flutter; keep the built-in page as a "safe board"; serve the app's browser build
   from the supervisor.** *If wrong:* if Flutter's browser build proves too heavy or awkward,
   the no-install route is weak and people must install the app; the installed apps are
   unaffected. If Flutter itself proves a poor fit, the screens are rewritten, but the
   contract, the mock, the safety rules and every sketch here survive, which is most of the
   thinking.
2. **Simple mode is the default on every screen, with five controls.** *If wrong:* experts
   tap once to leave it. Cheap.
3. **On-air buttons do not make the operator type a reason**; the app sends a fixed truthful
   one and offers a note. The built-in page makes people type. *If wrong:* the audit has
   less "why" for skips; switching typed reasons back on is a setting.
4. **Stop is a one-second hold, replacing the page's two questions.** *If wrong (too easy):*
   lengthen the hold or add a question; *(too slow in an emergency):* shorten it. A setting.
5. **In live assist, Aired starts the next item itself after 10 seconds of waiting.** *If
   wrong:* some operators want to hold a silence on purpose (a minute's silence). An admin
   can turn it off per station; the cost of the default being on is an occasional item
   starting before the operator was ready, against dead air if it were off.
6. **After a dropped remote reconnects, the talent must choose to go live again.** *If
   wrong:* a few seconds more of music after a blip. The other way risks private speech on
   air.
7. **Default "Go live after this song", not "now".** *If wrong:* one extra tap for talent who
   want "now".
8. **Rights are five simple flags per station, held by paired screens, not personal logins.**
   *If wrong:* a station that wants per-person accountability on a shared studio PC gets only
   the optional "Who's on the board?". Per-person accounts arrive with aired.com (Project 2)
   and can map onto the same five flags.
9. **Pairing by typed code and IP address; no QR scan, no automatic discovery.** *If wrong:*
   pairing is a little more typing. Both can be added later without changing anything else.
10. **LAN traffic stays plain HTTP in this project**, behind the existing "allow screens on
    this network" switch that is off by default. *If wrong:* on an untrusted network a token
    could be captured and used to control the station. The switch's wording says so; a
    station that cannot trust its LAN uses the relay (encrypted) instead. Encrypting the LAN
    properly is real work and deserves its own decision.
11. **The log editor saves whole days with a "which version did you start from" check**,
    rather than sending each small edit. *If wrong:* two people editing the same day at once
    get the "someone else published" screen more often than they would like.
12. **The hour on air is not editable in the editor**; changes there are on-air actions on
    the board. *If wrong:* nothing; this is the engine's rule made visible.
13. **Alarm wording (three sentences) is written on the Rust side.** *If wrong:* a wording
    fix needs a station update rather than an app update. In exchange every screen and every
    AI says the same thing.
14. **The mock server is Rust, built on the real API server.** *If wrong:* app agents depend
    on a Rust build to run their end-to-end tests (their unit and widget tests do not). The
    alternative, a mock written separately, is how mocks and reality drift.
15. **Audition is blocked on the station PC until a separate listening output is chosen.**
    *If wrong:* a small annoyance at a one-PC station. The other way risks audition on air.
16. **No alarm sound by default.** *If wrong:* someone not looking at the screen misses an
    alarm; push messages to phones (Project 2) are the real answer.
17. **Station-breaking settings are not available on a phone.** *If wrong:* an engineer away
    from the station must wait or use remote access to the PC.
18. **Carts depend on the live audio path.** Either a first small piece of it is built early,
    or the cart wall waits for Project 6. *If wrong (waiting):* live assist ships without hot
    buttons for a while, which makes it much less useful.
19. **Android builds are not done on the production build server.** *If wrong:* nothing
    breaks; it only means a build PC is needed sooner.
20. **Linux desktop app waits for a licence ruling; Linux uses the browser build.** *If
    wrong:* nothing is lost; the ruling can come any time.
21. **Level 2 assistant changes are published and then shown with Undo**, not held for
    approval, because the MCP design allows level 2 with a reason. *If wrong:* an unwanted
    change to a future hour stands until someone notices; it cannot affect the hour on air,
    and Undo is one tap.
22. **The in-app assistant talks through Aired on the station PC**, which holds the AI's key
    and enforces the levels, rather than each phone talking to an AI itself. *If wrong:*
    more for the assistant team to build; in exchange no phone ever holds the key or decides
    what the AI may do.

---

## 19. Needs Chris (only real blockers)

1. **Approve the downloads in section 13, part 1** (the Flutter SDK and the listed packages,
   on the build server, in the home folder, nothing system-wide). Without this no app code
   can be built or tested and the first slice cannot be made.
2. **Phones.** Which phones matter first: yours and your talent's, iPhone, Android or both?
   iPhone needs an **Apple Developer account for Aired** (about US$99 a year) and **a Mac**
   to build on; without both, no iPhone can run the app, not even for testing. Android needs
   neither.
3. **A machine for building the installed apps.** The Windows app and the Android app must be
   built somewhere other than the production build server. Is that your Windows workstation
   (Flutter, Microsoft's build tools and Android's tools installed there), or a separate
   build PC? This does not block the first slice, which runs in your browser.
4. **A yes or no on two licence questions:** using Google's Android build tools (closed
   terms, a tool only, nothing of it shipped), and a Linux desktop app that uses the
   system's own GTK (LGPL). Neither blocks the first slice.
5. **The order of live assist's engine work and of carts.** Live assist needs new engine
   behaviour (waiting for a person, section 12 F) and hot buttons need the first piece of the
   live audio path that Project 6 builds. Should those be pulled forward into Project 4's
   time, or should the board, log editor, overview and phone screens ship first and live
   assist follow? The screens can be built either way; what a station can do on day one
   differs.
