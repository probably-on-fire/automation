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

`tests/drift.rs` holds them together: it sends one table of requests to the mock and to
`aired-station`'s own server (`api::serve`, with the mock's pretend stations behind it) and
fails on any difference in status, headers, error words or JSON shape. When it fails after a
change to aired-station, change the mock to match (or the contract, if aired-station is
wrong).
