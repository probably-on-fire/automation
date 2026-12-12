# The control API's keys (Plan 4, Task 0.2 and its fix rounds)

A reference file for Z to fold into `station.md` ("The control API" and "For the installer").
It describes the keys as built in Task 0.2 and its fix round.

## One key or two

- **No `keys_dir` in the settings:** one key, as before, in `<runtime dir>/api-token`. It is
  the person's. There is no assistant's key, so no request is ever the assistant's.
- **`keys_dir` set:** two keys.
  - The person's key is in `<keys_dir>/operator.key`.
  - The assistant's key is in `<keys_dir>/assistant.key`, or in the file that
    `assistant_key` names.
  - `assistant_key` is allowed only with `keys_dir`. A relative path is taken from the
    settings file's folder.

Each key is 64 hex characters (32 random bytes). The API answers a request with either key;
the audit line says whose key it was (`principal`).

**When a key is made.** A key is made, readable by its user only (mode 0600 on Mac and Linux),
only where there is no file:

- `operator.key`, `assistant.key` and the `assistant_key` file: their places come from the
  settings, so a mistake could name any file (the settings themselves, a log). A file that is
  there but does not hold a key is **never removed or written over**: Aired refuses to start the
  API and names the file. Fix the setting, or move the file away.
- The older `api-token` (a name of Aired's own, in its runtime folder) is still replaced when it
  does not hold a key, as before.

A key is written to `<file>.tmp` beside it, synced, then renamed into place.

**When the person's key cannot be trusted** (Mac and Linux), Aired refuses to start the API
and says what to fix. Whoever could put a key in that file could act as the person. This
applies to `operator.key`, or to `api-token` without a keys folder, when the file:

- is a link (a symlink) to another file;
- is not a plain file;
- belongs to a user other than the one Aired runs as (a file of root's is accepted);
- can be changed by group or other users (write bits);
- is in a folder that belongs to another user (root's is accepted), or that every user may
  change without the sticky bit (whoever can rename files there could swap the key). A folder
  its group may change is accepted: many systems give each user a group of their own.

The file is opened once (without following a link, and without waiting if it is a pipe), and
what is checked is the open file itself, so nothing can be swapped in between the check and the
read. Any key file (the person's or the assistant's) is read only if it is a plain file, and
only its first 256 bytes: a device, a pipe or a huge file named by mistake is refused at once
and left as it is.

The file is left as it is. Make it a plain file of the account Aired runs as that only it can
change (`chmod 600`), or delete it so that Aired makes a new one. Who may **read** it is only
warned about (below). On Windows none of this is checked: the access list of the keys folder is
the installer's job (track G).

Aired's single-instance lock (`<runtime dir>/aired-station.lock`) is made mode 0640: a client
running as another account checks it before sending a key (`docs/engine/control-api-plan4.md`
§6), so that account must be in Aired's group.

The settings fields:

| Field | Default | Meaning |
|---|---|---|
| `keys_dir` | none | The folder of the person's key (`operator.key`), and of the assistant's unless `assistant_key` says otherwise. Left out: the one old key in `<runtime dir>/api-token`. |
| `assistant_key` | `<keys_dir>/assistant.key` | The assistant's key file. Needs `keys_dir`. |

**Both keys the same:** Aired refuses to start the API, because it could not tell the person
from the assistant. It says so in plain words (`api_refused`). Delete the assistant's key file
and start again: a new key is made.

**A 401** names the file to copy the key from:
- with a keys folder, `operator.key` in the keys folder;
- without one, the `api-token` file in the runtime folder.

## What the assistant's key may do

Every command goes through one gate before the station is given it (`access::gate`).

**The assistant's `stop` is also refused below the API.** `commands::check_request` refuses any
command of level `Person` (a stop) sent with the assistant's key: `CommandError::NeverForAssistant`,
with the same words and the code `never_for_assistant` in the audit. It runs in the API and
again in the supervisor's main loop (`commands::run`). So a route set that calls
`backend.command` itself, or a request allowed by mistake, still cannot stop a station.

**A gate answer that is not a refusal** (`Gate::Answer`, track A's) is audited by the API: 202
(waiting for a person) as `asked`, 429 (too many asks) as `refused`, with the body's `error`.
Any other status is a fault in the gate. The API then answers 500, audits it as refused,
carries nothing out, and panics in a debug build.

**The person's key** may send every command.

**The assistant's key** may send none yet; track A will decide what it may do. Each refusal
is answered 403 with `{"error", "code"}` and audited as `refused`, with `principal`
`assistant` and the code:

| Command | Code | Words |
|---|---|---|
| `stop` | `never_for_assistant` | An assistant can never stop a station. A person can press Stop on the Aired page. |
| every other | `not_for_assistant` | Not done. The assistant's key cannot send commands to a station yet. A person can do this from the Aired page. |

The assistant's key can still read: the stations, the status, the audit, the alarms, what
aired, and `/api/v1/system`.

## What the two keys can and cannot stop

The split is a control inside the API. It stops a program that holds only the assistant's
key from doing what only a person may do. **It cannot stop a program that runs as the same
user and can read files: that program can read the person's key and use it.** An assistant
with a shell or file tool, running under the same account as Aired, is such a program.

What Aired does about it:

- **It never deletes, remakes or changes a key file because of who can read it.** An
  installer may widen the assistant's key on purpose, so that `aired-mcp` can run under the
  signed-in person's account while Aired runs as a service.
- **When the person's key can be read by other users**, meaning on Mac and Linux the file
  belongs to another user or has group or other bits:
  - the supervisor raises the alarm `person_key_readable` on every station (a warning, in
    three parts), and gives the event `{"event":"key_readable","error":"…"}`;
  - `--check` prints a warning.

  Who can read the assistant's key is never warned about.
- **When the account running `--check` can read both keys** (and is not root), `--check`
  warns: "…so an assistant running as this user could read the person's key and do anything
  a person can."

What the installer should do:

- Put `operator.key` where only the account Aired runs as (and administrators) can read it,
  for example `/etc/aired/keys` owned by the service account, mode 0700.
- Put the assistant's key, with `assistant_key`, where the assistant's account can read it.
- Run the assistant under an account that cannot read `operator.key`.
- **On Windows, Aired does not look at a key file's access list.** The "can be read by other
  users" warning and the `person_key_readable` alarm never appear there, and the trust check
  above is not made. The `--check` warning that this account can read both keys does appear on
  Windows, because it only tries to open both files. The installer must set the access list of
  the folder that holds `operator.key` (track G).
- **An account that can write the folder of the assistant's key can keep the API from
  starting.** It can make `<file>.tmp` before Aired does, so that a new key cannot be made there.
  Nothing on air changes, because the stations play on without the API. Keep that folder
  writable only by Aired's account and administrators.

## Audit lines

- Every audit line carries `"source_claimed": true`. `source` (`page`, `api`, `cli`, `mcp`)
  is what the client says it is, and the assistant's key may claim `page`. Only `principal`,
  which comes from the key, is known.
- Tracks A and E must never show "pressed on the page" from `source` alone.

## The query given to route sets

`ApiRequest.query`:

- **A name given twice is refused with 400**, before any route set is asked. A client and the
  API could otherwise read different values.
- **A `token` parameter is never in it.** It is dropped, so a route set cannot echo a key
  back.

The live status route's `?token=` is unchanged: a `token` given twice there is no key at all
(401).
