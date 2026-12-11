# Aired app

The studio screens and phone app for Aired, in Flutter. One project for the browser build
(served by Aired at `/app/`), Windows, macOS, Android and iPhone. No Linux desktop build until
the owner rules on its licence question (design section 13): Linux uses the browser build.

The design: `aired/docs/superpowers/specs/2026-12-11-aired-screens-and-phone-app-design.md`.
The contract it talks to: `aired/docs/api/control-api-v2.md` (it wins over the design; see
`aired/docs/api/README.md`). The JSON examples the tests read: `aired/api-examples/`.

## Who owns which folder

Each track edits only its own folders (design section 16).

| Folder | Track |
|---|---|
| `lib/core/`, `test/core/` | APP-A1 App core: API client, models, the one staleness state machine, the command sender, pairing storage |
| `lib/ui/`, `lib/words/` | APP-A2 Look and parts: theme, buttons, hold-to-confirm, meters, alarm card, bands; every sentence the app shows (`lib/words/words.dart`) |
| `lib/features/board/`, `alarms/`, `aired/` | APP-A3 Board, Simple mode, alarms, what aired |
| `lib/features/assist/` | APP-A4 Live assist and carts (waits: contract section 17) |
| `lib/features/log/`, `library/` | APP-A5 Log and library |
| `lib/features/stations/`, `settings/`, `setup/` | APP-A6 Stations, settings, pairing, first run |
| `lib/features/remote/` | APP-A7 Phone remote screens |
| `lib/features/assistant/` | APP-A8 Assistant and approvals |
| `lib/app.dart`, `lib/main.dart`, `lib/build_info.dart`, routes, `android/ ios/ windows/ macos/ web/`, `tool/`, `pubspec.yaml`, build scripts | APP-A9 Shell and builds |

## Working on it

Flutter is in `/home/chris/flutter-sdk` on the build server. Run everything at low priority,
one at a time:

```
cd aired/app
nice -n 15 flutter analyze          # must say "No issues found"
nice -n 15 flutter test
nice -n 15 flutter build web --release
```

After any change to `pubspec.yaml`: `flutter pub get`, then `dart run tool/licences.dart`,
which rewrites `LICENCES-third-party.md` from each package's own licence file and stops
(exit 1) on any licence not on the accepted list. Only owner-approved packages may be added.
