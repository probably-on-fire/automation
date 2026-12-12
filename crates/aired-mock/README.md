# aired-mock

A pretend Aired station for building and showing the Aired app: it answers the control API
like a real station (docs/api/control-api-v2.md, section 20), plays no sound and controls
nothing. It listens on 127.0.0.1 only.

```text
aired-mock [--port 8788] [--open] [--app-dir FOLDER] [--token KEY]
```

It prints where it is and the key. `/mock` (opened with `#key=<key>` after it, as the first
line shows) switches the pretend troubles; `/app/` serves the app's browser build from
`--app-dir`.

## Routes

Every route the mock answers is listed in `src/http.rs` (`ROUTES`), with its kind:

- **Built today**: as `aired-station` answers it (held to it by `tests/drift.rs`).
- **Mock only until the station has it** (contract v2, answered from the pretend stations,
  `src/app.rs` and `src/station.rs`): `GET /api/v1/me` (capabilities `overview`,
  `alarm_seen`, `log_versions`, and `app_served` with `--app-dir`), `GET /api/v1/overview`,
  `GET /api/v1/system` (Plan 4), `POST …/alarms/seen`, `GET …/log/versions?date=`,
  `GET …/log?date=&version=N`, and `name` and `local_time` in the status.
- **Not built**: the contract's other new routes answer 501 `not_built`.

## Mirrored in aired-mock

The mock does not run `aired-station`'s server: it has its own (the pretend troubles drop
connections, hold answers and serve `/mock` and `/app/`, which that server cannot). These
rules of `aired-station` are mirrored in aired-mock, so a change to one is a change to both:

| aired-station | aired-mock |
|---|---|
| `src/api.rs`: the key (Bearer, `?token=` on events), the `Host` check, the limits (head, body, timeouts, in service), the refusals and their words, the routes and their order, `query()` | `src/http.rs` |
| `src/api.rs` events, `src/ws.rs`: the `Origin` rule, the live status's pace, ping and limits | `src/ws.rs` |
| `src/commands.rs`, the command body in `src/api.rs`: reading and checking a command, the refusals' words, request ids, the audit line | `src/command.rs`, `src/world.rs`, `src/station.rs` |
| `src/status.rs` (`Status::to_json`, `alarm_json`), `src/aired.rs` (a row) | `src/station.rs` |

### What `tests/drift.rs` guards, and what it does not

It sends tables of requests to the mock and to `aired-station`'s own server (`api::serve`,
with the mock's pretend stations behind it) and fails on any difference in status, headers,
error words or JSON shape.

- **Guarded by aired-station's own code:** the key, `Host` and `Origin` rules; the request
  limits; routing, 404/405 and their order; query rules; reading and checking a command body
  (every 400); the JSON of a status, a command's answer, an audit line and an error; and, with
  nothing playing, the command handling itself: `commands::handle` (request ids remembered
  for 10 minutes and answered again, refusals answered again, `duplicate`, the audit line of
  each, written by `write_audit`), `run` and `carry_out` up to "nothing is playing" and "no
  such log file".
- **Not guarded (the mock's own code on both sides of the comparison):** what a command does
  and the words of its refusals **while something plays**: skip ("… is no longer the item on
  air …", "nothing is on air to skip …"), play_now ("… has already started", "… is not in the
  part of the log on air …"), stop/resume while playing, and a reload of a file that is
  there. aired-station carries these out against a real station folder (`carry_out` plans
  with aired-render's planner over the log and library files), which a pretend station cannot
  stand in for. To guard them, aired-station would have to let a caller give `carry_out` the
  plan (the stretch on air) instead of planning from files: today `commands::carry_out`,
  `planned`, `stretch_at` and `warm_planner` are private and work only from the folder. The
  mock's sentences are copied from aired-station's `src/commands.rs` (`carry_out`: the skip
  and play_now refusals; `play_now_skips`; the `Display` of `CommandError`).
- **Routes:** every route of the mock (`http::ROUTES`, through which every request is routed)
  is checked. A route built today must have a row in the table. A route the mock answers
  "not built" (501), or carries out before any station does ("mock only"), must be unknown to
  aired-station (404 or 405): the day aired-station gains it, the test fails, and the mock is
  brought into line. Every route of the contract's section 5 tables "Built today" and "New
  for the app" must be one of the mock's routes. aired-station's own list of station routes
  (`api::STATION_ROUTES`) is private, so a route aired-station adds outside the contract is
  not seen.
- **Not compared at all:** the three-part alarms of the scenarios (aired-station cannot give
  them yet), the live status after its first message, and the WebSocket's own limits (tested
  against the mock only, in `tests/limits.rs`).

When the test fails after a change to aired-station, change the mock to match (or the
contract, if aired-station is wrong).
