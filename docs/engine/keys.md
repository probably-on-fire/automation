# The control API's keys (Plan 4, Task 0.2)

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

Each key is 64 hex characters (32 random bytes). A missing key file, or one that does not hold
a key, is made afresh, readable by its user only (mode 0600 on Mac and Linux). The API answers
a request with either key; the audit line says whose key it was (`principal`).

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
- **On Windows, Aired does not check who can read a key file.** The warning and the alarm are
  Mac and Linux only. The installer must set the access list of the folder that holds
  `operator.key` (track G).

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
