# The control API in Plan 4: the contract for every track

One page for tracks A to J. It is written from the code as built in Tasks 0.1 to 0.3 (and the
fix rounds of 0.2), and from the route tables of tracks A and D in the plan
(`docs/superpowers/plans/2026-12-11-aired-plan-4-llm-install-soak.md`). Where the two
disagree, the code wins and the difference is named here. Each route says which track fills it
in and in which file. The reference for the keys is `docs/engine/keys.md`; the reference for
the station routes as they were before Plan 4 is `docs/engine/station.md` ("The control API").

## 1. How a request is handled

Plain HTTP/1.1 on this PC. The address is `api.listen` (default `127.0.0.1`), and the port is
`api.port` (default 8787; 0 means any free port). An `api-port` file left from an earlier run
is removed before anything else (even a start refused for its settings); the port taken is
written to `<runtime dir>/api-port` once the listener is bound, and the file is removed again
when the supervisor stops normally (a start that fails leaves none). A port file that cannot be
written is a failed start (`api_refused`, in plain words; `--check` warns when the runtime
folder cannot be written). A crash leaves it until the next start. Clients read the port from
this file only (§6). Limits:

- one request per connection (`Connection: close`);
- request line and headers at most 16 KB;
- body at most 64 KB (`BODY_MAX`), and only with a `Content-Length`;
- the whole request read within 5 s;
- at most 16 connections served at once.

The order, for every request (`api/mod.rs`, `route`):

1. **`Host` check.** It must be `127.0.0.1`, `localhost`, `[::1]` or the listen address, with
   the API's port or with no port. Otherwise the answer is 421.
2. **The two pages, without a key.** `GET /` is the status page (`web/index.html`) and
   `GET /setup` is the setup page (`web/setup.html`). Any other method on them gets 405.
3. **The key** (§2). Without a valid key the answer is 401.
4. **The station routes** (`api/routes.rs`, §4). These answer first, and no route set can shadow
   them.
5. **The query, decoded for route sets.** A bad query is answered 400 here, before any route set
   is asked.
6. **The route sets, in order**: `AccessRoutes` (`api/routes_access.rs`), then `SetupRoutes`
   (`api/routes_setup.rs`), then `LibraryRoutes` (`api/routes_library.rs`). The first one that
   returns `Some(reply)` answers. Until tracks A and D build them, the stubs already **fail
   closed** where only a person may act: `AccessRoutes` answers the assistant's key 403
   `person_only` on `PUT …/access` and `POST …/waiting/{wid}`; `SetupRoutes` answers every
   `/api/v1/setup/…` route 403 `person_only` to the assistant's key and 403 `this_pc_only` to
   a request from another computer. Everything else falls through. The tracks keep these
   answers when they fill the stubs in.
7. **Nothing answered.** The answer is 404 `{"error": "no such route"}`.

A panic while answering is answered 500, and the API keeps running.

### The route-set seam (frozen after Task 0; Task 0 changes it on request)

```rust
pub trait RouteSet: Send + Sync + 'static {
    /// None: not mine. Called after the Host check and after `who` is known.
    fn handle(&self, req: &ApiRequest<'_>, who: Principal) -> Option<Reply>;
}
pub struct ApiRequest<'a> {
    pub method: &'a str,
    pub segments: Vec<&'a str>,          // "/api/v1/x" is ["", "api", "v1", "x"]: the leading empty entry is kept
    pub query: Vec<(String, String)>,    // decoded; see below
    pub body: &'a [u8],                  // at most 64 KB
    pub peer_is_loopback: bool,          // the connection comes from this PC (::ffff:127.0.0.1 counts)
    pub backend: &'a dyn Backend,
}
impl ApiRequest<'_> { pub fn param(&self, name: &str) -> Option<&str>; }
impl Reply {
    pub fn ok(body: Value) -> Reply;                                              // 200
    pub fn json(status: u16, body: Value) -> Reply;                               // any status, such as 202
    pub fn error(status: u16, why: impl Into<String>) -> Reply;                   // {"error": why}
    pub fn refused(status: u16, code: &'static str, why: impl Into<String>) -> Reply; // {"error": why, "code": code}
    pub fn html(page: &'static str) -> Reply;                                     // a built-in page, with the page CSP
}
```

- **`segments`** are not percent-decoded. A station id taken from them must be checked with
  `aired_log::valid_station_id` and looked up with `backend.state_dir(id)` (None means 404
  "no such station"), as the station routes do.
- **`query`** is percent-decoded, with `+` read as a space and a name without `=` given an
  empty value. A query is refused 400, before any route set sees it, when it:
  - has more than `QUERY_PAIRS_MAX` = 32 pairs;
  - has a name or value longer than `QUERY_TEXT_MAX` = 1,024 characters;
  - holds a control character;
  - has a bad `%`;
  - decodes to bytes that are not UTF-8;
  - gives a name twice.
  A `token` pair is dropped, so a route set never sees a key. The station routes do not use
  this; they keep their own strict query rules.
- **`backend`** is the whole `Backend`. It includes `command()`, `access(id)`
  (`Option<Arc<AccessShared>>`), `system()`, `state_dir()`, `status()`, `alarms()`, `log()` and
  `bell()`. A route set that calls `backend.command` does **not** pass through `access::gate`.
  It still passes `commands::check_request` in the main loop, which refuses the assistant's
  `stop` (§3).
- `Reply` cuts an error's words to 300 characters. A 401 also carries
  `WWW-Authenticate: Bearer`.

## 2. Keys and who is asking

| Settings | Keys | `Principal` |
|---|---|---|
| no `keys_dir` | `<runtime dir>/api-token` (the older single key) | `Operator` only |
| `keys_dir` | `<keys_dir>/operator.key` | `Operator` (the person) |
| `keys_dir` | `assistant_key`, else `<keys_dir>/assistant.key` | `Assistant` |

- A key is sent as `Authorization: Bearer <64 hex>`. The only exception is the live status
  route (`…/events`), which also takes `?token=`.
- Both keys are compared, in constant time. When they are the same, the API refuses to start.
- **The person's key file must be trustworthy (Unix).** If it is a link, not a plain file,
  another user's (root's is accepted), or writable by group or other users, the API refuses to
  start and says what to fix. If it is only readable by others, that is a warning, the alarm
  `person_key_readable` and the event `key_readable`.
- **A key file is made only where no file is** (`operator.key`, `assistant.key`,
  `assistant_key`). A file there that does not hold a key is refused and left untouched. The
  older `api-token` is still replaced when it does not hold a key.
- The 401 words name the file: "this needs a key: Authorization: Bearer <the person's key, in
  operator.key in the keys folder>", or "… <the key in the api-token file in the runtime
  folder>".
- `who` (the `Principal`) is the only authority. A command body's `source` (`page`, `api`,
  `cli`, `mcp`; anything else is read as `api`) is the client's claim. Every audit line says
  `"source_claimed": true`.

## 3. Commands and the gate

`POST /api/v1/stations/{id}/commands` (an existing station route; no query allowed). The body:
`{"command": "skip"|"stop"|"resume"|"play_now"|"reload_log", "item_id", "log_date", "date",
"reason", "who", "source", "request_id"}`. An unknown field is refused 400; this includes
`confirmed_by`, which the body can never set.

The order, in `routes.rs` `command_reply`:

1. **`parse_command`**: 400 with `{"error"}`, audited `refused`.
2. **`commands::check_request`**. This checks `who`, `reason` and `confirmed_by` (1 to 200
   characters, no control characters), `source`, the item id and the request id (see *Request
   ids* below). Its refusals
   are 400, audited `refused`. **The assistant's `stop`** (any command of `Level::Person`) is
   refused here as `CommandError::NeverForAssistant`: **403** `{"error", "code":
   "never_for_assistant"}`, audited `refused` with that `code`. `check_request` runs again in
   the main loop (`commands::run`), so the rule holds for any route.
3. **`access::gate(&Request, Option<&AccessShared>) -> Gate`**, the one place track A writes the
   rules. Track A replaces its body and keeps its shape:
   - `Gate::Go`: the command is handed to the station.
   - `Gate::Refuse { status, code, words }`: 403 (or 429), with `{"error": words, "code"}`,
     audited `refused` with `code`.
   - `Gate::Answer { status, body }`: only **202** (waiting for a person, audited `asked`) or
     **429** (audited `refused` with the body's `error`). Any other status is answered 500,
     audited as refused, and panics in a debug build.
   - Today the gate answers `Go` for the person. For the assistant it refuses everything:
     `stop` with `never_for_assistant`, everything else with `not_for_assistant`.
4. **`backend.command`**: 200 `{"from_block", "heard_at", "detail", "duplicate", "unchanged",
   "date"}`, or an error. The error statuses:
   - 409: nothing playing, already stopped, not stopped, not on air;
   - 404: unknown item, no such log;
   - 422: invalid log;
   - 400: a bad request;
   - 403 with `never_for_assistant`;
   - 503: the command was not taken within 2 s;
   - 500: a file error.

`access::level_of`: `reload_log` is `Plan`; `skip` (with or without an item), `play_now` and
`resume` are `OnAir`; `stop` is `Person`. `Read` exists for reading routes and has no command.

### Refusal codes in use

| Code | Status | Where | Words |
|---|---|---|---|
| `never_for_assistant` | 403 | `check_request` (API and main loop) and the gate | "An assistant can never stop a station. A person can press Stop on the Aired page." |
| `not_for_assistant` | 403 | the gate, until track A replaces it | "Not done. The assistant's key cannot send commands to a station yet. A person can do this from the Aired page." |
| `person_only` | 403 | `AccessRoutes` (`PUT …/access`, `POST …/waiting/{wid}`) and `SetupRoutes` (every route), to the assistant's key | "Only a person can do this, from the Aired page. The assistant's key cannot." |
| `this_pc_only` | 403 | `SetupRoutes` (every route), to a request from another computer | "This can only be done on the computer Aired runs on. Open the Aired page on that computer." |

Track A will add its own codes (the plan names `on_air_off` and `name_the_item`). Each must be
added to this table by the track that adds it.

### Request ids

A `request_id` names one request so that sending it again (after a lost answer) is not carried
out twice. Ids are **kept per principal**: the person's `x` and the assistant's `x` are two
different requests, so neither can learn or replay the other's result by reusing an id seen in
the audit. A repeat is answered from memory (`duplicate`, with the first result) only **after**
`check_request` passes for it: a request that would be refused now is refused (and audited),
whatever was done before under that id. Ids are kept 10 minutes, and read back from the audit
after a restart (lines without a `principal` count as the person's).

**Note for track A (N6).** The memory holds at most 4096 ids per station, one list shared by
both principals, the oldest dropped first. Today no assistant command reaches it (the gate
refuses them in the API). Once A lets them through, give each principal its own cap, so that an
assistant sending many ids cannot push the person's out (that would cost the person the
protection against a repeat, not safety).

### The audit line

One line per command received, in `<station dir>/state/audit.jsonl`:
`{"time", "station", "who", "source", "source_claimed": true, "command", "args", "reason",
"request_id", "principal": "operator"|"assistant", "confirmed_by", "result", …}`. The
`result` values:

- `done` and `duplicate`, with `from_block` and `detail`;
- `refused`, with `error`, and `code` when it has one;
- `expired`, with `error`;
- `asked`: written **by the API** when `Gate::Answer` gives 202 (track A's `ask()` must not
  write it again);
- `declined`, with `by`;
- `unanswered`;
- `withdrawn`, with `error`.

`confirmed_by` is set only by track A, after a person presses Allow. The later steps of a
request that waited for a person (`declined`, `unanswered`, `withdrawn`, and the `done` or
`refused` of the command carried out after Allow) are written by track A.

## 4. Routes that exist (Task 0)

| Route | Who | Answer | File |
|---|---|---|---|
| `GET /` | anyone (no key) | the status page | `api/mod.rs`, `web/index.html` (track E) |
| `GET /setup` | anyone (no key) | the setup page | `api/mod.rs`, `web/setup.html` (track D) |
| `GET /api/v1/system` | either key | `{"version", "os", "setup_needed": bool, "stations": [ids], "data_dir": text or null, "run_mode": "background"\|"signed-in"\|"by-hand"}`; no query | `api/routes.rs` (Task 0; `run_mode` is always `by-hand` until track F sets `SupervisorBackend.system`) |
| `GET /api/v1/stations` | either | `{"stations": [ids]}` | `api/routes.rs` |
| `GET /api/v1/stations/{id}/status` | either | the status, which now also has `"assistant_on_air": bool` and `"waiting": [Waiting]` (from `AccessShared`) | `api/routes.rs`, `status.rs` |
| `GET …/{id}/log?date=YYYY-MM-DD` | either | the planned log | `api/routes.rs`, `api/history.rs` |
| `GET …/{id}/aired[?date=]` | either | `{"date", "rows": […]}`, streamed | `api/history.rs` |
| `GET …/{id}/alarms[?history=1]` | either | the active alarms, or the last 500 history lines. Each alarm also has `"happened"`, `"doing"`, `"todo"` (null when raised the old way) | `api/routes.rs` |
| `GET …/{id}/audit` | either | `{"audit": [last 500 lines]}` | `api/routes.rs` |
| `POST …/{id}/commands` | either key; the gate decides (§3) | as §3 | `api/routes.rs`, `access::gate` (track A fills in) |
| `GET …/{id}/events` | either key (Bearer or `?token=`) | the live status (WebSocket) | `api/routes.rs`, `ws.rs` (track E) |

The station routes match exactly `/api/v1/stations/{id}/{status|log|aired|alarms|audit|commands|events}`.
Anything else under `/api/v1/stations/{id}/` goes to the route sets, including `access`,
`waiting/{wid}` and `library`.

## 5. Routes Plan 4 adds

### Track A: access and confirmation (`api/routes_access.rs`, `api/routes_library.rs`; the rules in `access.rs`)

Who may do what (A1 implements it; nothing else decides):

| | Person's key | Assistant's key |
|---|---|---|
| Read (status, log, aired, alarms, audit, library, system) | yes | yes |
| `reload_log` (changes what has not aired yet) | yes | yes, with a reason |
| `skip` (must name the item), `play_now`, `resume` | yes | only when the station's switch is on, and then only after a person presses Allow |
| `stop` | yes | **never** (already enforced, §3) |
| The switch, Allow / Don't allow, every setup route | yes | never |

| Route | Who | Answer | File |
|---|---|---|---|
| `GET /api/v1/stations/{id}/access` | either | `{"assistant_on_air": bool, "confirm_seconds": 45, "waiting": [Waiting]}` | `api/routes_access.rs` |
| `PUT /api/v1/stations/{id}/access`, body `{"assistant_on_air": bool, "who", "reason"}` | person | the new state; audited as command `set_access` | `api/routes_access.rs` |
| `POST /api/v1/stations/{id}/commands` (existing), from the assistant, with an on-air command and the switch on | assistant | **202** `{"waiting_id", "expires_at", "say"}`, via `Gate::Answer` (audited `asked` by the API) | `access.rs` (`gate`) |
| `GET /api/v1/stations/{id}/waiting/{wid}` | either | `{"state": "waiting"\|"allowed"\|"declined"\|"unanswered"\|"withdrawn", "by": name or null, "result": the command's answer or error}`, kept 10 minutes after it ends | `api/routes_access.rs` |
| `POST /api/v1/stations/{id}/waiting/{wid}`, body `{"decision": "allow"\|"decline", "who"}` | person | as the GET, after acting | `api/routes_access.rs` |
| `GET /api/v1/stations/{id}/library?q=&category=&limit=` | either | `{"items": [{"path", "category", "title", "artist", "seconds", "usable": bool, "why_not": text or null}], "more": bool}` | `api/routes_library.rs` |

`Waiting` = `{"id", "command", "item_id", "log_date", "sentence", "reason", "asked_by",
"asked_at", "expires_at"}`. Its `id` is the same value as the `waiting_id` of the 202 answer and
the `{wid}` of the routes. `sentence` is ready to show, for example: `Skip "Blue Monday" by
New Order, which is on air now`.

Notes for track A, from the code:

- A refusal to the assistant uses `Reply::refused(403, code, words)` or `Gate::Refuse`. The
  stub already answers the assistant's key 403 `person_only` on the switch and on Allow / Don't
  allow (§1, step 6); A keeps that.
- `Request.principal` is set only from the key: a route set copies the `who` it is handed and
  never writes `Principal::Operator` itself (a test scans the sources for it).
- A command carried out after Allow goes through `backend.command`. It must carry
  `principal: Assistant` and `confirmed_by: Some(who)`. `check_request` still refuses a `stop`
  then.
- Per-station state lives in `AccessShared` (`access.rs`; today a stub: switch off, nothing
  waiting). It is reached from a route set with `req.backend.access(id)`.
- `library` takes `q`, `category` and `limit` from `req.query` / `req.param()`; they are
  already decoded.

### Track D: first-run setup (`api/routes_setup.rs`; `setup.rs`; `web/setup.html`)

Person's key only. Refused unless `peer_is_loopback`. Every route is `POST` with a JSON body,
because folder names cannot go in a query.

| Route | Body | Answer |
|---|---|---|
| `/api/v1/setup/folders` | `{"path": text or null}` | `{"path", "parent", "folders": [{"name","path"}], "audio_files": n (counting stops at 5,000 or 2 s), "kind": "local"\|"network"\|"removable"\|"unknown", "problems": [sentence]}` |
| `/api/v1/setup/new-folder` | `{"parent","name"}` | the new folder, or a sentence |
| `/api/v1/setup/devices` | `{}` | `{"devices": [{"backend","host_api","name","channels","usual": bool,"used_by": [{"station","output","first_channel","on_air"}]}], "problems": [sentence]}` |
| `/api/v1/setup/test-sound` | `{"backend","host_api","device","first_channel"}` | `{"played": true}` or `{"played": false, "why": sentence, "hint": "signed_in_only"\|"busy"\|"gone"\|"on_air"\|null}` |
| `/api/v1/setup/check` | a draft (below) | `{"problems": [{"where": "stations[0].audio_dir", "say": sentence}]}` |
| `/api/v1/setup/apply` | a draft | `{"restarting": true}`; then `setup::request_restart()`, and the supervisor exits with `EXIT_RESTART_ME` (75) |
| `/api/v1/setup/current` | `{}` | the settings in force, as a draft |
| `/api/v1/setup/progress` | `{}` | per station: files seen, ready, refused; fallback ready |
| `/api/v1/setup/test-log` | `{"station"}` | makes today's and tomorrow's log from the audio folder |
| `/api/v1/setup/run-mode` | `{"mode": "background"\|"signed-in", "user"}` | calls `service::set_mode` (track F4); `{"changed": true}` or a sentence |

Draft: `{"stations": [{"name", "audio_dir", "logs_dir", "fallback": {"from":
"audio"|"folder", "folder"}, "outputs": [{"backend","host_api","device","first_channel"}]}]}`.
The server derives each station's `id`, its `dir` (`<data dir>/stations/<id>`) and the output
names (`main`, `second`, …). The page never sends a path of Aired's own.

Notes for track D, from the code:

- With no station in the settings, the supervisor runs the API and nothing else, and
  `/api/v1/system` says `"setup_needed": true`.
- `StationSettings.audio_dir` and `logs_dir` exist, but nothing reads them yet: the library and
  the log folder still use `<dir>/audio` and `<dir>/logs`. Until that is wired in (the owner is
  still to be named), a draft that points elsewhere has no effect on what plays.
- The settings also have `keys_dir` and `assistant_key`. The draft does not carry them, so
  `apply` must keep them as they are.
- The stub already answers the assistant's key 403 `person_only` and a request from another
  computer 403 `this_pc_only` (§1, step 6); D keeps both.

## 6. `aired-client` (Task 0.3): how `aired` and `aired-mcp` reach the API

`crates/aired-client`, depending on `serde_json` only. Its `fake` feature provides `FakeApi`.

- `settings_path()` is `AIRED_SETTINGS`, else `%ProgramData%\Aired\aired.json`,
  `/Library/Application Support/Aired/aired.json` or `/etc/aired/aired.json`.
- `find(settings, Key::Operator | Key::Assistant) -> Result<Found, ClientError>`.
  - It reads `runtime_dir`, `keys_dir`, `assistant_key` and `api.*`, the port from
    `<runtime dir>/api-port` **only** (no file: `NotRunning`; the settings' fixed port is never
    used, as something else may listen there), and the key file. Settings, key and port files
    are read only when they are small plain files. Call it again for each session.
  - The address is the loopback `listen`. An address other computers can reach is used only
    with `allow_lan`, and `0.0.0.0` / `::` become loopback. `Found` carries whether the
    settings allow it; `Client` refuses a `Found` pointed elsewhere without it, before sending.
  - Before the key is sent, `Client` checks that the supervisor holds its single-instance lock
    (`<runtime dir>/aired-station.lock`; Unix: taking it shared fails; Windows: opening it
    fails). Not held: `NotRunning`, and nothing is sent. So a port file a crash left behind
    never hands the key to whatever took the port since, as long as Aired is not running.
    The lock file is made mode 0640 (Aired's account and its group; an older, wider one is
    narrowed), and on Unix the client takes it as Aired's only when root or the owner of the
    settings folder or of the keys folder owns it. On Windows the owner is not checked (the
    folders' access lists are the installer's, track G); the share-mode check alone tells. An
    account outside Aired's group cannot open the lock file and gets plain words saying it is
    not allowed to check.
- `Client::new(found, "cli"|"mcp"|"api")`, with `get(path)`, `get_query(path, &[(name,
  value)])` (percent-encoded; a name given twice or a `token` name is refused before sending)
  and `send(method, path, &body) -> (status, Value)`.
  - A 2xx answer gives its JSON. Anything else is `ClientError::Refused { status, code,
    message }`, carrying the API's own `code` and words, cut to 300 characters with control
    characters made spaces. A 401 is reworded plainly.
  - Limits: connect within 2 s, the whole answer within 10 s, at most 64 MB.
  - The key goes only in the header. `Debug` of `Found` and `Client` hides it.
- `ClientError` is one of:
  - `NotInstalled`: settings missing, unreadable or unusable;
  - `NotRunning`: nothing answers;
  - `KeyUnreadable`: the key file is missing, not allowed, or not a key;
  - `NoAssistantKey`: no `keys_dir`, so there is no assistant's key (added in 0.3);
  - `Refused`;
  - `Timeout`;
  - `Protocol`: not Aired's answer, too large, cut short, or a request that cannot be sent.

  `Display` is plain words.
- `FakeApi::start()` binds 127.0.0.1 port 0 and has two keys of its own. Use
  `answer("METHOD /path", status, body)`, `found(Key)` and `seen() -> Vec<Seen { method, path,
  key, body }>`. Unknown routes get 404 and unknown keys get 401 (not recorded). It stops on
  drop.
- **No rules in the clients.** `aired` and `aired-mcp` pass on the API's answer. Neither
  decides who may do what.
- **Note for tracks B and C (N5).** `Found.addr`, `.key` and `.which` are public and can be
  changed. Never change them: a `Found` pointed at another port (or, with `allow_lan`, another
  address) sends the key there, and `Client` cannot tell. Take every `Found` from `find`, fresh
  for each session, and pass it on as it is.

## 7. Differences from `docs/api/control-api-v2.md`

Not available here. That file is not in this worktree (branch p4/0). It exists on another
branch (commits ca3f69ab and 52e8a3c5), which this task did not read, so no comparison was
made. Track Z should compare the two when it merges.
