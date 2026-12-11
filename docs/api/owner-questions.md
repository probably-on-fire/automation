# Questions for the owner

Written 2026-12-11 for Chris, in plain words. Two teams wrote the rules for how Aired's
screens, the phone app and the live-audio parts talk to each other. Those rules are now
one agreed set. A few things in them are yours to decide.

For each question below you will find: what happens today if you say nothing, and what
changes if you say otherwise. **Nothing here stops the build.** Every question has a
working answer already chosen, and each one can be changed later by changing one setting
or one line. Part 3 is different: those are downloads, and the work that needs them does
wait for your yes.

---

## Part 1. Three choices about phone remotes

A "remote" here means a talent talking on air from their phone, away from the studio.

### 1. If the talent's phone connection drops for a moment, do they come back on air by themselves?

**What happens today.** If the phone's sound stops, the station is back on its own music
within half a second. If the phone's sound returns **within 5 seconds**, the talent is
put back on air automatically. If it takes longer than 5 seconds, the remote is over:
the talent sees "You are NOT on air" and someone has to put them back on air on purpose.

**Why it matters.** With an automatic return, a short Wi-Fi hiccup does not ruin a
ball game broadcast. The risk: for those few seconds the talent may think they are off
the air and say something they would not say on air, and then they are back on.
The phone does warn them ("If the connection returns in the next 4 seconds you are back
on air"), but they have to be looking at it.

**If you say otherwise.** The 5 seconds is a setting for each station, from 0 to 15.
Set to **0** it means "never back on air by itself": any hiccup ends the remote until a
person puts the talent back. You can choose a different number for all stations, or
make 0 the starting value so a station has to opt in to the automatic return.

Part of the same rule: if the **phone** cannot hear the station for that long, the phone
takes itself off the air and stops sending the microphone, so that "You are NOT on air"
is always true. Say so if you would rather it kept trying.

### 2. During a remote, does the 4:00 news still start at 4:00?

**What happens today.** It depends on how the remote was started.

- **Scheduled in the log** (the log says "remote from 7:00 to 9:30"): the remote runs
  until the end time the log gives. Anything the log has in between plays silently
  underneath, except commercial breaks, which always interrupt the remote and play.
- **Started by a button** with no end time (someone at the studio presses "put Sam on
  air", or the talent goes live from their phone): the remote **ends at the next item
  that must start on time**, such as the top-of-hour news. The log stays in charge.
  The phone counts down to it: "News in 2:00. The station takes over then."

**If you say otherwise.** Each station has a setting for the button case. The other
choice is "stay on until someone takes them off" (with the 4-hour safety limit). You can
change which one stations start with. Whoever presses the button can also always give
an end time for that one remote.

### 3. May talent put themselves on air from their phone?

**What happens today.** Not by default. A phone can go on air by itself only when:

- the log schedules that remote and says the talent may start it, or
- someone at the studio has ticked "this phone may put itself on air until (a time)".

Otherwise, when the talent presses the button on their phone, the studio's screens show
"Sam's phone asks to go on air" for one minute, and the phone shows "Asked the studio.
Waiting…". Someone at the studio says yes, or it goes away.

There is also one switch per station: **"Paired phones may put themselves on air"**. It
is **off** to begin with. A one-person station can turn it on once, and then every phone
that has been paired with that station can go live without anyone at the studio.

**If you say otherwise.** You could have that switch start **on** for every new station
(simpler for small stations, but any paired phone can take the air at any time). Either
way a phone must first be paired, and pairing always needs a person at the station to
allow it.

---

## Part 2. Decided for now. Tell us only if you disagree

These were open questions between the two teams. Each was settled from what you have
already said. No answer is needed unless one looks wrong to you.

- **One sentence at the top of every screen.** The built-in page, the phone app and an
  AI assistant all say the same sentence about the station, for example "ON AIR —
  everything is normal" or "ON AIR — 2 things need attention". The app's own wording
  ("EVERYTHING IS FINE") was dropped so no two screens disagree.
- **Alarms never tell you to press a button by name.** The same alarm is read on the
  built-in page and in the app, and their buttons have different names. So an alarm
  says "send a report from Aired to whoever looks after it", not "press Copy a report".
- **An AI assistant may change the log for hours that are not on air**, if it gives a
  reason. Every such change is recorded with the reason and can be undone. It can
  never change the hour that is on air by itself, and it can never stop or silence a
  station.
- **Searching the music library works in any language.** Typing "cancion" finds
  "Canción"; Spanish, French and non-Latin titles can be searched by their own letters.
- **Pairing a phone needs no camera.** The station shows a link (and a QR code). The
  first app pairs by opening or pasting the link. A QR scanner in the app can come
  later; it needs a download you have not approved (Part 3).
- **Two things are not in the first version:** "the log waits for the talent" (the
  next item does not start until someone presses Start) and **hot buttons** (jingles
  and sound effects on a wall of buttons). Both need changes deep in the playout
  engine and both teams must agree on one design. They will be planned together, later.
  **The one question for you: how soon do you want them?** If hot buttons matter for
  your first stations, say so and that plan moves up.

---

## Part 3. Downloads that are not approved yet

Nothing below has been downloaded. Already approved, and not listed again: the
encryption library for the phone link (`snow`), the MP3 encoder LAME as a separate
helper program, and Opus encoding.

"Track" is the team that builds a part. "LIVE-" tracks are the live-audio project.

| What needs your yes | What it is for | Which work waits for it | What goes ahead without it |
|---|---|---|---|
| **How LAME is brought in.** You approved LAME but not the way to fetch it. Either (a) a ready-made package called `mp3lame-sys` that downloads LAME's source and builds it, or (b) we keep a copy of LAME 3.100's source in our own repository and build it ourselves. Please pick one | MP3 internet streams (what most stream hosts expect) | LIVE-G, the MP3 half | LIVE-G's Opus streams to Icecast servers. Everything else |
| **A secure-connection library** (called TLS: either `native-tls`, or `rustls` with its companion parts) | Stream servers whose address starts with `https://`. Later, the relay that lets phones connect from outside the building | LIVE-G for `https` servers only; LIVE-E (the relay, already put off by you) | Stream servers with an `http://` address, which is most of them. Aired refuses an `https` address with a plain sentence until then |
| **Icecast** (a stream server, used only as a test tool, never shipped) | An extra end-to-end check of streaming | Nothing waits. The team uses its own small test server | All of LIVE-G |
| **The phone build tools:** Flutter, the Android SDK and NDK, a Java kit (JDK), Gradle and the plugins it fetches, and `cargo-ndk`. Several gigabytes on the build server | Building anything that runs on an Android phone | LIVE-F: the Android build of the phone's audio part and the bare test app. Also Project 4's phone app itself (its own list is in the app design, section 13) | LIVE-F's phone core is built and tested on the build server without a phone. All station-side work |
| **Android audio parts for Rust:** `ndk`, `ndk-context`, `jni`, and one Android sound binding (`oboe` or AAudio) | The phone's microphone and speaker, from our own code | LIVE-F on a real phone | The same as above |
| **App add-ons:** `ffi`; `permission_handler`; a foreground-service add-on (or we write that part by hand in Kotlin and need no add-on); and optionally a QR scanner (`mobile_scanner`, which brings in Google's camera or ML Kit code) | Asking for the microphone, staying alive with the screen off, scanning a QR code | LIVE-F's bare test app. The QR scanner blocks nothing: pairing works by link | The test app can pair by pasting the link, so the scanner can be left out for good if you prefer |
| **For iPhone, later:** Xcode on a Mac, an Apple Developer account, Apple's audio parts for Rust | The iPhone version | iPhone only. Android comes first by your decision | Everything on Android |
| **For the relay, later** (already put off): the secure-connection library above, a WebSocket client part, a web server (Caddy or nginx) and a rented server | Phones reaching the station from outside the building | LIVE-E | Remotes on the station's own Wi-Fi or network |
| **A serial-port package** (`serialport`), only if we cannot do it with what we already have | Contact closures from satellite receivers over a serial cable | Probably nothing: the plan is to write this with parts already in the project | LIVE-H |

Three smaller points about downloads:

- **`snow`'s extras.** `snow` is approved, but depending on how it is switched on it
  brings more or fewer helper packages with it. The team will switch on only what the
  phone link needs and list every package and its licence. Say if you want to see that
  list before it is merged.
- **The AI tools for live sources** (LIVE-I) need the assistant server that Plan 4
  builds. Nothing to approve yet.
- **Not a download, but something you will see:** the first time Aired's live-audio part
  starts on a Windows PC with phone remotes switched on, Windows asks whether to allow
  Aired on the network. The installer will set this up; on a test PC you will need to
  click Allow.

**What can be built today with no further yes from you:** the live audio path in the
station (LIVE-A), sound-card sources such as a satellite receiver or a studio mixer
(LIVE-B), the phone link itself, tested with a pretend phone on the build server
(LIVE-C), the station's settings, commands, screens' data and alarms for all of it
(LIVE-D), Opus streaming (LIVE-G), and all of the app's screens against a pretend
station, once Flutter is approved for the app.

---

## Part 4. Still open from before, and not holding anything up

- **Which Android phone will you test with?** The first real-phone test is yours.
- **Emergency alerts (EAS).** The pass-through that lets an alert take the air is
  designed but switched off until an engineer has wired it and a lawyer has checked it.
- **A stream host to test against.** A real Icecast or SHOUTcast account would make the
  streaming test more convincing than our pretend server.
- **A simple "listen link" for small stations**, and **the relay server** for remotes
  from outside the building: both designed around, neither built now.
