# Evani.Link local control API

| Method | Path | Purpose |
|---|---|---|
| POST | `/v1/input/codex` | Full local token only. Status, local grant, stop or one attended action on the selected paired computer. |

| | |
|---|---|
| **Version** | API 1 (`api_version: 1`), Evani.Link 0.6.3 (section 9 is new in 0.6.0; `link_scope`, "Same network only", is new in 0.6.1 and the default from 0.6.2; picture mode and `picture_mode` are new in 0.6.3). Written in BUILD-PLAN M4. |
| **Who uses it** | The `evani-link` command line, the tray / menu-bar app (M10), and later Evani.App (M15). |
| **Owner** | The M4 owner. M10 reads this file; changes go through the M4 owner (BUILD-PLAN 3.4). |
| **Source of truth** | `link/crates/link-api`: `src/routes.rs` (the route table), `src/types.rs` (every JSON shape), `src/error.rs` (errors). A test (`check6_*` in `crates/link-api/tests/m4`) fails if a route here and a route in the router differ. |

The agent (`evani-link-agent`, one per user) serves HTTP/1.1 with JSON. Every route is under `/v1`. There is **no TCP port**: the API is reachable only through a per-user named pipe (Windows) or Unix socket (macOS), and every request needs a token. Nothing here is reachable from a browser, another user or another computer.

---

## 1. Connecting

### 1.1 Where the API is

| System | Address |
|---|---|
| Windows | Named pipe `\\.\pipe\evani-link-<16 hex>`. The hex is the first 8 bytes of SHA-256 over `evani-link/api-pipe/v1\n<user SID>\n<settings folder>`, where the folder is absolute, with `\` separators, lower case, without a trailing `\`. So two settings folders on one PC (two agents, as in M10 check 3) get two pipes, and two users never share one. |
| macOS | Unix socket `<settings folder>/run/api.sock`. The `run` folder is mode 0700, the socket 0600. |

The settings folder is `%LOCALAPPDATA%\Evani.Link` on Windows and `~/Library/Application Support/Evani.Link` on macOS, unless `EVANI_LINK_CONFIG_DIR` names another (the tests use that).

While it runs, the agent also writes **`<settings folder>/api-endpoint.json`** (readable by the user only) and removes it when it stops:

```json
{
  "api_version": 1,
  "agent_version": "0.6.3",
  "address": "\\\\.\\pipe\\evani-link-3f9a0c1d2e4b5a69",
  "pid": 12345,
  "token_file": "C:\\Users\\me\\AppData\\Local\\Evani.Link\\api-token"
}
```

A client that can't compute the pipe name (Node has no call for the user's SID) reads `address` from this file.

### 1.2 The token

`<settings folder>/api-token` holds 64 hex characters (32 random bytes) and a newline. Only the current user can read it: on Windows a protected access list with one entry, the current user; on macOS mode 0600. The agent makes it on first start and keeps it while it is valid.

Send it on every request:

```
Authorization: Bearer 3a7c...64 hex characters...e1
```

A missing, wrong or cut-off token, a token from another settings folder, or any scheme other than `Bearer` gets **401** with `{"error":{"code":"unauthorized",...}}` and `WWW-Authenticate: Bearer realm="evani-link"`, **before** the route is even looked at. Nothing is changed.

**Scoped tokens (room for Evani.App, M15).** The agent can accept extra tokens with a scope. A `read_only` token may call `GET` routes (including `/v1/events`), except `GET /v1/mic/outputs`, `GET /v1/mic/sources/{id}/stream` and `GET /v1/camera/sources/{id}/stream`, which require the full token; any other route answers 403 `read_only_token`. How Evani.App gets its own token is decided in M15. From 0.6.0 the agent also writes **`<settings folder>/api-token-app`** (same format, same protection): a scope-`app` token for Evani.App's sync client, which may call only `/v1/app/*`, `GET /v1/peers`, `GET /v1/status` and `GET /v1/events` (section 9); any other route answers 403 `forbidden`.

### 1.3 Checking the server before talking to it

A program that is not this user's agent could create the pipe name first (a "squatter"). The agent refuses to start in that case (it creates the pipe with `FILE_FLAG_FIRST_PIPE_INSTANCE`), and **every client must check the server before sending anything, even the token**:

1. **Same user.** Windows: `GetNamedPipeServerProcessId` on the open pipe, then the server process's token user SID must equal the client's. macOS: `getpeereid` on the socket must give the client's own user ID.
2. **The expected program.** By default the server process's program file must be named `evani-link-agent.exe` (Windows) or `evani-link-agent` (macOS). A caller that started the agent itself may instead require that exact process ID or program path.

The Rust client (`link_api::Client`) does both and refuses with the `not_our_agent` error. Windows clients must open the pipe with `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION` so a squatter can't impersonate them (the Rust client does).

Node can't call `GetNamedPipeServerProcessId` without a native module. Until M15 decides, a Node client should at least compare `api-endpoint.json`'s `pid` with the agent it expects (for example from the process list), and never send the token to an address that didn't come from `api-endpoint.json` in the user's own settings folder.

### 1.4 Calling it from Node (Evani.App, M15)

Node's `http` client works over both the named pipe and the Unix socket with `socketPath`:

```js
const fs = require('fs');
const http = require('http');
const path = require('path');
const os = require('os');

const dir = process.env.EVANI_LINK_CONFIG_DIR ||
  (process.platform === 'win32'
    ? path.join(process.env.LOCALAPPDATA, 'Evani.Link')
    : path.join(os.homedir(), 'Library', 'Application Support', 'Evani.Link'));
const info = JSON.parse(fs.readFileSync(path.join(dir, 'api-endpoint.json'), 'utf8'));
const token = fs.readFileSync(path.join(dir, 'api-token'), 'utf8').trim();

function call(method, route, body) {
  return new Promise((resolve, reject) => {
    const data = body === undefined ? undefined : JSON.stringify(body);
    const req = http.request({
      socketPath: info.address,          // \\.\pipe\evani-link-... or .../run/api.sock
      path: route,                       // e.g. '/v1/status'
      method,
      headers: {
        Host: 'evani-link',
        Authorization: `Bearer ${token}`,
        ...(data ? { 'Content-Type': 'application/json' } : {}),
      },
    }, (res) => {
      let text = '';
      res.setEncoding('utf8');
      res.on('data', (c) => (text += c));
      res.on('end', () => {
        const json = text ? JSON.parse(text) : null;
        res.statusCode < 300 ? resolve(json) : reject(Object.assign(new Error(json.error.message), json.error));
      });
    });
    req.on('error', reject);              // ENOENT: Evani.Link isn't running
    if (data) req.write(data);
    req.end();
  });
}

// Events: one JSON object per line.
function events(onEvent) {
  const req = http.request({ socketPath: info.address, path: '/v1/events', method: 'GET',
    headers: { Host: 'evani-link', Authorization: `Bearer ${token}` } }, (res) => {
    let buf = '';
    res.setEncoding('utf8');
    res.on('data', (c) => {
      buf += c;
      let i;
      while ((i = buf.indexOf('\n')) >= 0) {
        const line = buf.slice(0, i).trim();
        buf = buf.slice(i + 1);
        if (line) onEvent(JSON.parse(line));
      }
    });
  });
  req.end();
  return req;                             // req.destroy() to stop
}
```

### 1.5 Calling it from Rust

```rust
let client = link_api::Client::for_this_user()?;      // or Client::new(settings_folder)
let status = client.status().await?;                   // errors print as plain sentences
let mut events = client.events().await?;
while let Some(event) = events.next().await { /* ... */ }
```

### 1.6 HTTP rules

- HTTP/1.1. Send a `Host` header (any value; the Rust client sends `evani-link`). One request per connection is fine; keep-alive works too.
- Request bodies are JSON (`Content-Type: application/json`, or no content type), at most 1 MiB. Request objects refuse unknown fields, so a typo is an error, not ignored.
- Answers are JSON (`Content-Type: application/json`), `Cache-Control: no-store`. Answers may gain new fields; clients must ignore fields they don't know.
- Anything meant for a person is in a field called `text`, `message`, `question`, `reason_text` or `explanation`: a plain English sentence or label. Show it as it is.
- IDs: computers (`DeviceId`) are 64 hex characters (the device key), jobs (`JobId`) and pairings (`PairingId`) 32 hex characters. Upper case is accepted; answers use lower case.
- Times are Unix seconds (`*_unix`) or milliseconds (`*_unix_ms`). Sizes are bytes.

---

## 2. Errors

Every error answer has this body, with the HTTP status below:

```json
{ "error": { "code": "unknown_peer", "message": "That computer isn't on the paired list." } }
```

`error` may also carry `retry_after_ms` (a number): the state passes by itself, so ask again after about that many milliseconds. Today only `link_not_ready` sends it.

| Status | `code` | When |
|---|---|---|
| 400 | `bad_request` | Malformed JSON, a missing or unknown field, a value out of range, a bad ID. The message says which. |
| 401 | `unauthorized` | No token, a wrong token, a token from another settings folder. Nothing was changed. |
| 403 | `premium_needed` | Pairing or "open to jobs" without Evani Premium (SPEC 2.2, 4.1). |
| 403 | `read_only_token` | A changing route, or the microphone stream, called with a read-only token. |
| 403 | `forbidden` | Not allowed for another reason (the message says why). |
| 404 | `not_found` | No such route. |
| 404 | `unknown_peer` | No paired computer with that ID. |
| 404 | `unknown_job` | No job with that ID. |
| 404 | `unknown_pairing` | That pairing has ended or never started. |
| 405 | `method_not_allowed` | The path exists with other methods; the `Allow` header lists them. |
| 409 | `conflict` | Not possible right now (cancelling a finished job, confirming before the other computer joined). |
| 409 | `link_not_ready` | **Retryable** (0.5.3). The link to that computer is being made again (reconnecting, shaking hands, waiting for a direct path, updating). The body also has `retry_after_ms` (about 1000): ask again after that long, and keep asking for up to about 30 s. See section 6. |
| 413 | `too_large` | Body over 1 MiB. |
| 415 | `unsupported_media_type` | A body that isn't JSON. |
| 500 | `internal` | Something went wrong inside the agent. |
| 503 | `unavailable` | The agent is starting, stopping or paused and can't do this now. |

Two more codes come from the Rust client, not from the agent: `not_running` ("Evani.Link isn't running on this computer. Start it from the Start menu." on Windows; "... Open it from the Applications folder." on macOS) and `not_our_agent` (the server failed the check of section 1.3; nothing was sent).

---

## 3. Shared shapes

### Path status (SPEC 1.5, 6.3)

Every paired computer shows one of these at all times. `kind` is for code; `text` is the exact wording to show.

| `kind` | `text` |
|---|---|
| `direct_same_network` | Direct, same network |
| `direct_internet` | Direct, internet |
| `direct_this_computer` | Direct, this computer (both agents on one computer: tests, M10 check 3) |
| `relayed_own` | Relayed (your relay) |
| `waiting_for_direct` | Waiting for a direct path |
| `asleep_offline` | Asleep / offline |

```json
{
  "kind": "waiting_for_direct",
  "text": "Waiting for a direct path",
  "reason": "blocked_by_routers",
  "reason_text": "Can't reach MacBook Air directly. Both computers are behind routers that block direct connections.",
  "what_to_try": [
    "Put both computers on the same network.",
    "Turn on IPv6 on your router.",
    "Turn on UPnP on your router, or forward one UDP port to this computer.",
    "Try another network.",
    "As a last resort, turn off \"Direct only\" and use your own relay."
  ]
}
```

`reason` (only while waiting): `still_trying`, `blocked_by_routers`, `introductions_unreachable`, `introductions_off`, `introductions_refused` ("The introductions server turned this computer away."), `firewall`, `not_on_this_network` (0.6.1, "Same network only", see `GET /v1/settings` `link_scope`; `what_to_try` then says only to put both PCs on the same network or to choose "Over the internet"). `asleep_offline` carries `reason_text` "Omen 16 is asleep or offline." and no `reason`.

### Signalling flag (SPEC 6.2)

```json
{ "used": true, "text": "Signalling: hints only",
  "explanation": "The introductions server only helped the two computers find each other. Nothing else went through it." }
```

`used: false` gives `"text": "Signalling: not used"`.

### Open conditions (SPEC 4.1)

```json
{
  "mains_only": true,
  "idle_minutes": null,
  "hours": { "start": 22, "end": 7 },
  "max_cpu_percent": 80,
  "max_gpu_percent": 90,
  "max_ram_percent": 60,
  "max_disk_bytes": null,
  "ask_each_job": false
}
```

Percentages 1 to 100; hours 0 to 23 (`end` before `start` means overnight); `idle_minutes` at most 1440.

### Open status

```json
{ "open": true, "conditions": { "...": "..." }, "paused": null, "running_for": [], "text": "Open to jobs" }
```

`text` is the tray's status line: "Open to jobs", "Closed to jobs", "Open to jobs, paused: the battery is low", or "Running a job for Laptop A".

### Job

```json
{
  "id": "0101...01",
  "direction": "sent",
  "job_type": "selftest.hash",
  "title": "Check the link with a test job",
  "peer": { "id": "a1a1...a1", "name": "Omen 16" },
  "state": "running",
  "state_text": "Running on Omen 16",
  "progress_permille": 420,
  "note": "Hashing 3 of 7 files",
  "queue_position": null,
  "parts": [],
  "declined": null,
  "failed": null,
  "cancelled": null,
  "relayed": false,
  "created_unix": 1763200000,
  "updated_unix": 1763200060,
  "can_cancel": true,
  "can_retry": false,
  "result_folder": null
}
```

- `direction`: `sent` ("Jobs I sent") or `running_for_other` ("Jobs I am running for my other computers"), SPEC 5.6.
- `state` (SPEC 5.1): `offered`, `queued`, `accepted`, `sending`, `running`, `returning`, `done`, `declined`, `cancelled`, `failed`, `paused`.
- `peer`: where it runs (sent) or who sent it; `null` while a sent job is still choosing where to run.
- `parts`: for split jobs, one entry per computer: `{ "peer": {...}, "parts_total": 40, "parts_done": 12, "state": "running" }`.
- `declined`, `failed`: `{ "code": "on_battery", "message": "Omen 16 is on battery and only takes jobs when plugged in." }`. Decline codes are SPEC 4.4's: `not_entitled`, `not_open`, `version_mismatch`, `missing_capability`, `insufficient_resources`, `busy`, `on_battery`, `user_declined`, `policy`, `credential_unavailable`, `relay_not_allowed`, plus `no_reply` (no answer in 30 s). Failure codes: `tool_error`, `insufficient_resources`, `timeout`, `sandbox`, `lost`, `not_entitled`, `other`.
- `cancelled`: `{ "by": "requester", "reason": "Cancelled on this computer." }` (`by` is `requester` or `worker`).
- `relayed`: the job used the owner's relay at some point; show "Relayed (your relay)" in its history (SPEC 6.3).
- `result_folder`: only on a sent job that is `done`: the folder on this computer that holds its result ("Open the result"). Left out otherwise.

### Peer

```json
{
  "id": "a1a1...a1",
  "name": "Omen 16",
  "fingerprint": "A1A1-A1A1-A1A1",
  "os": "windows",
  "link": "ready",
  "link_text": "Linked",
  "path": { "kind": "direct_same_network", "text": "Direct, same network", "reason": null, "reason_text": null, "what_to_try": [] },
  "signalling": { "used": false, "text": "Signalling: not used", "explanation": "..." },
  "version": "0.2.0",
  "open": { "open": true, "text": "Open to jobs" },
  "resources": {
    "cpu_free_percent": 82, "cores": 24, "ram_total_bytes": 32000000000, "ram_free_bytes": 24000000000,
    "gpus": [ { "name": "NVIDIA GeForce RTX 5080 Laptop GPU", "backend": "cuda", "vram_bytes": 16000000000, "vram_free_bytes": 14000000000 } ],
    "disk_free_bytes": 400000000000, "power": "mains", "battery_percent": null,
    "jobs_running": 0, "jobs_queued": 0,
    "text": "Processor 82% free, 24 GB memory free, NVIDIA GeForce RTX 5080 Laptop GPU (14 GB free), plugged in"
  },
  "last_seen_unix": 1763200000,
  "paired_unix": 1763100000,
  "retry_in_secs": 12,
  "next_attempt_at": 1763200012000,
  "attempt": 7
}
```

`retry_in_secs`, `next_attempt_at` (milliseconds since 1970, UTC) and `attempt` are there only while the computer is not linked (plan 1.1 robustness 2): the window shows "Trying again in N s", counting down from `next_attempt_at` itself rather than waiting for a message each second. They are left out once it is linked.

`link`: `connecting`, `authenticating`, `checking_version`, `checking_premium`, `ready` ("Linked"), `update_needed`, `premium_needed`, `reconnecting`, `waiting_for_direct`, `asleep`, `offline`. `resources` is `null` until the computer has sent its reports.

---

## 4. Routes

### `GET /v1/status`

This computer at a glance. No body.

```json
{
  "api_version": 1,
  "agent_version": "0.6.3",
  "build": "build 22bd8a2, 2026-11-16 14:05 UTC",
  "device": { "id": "1111...11", "name": "Desk PC", "fingerprint": "1111-1111-1111", "os": "windows", "os_version": "11", "arch": "x86_64" },
  "introductions": { "mode": "built_in", "servers": ["https://..."], "text": "Introductions: the built-in server helps your computers find each other. It carries hints only, never your files or jobs." },
  "direct_only": true,
  "open": { "open": false, "conditions": { "...": "..." }, "paused": null, "running_for": [], "text": "Closed to jobs" },
  "premium": { "state": "preview_not_checked", "text": "Preview: Premium not checked", "expires_unix": null },
  "firewall": { "state": "ready", "text": "Firewall: Evani.Link is allowed through the firewall.", "fix_available": false, "active_networks": ["Private"], "covered_networks": ["Private", "Domain"] },
  "paused": false,
  "jobs_refused": null,
  "pairings_refused": null,
  "peers_total": 2,
  "peers_linked": 1
}
```

- `introductions.mode`: `built_in`, `own`, or `off` (when "Never use the signalling service" is on).
- `premium.state`: `preview_not_checked` ("Preview: Premium not checked", the M5 stub), `checking`, `active`, `missing`, `expired`.
- `firewall.state`: `ready`, `allowed_by_hand`, `other_copy`, `missing`, `not_checked`, `not_needed`, `blocked_on_network` (since 0.5.3). Show "Fix firewall" when `fix_available` is true.
- `firewall.state` = `blocked_on_network` (since 0.5.3, `fix_available` is `true`): a firewall rule exists but does not cover the network profile this computer is on now (typically the network is set to Public and the rule covers only Private and Domain), so Windows blocks the other computers from reaching this one. `firewall.text` then names both, e.g. "Firewall: your network is set to Public, but Evani.Link's firewall rule covers only Private and Domain, so Windows blocks your other computers from reaching this one on this network. ..."
- `firewall.active_networks` (since 0.5.3): the profiles of the networks this computer is on now, as an array of `"Public"`, `"Private"` and `"Domain"` (Windows' own WSL and Hyper-V networks are ignored). Empty when Windows could not say. Absent from older agents: treat a missing field as `[]`.
- `firewall.covered_networks` (since 0.5.3): the profiles Evani.Link's firewall rules cover, same spelling. Empty when there is no rule. Absent from older agents: treat a missing field as `[]`.
- The agent looks again every 5 minutes, so a change of network is noticed. `evani-link firewall` prints `RESULT role=firewall status=... active=... covered=...`, and the same sentence is in `GET /v1/diagnostics`.
- The fix (the "Fix firewall" button) is `evani-link-firewall add` (Private and Domain, one Windows Yes) or `evani-link-firewall add --public-local`, which adds a second rule, "Evani.Link agent (incoming, Public network, local subnet only)": the Public profile only, and only the local subnet may reach the program. Plain `add` never widens anything to Public by itself.
- `jobs_refused`: a sentence when this computer won't run jobs for others, e.g. because the agent runs as an administrator (BUILD-PLAN M3).
- `pairings_refused`: a sentence when the list of paired computers can't be read or trusted (damaged, cut short, changed outside Evani.Link, missing although one was written, locked or unreadable; or its seal key, or this computer's own key, still missing from the key store after looking again for about 26 s, as a very busy Credential Manager can answer "no entry" for a while). Every computer is then refused (refusal code `trust_list_unreadable`), the file is left exactly as it is, and the window shows the sentence with **Remove all pairings** (`DELETE /v1/peers`), the only way out (BUILD-PLAN M2 robustness 7). Absent from older agents: treat a missing field as `null`.
- `settings_refused` (0.6.2, only when set): a sentence when the link settings file can't be read or trusted. "Same network only" is then on and the file is left as it is until the owner chooses Same network only or Over the internet (`PUT /v1/settings` with `link_scope`). Absent otherwise and from older agents.

### `GET /v1/peers`

The paired computers. No body. Answer: `{ "peers": [ Peer, ... ] }` (section 3).

### `DELETE /v1/peers`

"Remove all pairings": every paired computer is unpaired as in `DELETE /v1/peers/{id}` (each reachable one is told), then a fresh, empty list is written. This also ends a refused list (`pairings_refused`); when this computer's own key was missing from the key store, the key it is running with is kept from then on. No body.

```json
{ "ok": true, "text": "All pairings were removed. Pair your computers again with a new code." }
```

Errors: 500 `internal` with a plain sentence when the settings folder can't be written.

### `DELETE /v1/peers/{id}`

Unpair (SPEC 2.5): the pin is deleted, the other computer is told if reachable, and that computer's cached job files are deleted. No body.

```json
{ "ok": true, "text": "Omen 16 was removed. It can't link to this computer any more." }
```

Errors: 400 `bad_request` (bad ID), 404 `unknown_peer`.

### `POST /v1/peers/{id}/update`

Ask a paired computer on the home network to check the latest signed stable release for its own platform and reopen when idle. No body. Requires build 0.7.15 or later on both computers. The receiver must allow this controller to use its keyboard and mouse, have signed downloads enabled, and allow paired updates without a local prompt. The request carries no URL, command, package or version.

```json
{ "peer": { "id": "a1a1...a1", "name": "Omen 16" }, "version": "0.7.15", "stage": "requested", "text": "Waiting for the other Link app to pick up the request." }
```

`version` identifies the running build. A `requested` acknowledgement means only that the receiver accepted a request. Query `/v1/updates/check` after reconnection to verify installation. An unpaired ID returns 404. A missing receiver or path returns 503. Check status before retrying an ambiguous response.

### `POST /v1/pairing/offer`

"Add my other computer" (SPEC 2.2 step 1). No body. Shows a one-time code, valid 10 minutes and for one use, and the ticket (for pairing across networks; show it as a QR code too).

```json
{
  "id": "fa00...01",
  "role": "offer",
  "state": "waiting_for_other",
  "text": "On your other computer, choose \"Join my other computer\" and type this code within 10 minutes.",
  "code": "4-amber-kite",
  "ticket": "evanilink...",
  "expires_unix": 1763200600,
  "peer": null,
  "question": null,
  "confirmed_here": false,
  "confirmed_there": false,
  "error": null
}
```

`state`: `waiting_for_other`, `connecting`, `checking`, `confirm_needed`, `waiting_for_other_confirm`, `paired`, `failed`, `cancelled`, `expired`. Follow it with `pairing` events or `GET /v1/pairing/{id}`. When `state` is `confirm_needed`, `peer` names the other computer and `question` is "Pair with Omen 16?": show the name and fingerprint and ask. Errors: 403 `premium_needed`.

### `POST /v1/pairing/join`

"Join my other computer" (SPEC 2.2 step 2).

```json
{ "code": "4-amber-kite", "ticket": null }
```

`ticket` only when the two computers are not on the same network. Answer: a pairing session with `role: "join"`. Errors: 400 `bad_request` (empty or over-long code), 403 `premium_needed`.

### `GET /v1/pairing/{id}`

One pairing session, as above. Errors: 404 `unknown_pairing`.

### `POST /v1/pairing/{id}/confirm`

Yes to "Pair with Omen 16?" on this computer (SPEC 2.2 step 5). No body. Answer: the session, now `waiting_for_other_confirm` or `paired`; once `paired`, the computer appears in `GET /v1/peers` and a `link_state` event follows. Errors: 404 `unknown_pairing`, 409 `conflict` (nothing to confirm yet).

### `DELETE /v1/pairing/{id}`

Cancel, or No to the question. No body. Answer: the session with `state: "cancelled"`. Errors: 404 `unknown_pairing`, 409 `conflict` (it already ended).

### `PUT /v1/open`

Turn "Open to jobs" on or off, and set its conditions (SPEC 4.1). Only this computer's own user can do this; no message from another computer can (BUILD-PLAN M3 check 5).

```json
{ "open": true, "conditions": { "mains_only": true, "idle_minutes": 10, "hours": null, "max_cpu_percent": 80, "max_gpu_percent": 90, "max_ram_percent": 60, "max_disk_bytes": 50000000000, "ask_each_job": false } }
```

`conditions` may be left out to keep the saved ones. Answer: the open status (section 3). Errors: 400 `bad_request` (a value out of range), 403 `premium_needed` (turning it on without Premium).

### `GET /v1/settings`

```json
{
  "introductions": { "choice": "built_in", "servers": [] },
  "direct_only": true,
  "own_relay_url": null,
  "never_use_signalling": false,
  "ask_before_peer_update": false,
  "retention_days": 7,
  "cache_cap_bytes": 20000000000,
  "speed_limit_bytes_per_sec": null,
  "keep_awake_for_jobs": true,
  "bind_adapter": null,
  "log_level": "normal",
  "link_scope": "local",
  "settings_version": 2
}
```

- `link_scope` (0.6.1): the Settings choice **"Same network only"** (`local`) or **"Over the internet"** (`internet`). From 0.6.2 the default is `local`: public internet linking stays off until the owner picks `internet`. The agent reads it fail closed: no settings file, a file it can't read, a damaged file, or one holding a value this version doesn't know (in any field) is `local`; such a file is left exactly as it is, `GET /v1/status` `settings_refused` says so, and `PUT /v1/settings` refuses any change (409 `conflict`, with that sentence) until it names `link_scope`, which starts new settings (the old file is kept as `link-settings.json.damaged`). A settings file saved before 0.6.2 (no `settings_version`) moves once to `local`, except on the owner's private relay-trial PCs (introductions `own`), which move once to an explicit `internet`; either way the file is written once with `settings_version` 2. With `local` the agent refuses, at the connection itself and whichever computer dialled:
  - every path through a relay (the introductions server or the owner's own relay), every direct path to an internet address, and every private address outside this computer's own networks (another subnet, or a network reached through a VPN). Only this computer and private or link-local addresses (192.168/16, 10/8, 172.16/12, 169.254/16, fc00::/7, fe80::/10) inside a subnet of one of its non-VPN adapters pass; 100.64/10 does not;
  - a link that moves off the home network while it is up (to a relay or an internet path): it is closed within about 100 ms, not kept, and links again by itself once a home-network path is back;
  - introductions (no introductions server is contacted; `GET /v1/status` `introductions.mode` is `off`), the owner's relay and port mapping;
  - the internet screen view (0.5.0's full-screen view over the internet): a link never counts as the internet, whatever `PUT /v1/input` `network` says;
  - pairing with a computer off this network, on both the joining and the showing side ("Same network only: the other PC is not on this network, so it can't be paired. …").

  The refusal shows in the peer's path status (section 3): `kind` `waiting_for_direct`, `reason` `not_on_this_network`, `reason_text` **"Same network only: the other PC is not on this network."** On the other computer (when it is set to `internet`) the same `reason` comes with "Same network only is on at the other PC, and this PC is not on its network." Both also send a `refused` code `not_on_this_network` (the link closes with QUIC close code 15). Changing `link_scope` takes effect at once (links off this network close within a moment). From 0.6.2, choosing `local` on an agent that started with `internet` also releases the router's port mapping at once and then starts the links again (about a second after the answer; the local API answers again within a few seconds) on a new endpoint bound with no relay connection, no port mapping and no introductions; links on this network come back by themselves. After going back from `local` to `internet`, relays, port mapping and introductions return at the next start of the agent.
- `settings_version` (0.6.2): `2` in settings saved by 0.6.2 and later; absent (`0`) in older files. Read only: `PUT /v1/settings` refuses it as an unknown field.
- `bind_adapter`: "Use only this network adapter" (robustness 4): a `name` from `GET /v1/adapters`, or `null` for any (the default and the recommended choice). When set, Evani.Link binds to and advertises only that adapter's addresses. Takes effect when the agent next starts its network (a restart, a wake or a network change).
- `log_level`: `normal` or `debug` ("Detailed log for 1 hour", robustness 9). `debug` comes with `log_level_until_unix` and returns to `normal` by itself when that time comes or the agent restarts. Secrets stay masked at both levels.
- `introductions.choice`: `built_in` (n0's public servers in test builds, Evani's own in release builds, M11a) or `own` with 1 to 8 `https://` `servers`, tried in order.
- `direct_only`: "Direct only" (SPEC 6.3). Turning it off should show the one-time explanation first.
- `own_relay_url`: the owner's relay, used only when "Direct only" is off.
- `never_use_signalling`: "Never use the signalling service" (SPEC 6.2). When on, no introductions server is contacted at all, whatever `introductions` says.
- `ask_before_peer_update`: "Ask me before my other computer updates this one" (SPEC 3.4).
- `retention_days`: how long a result waits to be collected (1 to 365, SPEC 5.4).

### `PUT /v1/settings`

Change some settings. Send only the fields to change; the answer is all settings.

```json
{ "direct_only": false, "own_relay_url": "https://relay.example.net" }
```

`own_relay_url: ""` removes the relay; `speed_limit_bytes_per_sec: 0` removes the limit; `bind_adapter: ""` goes back to any adapter; `{"link_scope": "local"}` turns on "Same network only" and `{"link_scope": "internet"}` turns it off (0.6.1). Errors: 400 `bad_request` (an unknown field, an address that doesn't start with `https://`, `own` with no servers, retention out of range).

### `PUT /v1/paused`

The tray's "Pause Evani.Link": the computers stay paired; links and jobs wait. Added for M10.

```json
{ "paused": true }
```

Answer: `{ "paused": true, "text": "Evani.Link is paused. Your computers stay paired; links and jobs wait." }`. A `status` event follows.

### `POST /v1/cache/clear`

The Settings screen's "Clear cache". No body. Added for M10. Answer: `{ "freed_bytes": 1500000000, "text": "Cleared the cache (1.5 GB freed)." }`.

### `POST /v1/setup/keychain`

Requires the full local token. The Mac app sends `{"action":"status"}` to check the running agent’s mode without reading any secrets. The response is the JSON string `"separate"`, `"single"` or `"unavailable"`. Only an explicit local choice sends `{"action":"combine"}`. This asks the agent to add one item in the user’s Mac Keychain with the two independent keys it already used to open a verified pairing list. It keeps both original items for rollback. There are no passwords or keys in a request or response. A marker called `keychain-v1.enabled` is empty. The next launch reads the combined item once. A missing expected item, damaged item or cancelled request stops startup without falling back to the original two prompts. The app’s existing explicit purge removes all three items. Test folders, Windows and unpaired Macs have no conversion option.

### `POST /v1/quit`

The tray's "Quit": the agent says goodbye (`quitting`) to every computer and stops after answering. No body. Added for M10. Answer: `{ "ok": true, "text": "Evani.Link is stopping." }`.

### `GET /v1/jobs`

Both lists of SPEC 5.6. No body.

```json
{ "sent": [ Job, ... ], "running_for_others": [ Job, ... ] }
```

### `POST /v1/jobs`

Send a job.

```json
{
  "job_type": "selftest.hash",
  "title": "Hash my folder",
  "params": [ { "name": "rounds", "value": { "int": 3 } } ],
  "inputs": ["C:\\data\\folder"],
  "run_on": "a1a1...a1",
  "direct_only": true,
  "time_limit_secs": 43200,
  "expected_secs": 1800,
  "expected_result_bytes": 2000000000
}
```

- `job_type`: a known job type (lower-case letters, digits, `.`, `_`, `-`; at most 64 characters).
- `params`: typed values, never a command line: `{ "text": "..." }`, `{ "int": 3 }`, `{ "float": 0.5 }`, `{ "bool": true }`, `{ "input_path": "relative/path" }`. At most 256.
- `inputs`: files or folders on this computer (at most 10,000).
- `run_on`: "Run this on" a paired computer; left out, the mesh chooses (SPEC 10.4).
- `direct_only`: require a direct path for this job even if relaying is allowed.
- `time_limit_secs` (optional, since 0.5.3): how long the job may run, in seconds of run time (time paused or while the computer sleeps doesn't count). 1 to 86400 (24 hours); more is `400 bad_request`. Left out or `0`: three times `expected_secs` plus 300 if that is given, else **the job type's own default** on the other computer (`blender.render` 12 hours, `selftest.hash` 6 hours, others 1 hour). Before 0.5.3 every API job got 300 seconds. When the time is up the job fails with `failed.code = "timeout"`; a running job can be stopped any time with `POST /v1/jobs/{id}/cancel`.
- `expected_secs` (optional, since 0.5.3): your guess of the run time in seconds (at most 86400). Used for the other computer's queue estimate and, when `time_limit_secs` is left out, for the limit.
- `expected_result_bytes` (optional, since 0.5.3): how big the result folder will be. The other computer reserves room for inputs + result, declines (`insufficient_resources`) if its free disk or the owner's "Disk space for jobs, at most" can't hold it, and allows the job's folder that much. Left out: inputs + 256 MiB + 5 %.

The other computer always keeps its own ceiling: 24 hours of run time, and the owner's memory, graphics and disk settings, whatever the request says. The three fields can be left out of the body entirely (a body from before 0.5.3 works unchanged); an older agent rejects a body that contains them, so send them only to a 0.5.3 agent (`GET /v1/status` `version`).

Answer: the new job (usually `offered`). Errors: 400 `bad_request`, 404 `unknown_peer` (`run_on`), 403 `premium_needed`.

### `GET /v1/jobs/{id}`

One job, from either list. Errors: 404 `unknown_job`.

### `POST /v1/jobs/{id}/cancel`

Cancel (SPEC 5.5). Either side may. No body. Answer: the job, `cancelled`. Errors: 404 `unknown_job`, 409 `conflict` (already finished).

### `POST /v1/jobs/{id}/retry`

Offer a declined, cancelled or failed job again (same ID). No body. Answer: the job, `offered`. Errors: 404 `unknown_job`, 409 `conflict` (not a sent job that ended that way).

### `POST /v1/updates/check`

Compare running app builds on the home network without starting an update. No body. Earlier agents used the pairing protocol here. A missing `update` result means the running build is unavailable. The newest version is the highest running version observed in this check.

```json
{
  "current_version": "0.7.15",
  "newest_version": "0.7.15",
  "text": "This computer runs Evani Link 0.7.15.",
  "peers": [
    { "peer": { "id": "a1a1...a1", "name": "Omen 16" }, "version": "0.7.15", "compare": "same",
      "update": "ready", "text": "Ready for a signed update." }
  ]
}
```

Possible comparisons are `same`, `older`, `newer` and `unknown`. Update states are `ready`, `local_only`, `approval_required`, `requested`, `checking`, `waiting`, `installing`, `current` and `failed`.

### `POST /v1/updates/report`

The receiving tray acknowledges a pending request with its local write token and a short-lived ticket. The agent checks the live pairing, direct path and local permission at each transition. Invalid, stale or out-of-order transitions return 409. This route cannot create a request or select an installer.

```json
{"ticket":"00000000000000000000000000000000","state":"checking"}
```

### `GET /v1/stats/connections`

The connection log summed up (BUILD-PLAN M2): our own direct-path rate. Nothing is sent anywhere. No body.

```json
{
  "attempts": 20, "direct_same_network": 14, "direct_internet": 4, "direct_this_computer": 0,
  "relayed_own": 0, "no_direct_path": 2, "direct_percent": 90.0, "median_secs_to_direct": 1.4,
  "port_mapping_worked": 3, "ipv6_available": 12, "introductions_used": 6,
  "no_direct_reasons": { "blocked_by_routers": 2 },
  "since_unix": 1763100000,
  "text": "20 connection attempts, 90% direct. A direct path took 1.4 s (median)."
}
```

### `GET /v1/log`

The local record (SPEC 7.4): connections with their path type and whether signalling was used, jobs sent and run, updates, credential names, pairing and settings changes. Query: `since` (only entries with a larger `seq`) and `limit` (default 200, at most 1000), e.g. `/v1/log?since=41&limit=100`.

```json
{
  "entries": [
    { "seq": 42, "time_unix_ms": 1763200000123, "kind": "connection",
      "peer": { "id": "a1a1...a1", "name": "Omen 16" },
      "text": "Linked to Omen 16: Direct, same network. Signalling: not used." }
  ],
  "next": 42
}
```

`kind`: `connection`, `job_sent`, `job_run`, `update`, `credential`, `pairing`, `settings`, `agent`. Pass `next` as `since` to get only newer entries. Errors: 400 `bad_request` (`since` or `limit` not a whole number).

### `GET /v1/events`

A stream of JSON objects, one per line (`Content-Type: application/x-ndjson`), for as long as the connection stays open. The first line is always `connected`. A quiet stream gets `keepalive` every 15 s; treat 45 s of silence as "the agent stopped answering". New event types may appear: skip any `type` you don't know.

The stream subscribes before it answers, so anything that happens after you receive the answer headers reaches you. A client that reads too slowly gets `lagged`, then the stream carries on; fetch the state again.

#### `connected`

`{"type":"connected","api_version":1,"agent_version":"0.5.3"}`

#### `keepalive`

`{"type":"keepalive"}`

#### `lagged`

`{"type":"lagged","missed":12}`: this client missed 12 events. Fetch `/v1/status`, `/v1/peers` and `/v1/jobs` again.

#### `status`

`{"type":"status","status":{ Status }}`: Premium, firewall, paused or another `GET /v1/status` field changed.

#### `link_state`

`{"type":"link_state","peer":{ Peer }}`: a paired computer's link state, path, signalling flag, open state or resources changed, or a computer was just paired. Arrives within 1 s of the change (BUILD-PLAN M4 check 5).

#### `peer_removed`

`{"type":"peer_removed","peer_id":"b2b2...b2"}`

#### `pairing`

`{"type":"pairing","pairing":{ PairingSession }}`: pairing progress on either side, including `confirm_needed` with the question.

#### `job`

`{"type":"job","job":{ Job }}`: a job was sent, changed state or made progress.

#### `open`

`{"type":"open","open":{ OpenStatus }}`: "Open to jobs" changed (from the CLI, the tray, or by itself on low battery). M10 check 4: the tray follows this within 1 s.

#### `settings`

`{"type":"settings","settings":{ Settings }}`

#### `update`

`{"type":"update","update":{ UpdateProgress }}`: progress of an update of this computer (`peer: null`) or of another one.

#### `signed_update`

The receiving agent signals its tray with a local ticket and the paired computer's ID and name. The ticket expires if the tray is absent or the connection closes.

#### `log`

`{"type":"log","entry":{ LogEntry }}`: a new line in the local record.

---

## 5. For the agent (Rust)

The agent implements `link_api::Core` (one async method per route) on top of `link-core`, `link-trust`, `link-jobs` and `link-update`, keeps one `link_api::EventBus`, publishes every change on it, and mounts the server:

```rust
let server = link_api::ApiServer::start(link_api::ServerConfig::new(settings_folder), core).await?;
// ... on exit:
server.shutdown().await;
```

The server checks the token, route, scope, IDs and request bodies before calling `Core`, so a `Core` method gets well-formed input only. `link_api::FakeCore` is an in-memory `Core` with sample data (`FakeCore::demo()`) for M10's mock.

---

## 6. Screen sharing (the contract for Evani.App)

Watch another paired computer's screen over the Evani.Link connection (Iroh QUIC, direct path, same network only). Nothing else carries the pictures: no other service, port, runtime or SDK. Rules the agent enforces:

- Ordinary screen grants start off. The local owner can explicitly remember one home pairing with `PUT /v1/screen/share`. Link restores only the approved choices for that specific pairing.
- **Only paired computers** get an answer. The sharing agent checks the asking computer against its paired list (and refuses everyone while the list is refused) **before** it reads anything else or sends one picture. An unpaired computer can't even connect (SPEC 2.4).
- **Home network only**: both computers must be linked on a direct path on the same network (`Direct, same network`; `Direct, this computer` in tests). Over the internet or a relay, watching is refused with a plain sentence.
- No audio, no remote control, nothing is recorded or saved by either agent.

Typical use (the "Receive from Evani PCs" panel):

1. On opening the panel and on **Look again**: `GET /v1/screen/sources`. Empty list: show `text` (it says to open Evani on the other PC and turn on sharing) and a **Look again** button.
2. Follow `screen_sources` events from `GET /v1/events`: a computer that turns sharing on or off is announced at once, so the list updates without polling.
3. On picking a source: `GET /v1/screen/sources/{id}/stream?codec=h264,jpeg`; show pictures until the `ended` record or until you close the request (the last local viewer releases the shared watch).
4. "Share this screen" toggle: `GET` / `PUT /v1/screen/share`; follow `screen_share` events (they also say who is watching).

### `GET /v1/screen/share`

"Share this screen" on this computer, and who is watching it. No body.

```json
{ "sharing": true,
  "watchers": [ { "id": "b2b2...b2", "name": "Omen 16" } ],
  "text": "Omen 16 is watching this screen." }
```

`text`: "This screen isn't shared.", "Sharing this screen with your paired computers on this network.", "Omen 16 is watching this screen." or "2 computers are watching this screen."

Build 0.7.10 adds `sound` (computer sound included with this screen session), optional `screen_to` (the selected screen recipient) and optional `sound_to` (the separate speaker recipient). Each recipient has `id` and `name`. Older agents omit these fields. A speaker can be enabled while `sharing` is false.

Also, when known: `quality` (`best`, `balanced` or `low_delay`) and `encoder`, the graphics card's video encoder this computer shares with (for example `"NVIDIA (NVIDIA H.264 Encoder MFT)"`), absent when it has none that works now.

**Picture mode (0.6.3).** Evani.Link makes video (H.264) only on the graphics card: NVIDIA's encoder called directly, or any card's (NVIDIA, AMD, Intel) through Windows' Media Foundation. There is no software video encoder. A computer whose card has no video encoder, or whose encoder doesn't open, sends its screen as pictures (JPEG, up to 1920 × 1080 at 30 a second): picture mode. Every viewer shows pictures, older ones too. If the card's encoder stops part way through a watch, that watch starts again by itself (a `stalled` record, then a new `started` with `"codec":"jpeg"` on the same open stream) and carries on in picture mode; for a minute after, new watches are in picture mode too. While a computer is in picture mode its share state says so in one short plain line, `picture_mode`, for the screen card:

- `"Using picture mode: this computer has no video chip support"` (no graphics card video encoder), or
- `"Using picture mode: this computer's video chip stopped for a moment"` (its encoder failed in the last minute).

`picture_mode` is absent while the card's encoder can be used, and from agents before 0.6.3. Such a computer lists only `jpeg` in its `codecs` (`GET /v1/screen/sources` on the other computers).

`reconnect_to` identifies the saved Home pairing even while offline. `reconnect_screen`, `reconnect_sound` and `reconnect_speaker` describe the saved picture, included sound and independent speaker choices. Live fields describe what is available now.

### `PUT /v1/screen/share`

The optional `reconnect` choice requires a named `to` computer. With the full local token, `{"sharing":true,"sound":true,"to":"<DeviceId>","reconnect":true}` saves one trusted home connection. Use `sharing:false` with that opt-in for a connection without a picture. A manual screen stop leaves the saved picture off. `{"sharing":false,"to":"<DeviceId>","reconnect":false}` ends the remembered connection. A different target cannot silently replace an existing one. The local agent checks its own identity, pairing and pairing time, current network path and pause state before resuming. Unpairing clears the grant. These requests never issue a Codex control lease.

Send `{"sharing":true,"to":"<DeviceId>","sound":true}` for a Home session with one paired computer on a direct link. The optional `quality` field sets the saved picture quality. Omitting `to` keeps the current scope for a running session. Starting from off without `to` uses the general Screens switch. Omitting `sound` starts with pictures alone or preserves a running session’s choice. A legacy `{"sharing":true}` request cannot enable sound by itself. The response has the same shape as `GET /v1/screen/share`. This write requires the full local token.

A named session grants the selected computer this screen independently of older combined settings. `{"sharing":false}` ends this session and its included sound. Any viewer losing access receives `ended` with `sharing_stopped`. Existing combined **Allow peripherals** grants, remote-control views and explicitly enabled separate speakers have their own lifetimes. Switching **Allow peripherals** off for a computer also revokes its named screen and speaker grants. Check `watchers` for current viewers.

### `PUT /v1/screen/sound`

With the full local token, send `{"to":"<DeviceId>"}` to allow a selected paired computer on a direct link to play this computer’s output without a picture. Send `{"to":null}` to stop this independent grant. The response is the updated `ShareState`. This request changes neither microphone access nor screen sharing. A screen that includes sound can still supply sound to a viewer while it is watching. Ordinary session grants clear when the agent exits. A named Home connection remembers its independent speaker selection. Use `temporary:true` for a pointer-following route that must leave the saved speaker choice unchanged.

The same authenticated route accepts `{"home":{"peer":"<DeviceId>","device":"output","here":true}}` for the one saved Home connection. Choose `output` or `microphone`. Set `here` to true for this computer and false for the peer. Send only this operation, without a destination or temporary route. Each choice has a separate revision. The response and `screen_share` events expose `output_here`, `microphone_here` and `audio_confirmed`. Confirmation means the other paired agent reported matching choices. The sender's `sound_status` indicates audio activity separately. The exchange is limited to the direct Home pair and cannot grant microphone access, enable a stopped device or install a driver.

### `GET /v1/screen/sources`

Asks every linked computer on this network, now, whether it shares its screen ("Look again"); answers within about 3 s even when one doesn't answer. No body.

```json
{ "sources": [
    { "peer": { "id": "a1a1...a1", "name": "Omen 16" },
      "width": 1920, "height": 1080, "codecs": ["h264", "jpeg"],
      "text": "Omen 16 · 1920 × 1080" } ],
  "looked_at": 1,
  "checked_unix_ms": 1763200000123,
  "text": "Omen 16 is sharing its screen." }
```

Only computers sharing now are listed. `looked_at`: linked computers on this network that were asked. With none sharing, `sources` is empty and `text` is: "No Evani PC is sharing its screen right now. Open Evani on the other PC and turn on Share this screen, then press Look again." `codecs` lists what that computer can send now, best first (`h264` on Windows with a graphics card video encoder, `jpeg` everywhere: see Picture mode under `GET /v1/screen/share`).

### `GET /v1/screen/sources/{id}/stream`

Watches the computer `{id}` (a `DeviceId`). Query (all optional):

| Name | Default | Meaning |
|---|---|---|
| `codec` | `h264,jpeg` | What this viewer can show, best first: `h264`, `jpeg`, or both. Ask for `jpeg` only if you can't decode H.264. |
| `max_fps` | `30` | Pictures a second at most, 1 to 60. The sender lowers its quality by itself when the link or the viewer is slower, and the rate drops rather than a delay building up. |
| `max_width`, `max_height` | `1920`, `1080` | The screen is scaled down (never up) to fit, keeping its shape. 160 to 7680, 120 to 4320. |

Errors before the stream starts (JSON, as in section 2): 400 `bad_request` (bad ID or query), 404 `unknown_peer` (not paired), 409 `link_not_ready` (**retryable**, 0.5.3: the link to that computer is not ready for a moment; see "A watch survives link blips" below), 409 `conflict` (not on a direct path with it, not sharing, or already watched by as many computers as it allows; the message says which, for example "Omen 16 isn't sharing its screen. Turn on "Share this screen" on Omen 16."), 503 `unavailable` (no answer from it).

Success: **200** with `Content-Type: application/x-evani-screen`, a stream of binary **records** for as long as you keep the request open:

```
record  = length (4 bytes, big-endian: the bytes after these 4) + body
body[0] = 1  JSON record:    the rest is one UTF-8 JSON object
body[0] = 2  picture record: a 30-byte header, then the picture
```

Picture record header (big-endian):

| Offset | Size | Field |
|---|---|---|
| 0 | 1 | `2` |
| 1 | 1 | flags: bit 0 = key picture (a decoder can start here) |
| 2 | 2 | width |
| 4 | 2 | height |
| 6 | 8 | `seq`: always going up. A gap means pictures were dropped in transit or by a slow local reader. The picture after a gap is a key picture |
| 14 | 8 | `pts_us`: microseconds since the first picture (use as the WebCodecs timestamp) |
| 22 | 8 | `captured_unix_ms`: when the screen was captured, on the sharing computer's clock |
| 30 | rest | the picture: one H.264 access unit in **Annex-B** form (start codes; each key picture carries its SPS and PPS), or one JPEG |

JSON records:

- First, always: `{"type":"started","codec":"h264","codec_string":"avc1.42E028","width":1920,"height":1080,"fps":30,"source":{"id":"a1a1...a1","name":"Omen 16"}}`. `codec_string` is empty for JPEG.
- Last: `{"type":"ended","reason":"sharing_stopped","message":"Omen 16 stopped sharing its screen."}`. `reason`: `sharing_stopped`, `capture_failed`, `closing` (Evani.Link on that computer is quitting), `error`. Show `message`. The stream then closes. New fields and record types may appear: skip what you don't know.

From 0.4.0 (older viewers skip all of these):

- `started` also says how the pictures travel: `"transport":"fast"` (a connection of their own between the two computers, when both are 0.4.0 or later: a late picture is given up instead of holding the rest back) or `"classic"` (the link's own stream, as before); with `"fast"` also `"encoder"` (plain words, for example `"NVIDIA GeForce RTX 5080 Laptop GPU, direct"`) and `"hardware"` (true when the graphics card encodes).
- Once a second, `stats`: `{"type":"stats","transport":"fast","encoder":"…","hardware":true,"fps":60,"kbps":11800,"latency_ms":{"p50":14.2,"p95":21.0,"max":33.1},"stages_ms":{"capture":0.3,"encode":2.0,"send":0.1,"network":3.2,"receive":0.1},"expected":60,"delivered":60,"dropped":0,"late":0,"skipped":0,"repeated":0,"keys":0,"rtt_ms":2.1,"clock_offset_ms":-3.4,"total_expected":3600,"total_delivered":3598,"dropped_percent":0.06,"reconnects":0}`.
  - `latency_ms`: from the screen showing a picture to its hand-over to this stream (median, 95th percentile, worst), with the two computers' clock difference taken out (`clock_offset_ms`, from ping round trips; `rtt_ms` is the best recent one). `null` until the first round trip is back, and always `null` with `"classic"` (no clock exchange there).
  - `stages_ms`: averages per picture on the sharing computer (`capture` = copy and scale, `encode`, `send` = waiting to go out), on the `network`, and here (`receive` = putting pictures in order).
  - `fps` = `delivered` pictures in this second; `expected` = `delivered` + `dropped` (given up on the way or here) + `skipped` (not made because the network was behind). `repeated`: the same picture again (a still screen). `dropped_percent` is over the whole watch. A summary is left out when the viewer reads slowly, never queued.
  - With `"classic"` only `fps`, `kbps`, `delivered`, `keys`, `total_delivered` and `"latency_ms":null`.
- `{"type":"stalled","reason":"link_not_ready","retrying":true,"waited_ms":4000,"gives_up_in_ms":26000,"message":"The pictures from Omen 16 stopped; connecting again."}`: nothing arrived for 1.2 s, or the sharing side ended these pictures to start them again. Evani.Link makes the connection again by itself (a try every 0.4 s, for up to 30 s, then `ended`); keep the stream open and show "Reconnecting…". It repeats about once a second until the pictures are back. From 0.5.3 it also says `reason` (`pictures_stopped`: the network dropped; `link_not_ready`: the link between the computers is not ready, or the other computer answered "not on this network" while its view of the link caught up; `sender_restarted`: the sharing computer's encoder restarted, its picture quality changed or the connection's path changed; `sender_busy`: it can't make pictures for a moment), `retrying` (always `true`), `waited_ms` (how long this has lasted) and `gives_up_in_ms` (how long it will still try). Older agents send only `type` and `message`.
- `{"type":"resumed"}`: the pictures are back, same size and encoding; the next picture is a key picture and `seq` and `pts_us` carry on. When the size or encoding changed, a new `started` record comes instead: start the decoder again.

**A watch survives link blips (0.5.3).** A link that is "not ready" for a few seconds (the link dials again at once and then every second; a hand-shake takes a second or two) no longer ends a watch.

- *Starting a watch.* The sharing computer waits up to 5 s for a link that is only reconnecting before it answers. If it is still not ready, the request fails with 409 **`link_not_ready`** and `retry_after_ms: 1000`. Treat that as retryable: show "Reconnecting…" and ask again after `retry_after_ms`, for up to about 30 s, then show the message. The other 409 answers (`conflict`: not sharing, not on a direct path, too many watchers) are not blips; a person has to change something.
- *During a watch.* A drop of the network, a link that is not ready, an encoder restart, a change of picture quality and a change of path between direct and relay all give `stalled` records and then `resumed` (or a new `started`) on the **same open stream**. You do not need to ask again. Only `ended` with `sharing_stopped`, an `error` after 30 s without a connection, or an agent that is closing, is final; if you see `ended` with another reason right after a `stalled`, you may start a new stream (the tray's windows do).
- *`NotSameNetwork`.* The sharing side's refusal for a real mismatch only: the link is Ready but on a relay, or the screen connection goes over the internet. A watch that is already running treats even that as a blip for 30 s, because the proof that both computers share a network was there a moment ago.
- *Agents before 0.5.3* (Evani.App's pinned 0.4.1) answer a not-ready link with 409 `conflict` or `ended` and a message like "needs a direct link between the two computers". Until the new state is there, treat a 409 `conflict` **while the computer is still on the paired list** (`GET /v1/peers` lists it) as retryable for up to 30 s too, and treat an `ended` with reason `error` as a reason to start a new stream.
- *Log.* The agent logs each transition as counts and reasons only (reason, tries, milliseconds, reconnects so far), never pictures or content.

Showing it in a web view or Electron (Chromium):

```js
// H.264 with WebCodecs (no description: Annex-B).
const decoder = new VideoDecoder({
  output: (frame) => { ctx.drawImage(frame, 0, 0, canvas.width, canvas.height); frame.close() },
  error: (e) => console.warn(e),
})
// on "started": canvas.width = msg.width; canvas.height = msg.height
decoder.configure({ codec: msg.codec_string, optimizeForLatency: true })
// on each picture record (skip pictures until the first key picture):
decoder.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp: ptsUs, data: picture }))

// JPEG: each picture stands alone.
const bmp = await createImageBitmap(new Blob([picture], { type: 'image/jpeg' }))
ctx.drawImage(bmp, 0, 0); bmp.close()
```

From Node (Evani.App's main process), read the stream with `http.request({ socketPath, path: '/v1/screen/sources/<id>/stream?codec=h264,jpeg', ... })` as in section 1.4, split it into records by their 4-byte length, and pass each record (an `ArrayBuffer`) to the window; `req.destroy()` stops watching. The tray window's `link-tray/ui/screens.js` is a complete reference viewer (both codecs).

**Local viewers in build 0.7.10.** Each local app opens its own HTTP request. The receiving agent shares one remote watch per computer across up to 16 local viewers. The `stats.local_viewers` field reports the local count. A new viewer receives the current description and starts at a key picture. If the combined codec, size or frame rate limits require a change, the viewers receive a new `started` description. An incompatible request fails without replacing the existing view. A slow reader has a bounded queue and must resynchronise at a key picture. Closing one request leaves the others running. Closing the final request releases the remote watch.

Build 0.7.11 adds an optional `sound_status` object to local `ShareState` responses and events. It maps receiver IDs to `opening`, `quiet`, `sending` or `unavailable`. An enabled grant alone has no entry. The sender reports `sending` after successfully writing an audio block with signal. A quiet period returns it to `quiet`. A device error remains visible until another attempt or a grant change. Playback volume, local mute and whether the sound was heard remain local to the receiver.

### `GET /v1/screen/sources/{id}/sound`

Requires the full local token and an open picture watch for this computer. A request without an active watch returns 409. Closing the last picture reader also releases its associated sound readers. For an independent speaker, append `?standalone=1`. This permits a local request to remain open without a picture. Only the sender can grant sound. Without a watching computer the sender requires a matching separate speaker grant. Several local readers can use the same incoming audio stream. Close just your audio request to mute your output.

Success returns `application/x-evani-audio`, with the same four-byte big-endian record lengths as the picture stream. Kind 1 contains JSON. A `started` record declares `pcm_s16le`, 48,000 Hz, two channels. A `paused` record with `sound_off` means to wait for the sender. Skip `idle` records. An `ended` record gives the reason, including `unsupported` for an older sender or `unavailable` for a capture problem. Sound failure leaves the picture open.

Kind 3 carries a 26-byte header. Byte 1 has bit 0 set after a gap. Three unsigned 64-bit big-endian integers at offsets 2, 10 and 18 contain sequence, presentation time in microseconds and capture time in Unix milliseconds. The payload is 960 interleaved stereo frames (3,840 bytes, 20 ms) of signed little-endian 16-bit samples. The microphone uses a separate permission and stream.

### `POST /v1/screen/sources/{id}/key`

Asks the computer `{id}` for a **key picture** on the stream you have open (from 0.4.0). No body. Answers `{"asked":true}`; the key picture then comes on the stream as the next picture record or one soon after (flags bit 0), with no new `started`.

Why you need it: from 0.4.0 a sharing computer with an NVIDIA card makes a key picture only at the start, after lost pictures, and when asked (the other encoders still add one every 2 to 4 seconds; a key picture is many times the size of the others, so regular ones cost smoothness). A decoder that starts in the middle of the pictures (a second reader, a decoder that was restarted) can't begin until one comes, so ask once when it starts, and again after a second if none came. One ask serves every reader; on a screen connection, asking more often than every 0.2 s changes nothing.

Errors: 400 `bad_request` (bad ID), 404 `unknown_peer` (not paired), 409 `conflict` (no stream of that computer's screen is open through this API: "Omen 16's screen isn't being watched right now."), 403 `read_only_token`. An agent before 0.4.0 answers 404 `not_found` (no such route): it sends a key picture every 2 seconds by itself, so start from the next one.

#### `screen_share`

`{"type":"screen_share","share":{ ShareState }}`: "Share this screen" changed on this computer, or a computer started or stopped watching it. Same shape as `GET /v1/screen/share`.

#### `screen_sources`

`{"type":"screen_sources","sources":{ ScreenSources }}`: a paired computer on this network started or stopped sharing (it tells the others at once), went away, or "Look again" ran. Same shape as `GET /v1/screen/sources`; replace the list you show.

## 7. Shared keyboard and mouse, and Paste from

The Home view uses a single change per `PUT /v1/input`, for example `{"share":{"id":"<paired computer ID>","device":"keyboard","allowed":true}}`. Since build 0.7.18, `keyboard_mouse` changes the outgoing keyboard and incoming control flags together for that peer. The individual choices are `keyboard` to send local input to the selected computer, `control` to allow that computer to control this one, and `clipboard` to allow automatic clipboard exchange with it. These requests cannot contain other patch fields. A peer’s `sharing.keyboard` and `sharing.clipboard` describe the active outgoing choices. Its `allowed` and the local `enabled` switch govern incoming control. The first per-computer change keeps the other active choices and leaves inactive grants off. Newly paired computers then start with both outgoing switches off. Older agents lack `sharing`. The legacy global controls below remain available under More.


One mouse and keyboard work across paired computers: push the pointer through the shared edge and it carries on on the other computer; push it back and it returns. What was copied on one computer can be pasted on another. Everything travels on the paired Evani.Link connection (`link-input`; pointer moves as datagrams, everything else on a reliable stream).

Both switches start **off** on every computer and need Evani Premium (`premium_needed` otherwise). A paired computer may control this one, or paste what was copied here, only when it is ticked (`allowed`) **on this computer**. The release hotkey (default `Ctrl+Alt+Esc`) works on both computers. Nothing is injected while the screen is locked or a secure screen is up; Ctrl+Alt+Delete is never sent; every key is let go after about a second of silence or when the link drops. Windows running as administrator and the lock screen can't be controlled yet.

### `GET /v1/input`

Mac build 0.7.1 adds `accessibility_trusted` (the running Mac agent's own
non-prompting permission check, omitted on other platforms) and `capture_ready`
(a running listener with permission). When enabled but unavailable, the
local API reports `waiting_permission` or `capture_error` instead of `ready`.
The peer's `state` is outgoing, and its `allowed` flag is incoming. Neither
one authorizes the separate Codex desktop controls.

`InputState`: `enabled` ("Share keyboard and mouse"), `clipboard` ("Share what I copy"), `hotkey`, `swap_ctrl_cmd`, `premium`, `mode` (`off`, `ready`, `controlling`, `controlled`), `other` (`{id, name}` while controlling or controlled), `peers` (each paired computer: `id`, `name`, `os`, `side` = `left`/`right`/`above`/`below`/`none`, `allowed`, `linked`, `state` = `off`/`offline`/`connecting`/`ready`/`refused`/`controlling`/`controlled_by`, `text`, `saved`, `screen`), `text` (the sentence at the top), `problem`, `notice`, `limits` (the small print), `screen` (this computer's monitors now), `last_saved` (the newest arrangement save among this computer's pairs, for "Last saved … on …").

A `screen` is a list of monitors `{x, y, w, h, scale_pct}` in that computer's own desktop pixels (empty: not known yet; the window draws 16:9). A paired computer's `screen` is what it sent the last time the two linked. `saved` is `LayoutStamp` `{version, saved_unix_ms, by, by_name}` or `null` (never saved).

**One arrangement for both computers** (0.5). Every save of a `side` is stamped: `version` one more than the newest version seen for the pair, the time, and the computer. When two paired computers link up, and after every save while linked, they swap their saved `side` for each other (and their monitors) on the input stream, and both keep the newest save: the higher `version`, then the later `saved_unix_ms`, then the larger computer ID. The other computer takes it mirrored (if B is to the right of A, then on B, A is to the left), so both show the same arrangement and the same `last_saved`. An older Evani.Link doesn't take part; nothing changes on either computer. `allowed` is never swapped: each computer decides who may use it.

### `PUT /v1/input`

Body `InputPatch`: any of `enabled`, `clipboard`, `hotkey` (like `Ctrl+Alt+Esc`; at least two modifiers), `swap_ctrl_cmd`, and `peers: [{id, side?, allowed?}]`. Answers the new `InputState`. A `side` is saved with a new `LayoutStamp` (even when it is the same side) and goes to that computer at once when it is linked. A computer that isn't paired is `unknown_peer`; turning a switch on without Premium is `premium_needed`; a bad hotkey is `bad_request` with a sentence.

### `POST /v1/input/codex`

Full local access only. The local tray uses `op: grant` with the selected paired device ID for 15 minutes. `op: stop` revokes the grant. `op: status` returns the controller, actions and seconds remaining. The Codex plugin can request `op: send` to an exact paired device ID with one bounded action. Its tool list does not expose a grant. The existing screen sharing and keyboard permissions must stay enabled on the receiving computer.

### `POST /v1/input/release`

Takes this computer's mouse and keyboard back from another computer, and ends another computer's control of this one. Answers `InputState`.

### `GET /v1/clipboard`

`ClipboardState`: `sharing`, `own` (what this computer copied last, when sharing), `peers` (each paired computer's latest copy, newest first: `peer {id, name}`, `kind` = `text`/`image`/`files`, `copied_unix_ms`, `text` such as "3 files (12.4 MB)", `count`, `bytes`), and `why` (0.6.5, left out when there is nothing to say): the plain sentence why the last copy didn't go to a linked paired computer or didn't come here (that computer isn't allowed, what was copied is a kind that isn't carried, the program it came from marked it private, as a password manager does (such a copy is never read, and the sentence holds nothing of it), or taking it failed). The next copy that goes through clears it.

**The shared clipboard (0.6.5).** What is copied goes with the shared keyboard and mouse: `InputSettings.clipboard_with_input` (on by default) shares copies whenever `enabled` is on, so one switch is enough and nothing is asked between the owner's own PCs. `PUT /v1/input {"clipboard": false}` switches it off for good (it clears `clipboard_with_input` too); `{"clipboard": true}` shares copies even while `enabled` is off; `{"clipboard_with_input": v}` sets only that. `InputState.clipboard` stays the saved switch itself; `InputState.sharing_copies` is the effective state (the same as `ClipboardState.sharing`). A copy is announced the moment it is made (Windows' clipboard listener) and taken at once by every allowed computer that shares its own copies: text with its HTML and RTF, pictures (PNG, and a bitmap for programs that take only those), and files. Copied files appear on the other computer's clipboard as a promise (names and sizes; Windows only): each file is read over the link when a program pastes it, with File Explorer's own progress window and no size limit, and nothing is written there before a paste. Up to 512 MB they are also brought over whole in the background after the pointer crosses, for the programs that take only real files. If the link drops in the middle of a paste the paste stops at once and `alert` says so; the promise works again when the link is back. Log lines hold only the kind and size of a copy, never its content or a file's name.

### `POST /v1/clipboard/{id}/paste`

Body `{"into": "C:\\Users\\me\\Desktop"}` saves that computer's latest copy into the folder (text as a `.txt`, a picture as a `.png`, files as they are, with "(2)" added to clashing names); `{}` puts it on this computer's clipboard. Answers `PasteResult` `{saved: [paths], text}`. Files come through the transfer engine; limits: 10,000 items, 20 GB into a folder, 4 GB onto the clipboard. Refusals are `conflict` with the other computer's sentence (not allowed there, "Share what I copy" off there, nothing copied yet, too big). Give the client a long timeout for files.

#### `input`

`{"type":"input","input":{ InputState }}`: a setting changed, the pointer moved to or from another computer, another computer started or stopped controlling this one, or a notice. Same shape as `GET /v1/input`. While `mode` is `controlled` or `controlling`, the tray's status line and tooltip say so and its menu has a Stop item (there is no on-screen banner).

#### `clipboard`

`{"type":"clipboard","clipboard":{ ClipboardState }}`: a paired computer copied something (or its copy went). Same shape as `GET /v1/clipboard`.


### 7.x Over the internet (0.5.0)

`GET /v1/input` and the `input` event carry, besides the fields above:

| Field | Meaning |
|---|---|
| `own_switch_hotkey` | This PC's own switch hotkey: brings the mouse and keyboard back. Default `Ctrl+Shift+1` in 0.5.0-0.5.2; none since 0.5.3 (see 7.y). |
| `network` | `auto` (from the connection, default), `home` or `internet`: how the links count. |
| `remote_view` | `{id, name}` while this PC's mouse and keyboard work on a PC linked over the internet; the tray shows that PC's screen full screen. `null` otherwise. Since 0.5.3 at home too, with more fields (see 7.y). |
| `alert`, `alert_seq` | A notice to pop up on screen (a file drag refused over the internet) and its number; each number is shown once. |
| `peers[].place` | `home`, `internet`, or `""` when not linked on a direct path. |
| `peers[].switch_hotkey` | The hotkey that opens that PC full screen (over the internet in 0.5.0-0.5.2, default `Ctrl+Shift+2`, `+3` ...; since 0.5.3 at home too, default `Alt+Shift+1`, `+2` ... in pairing order; `""` from the tenth on). |

`PUT /v1/input` takes `own_switch_hotkey`, `network`, and `peers[].switch_hotkey` (an empty string puts the default back). A switch hotkey needs two modifiers, can't be the release hotkey, and no two PCs may share one (`bad_request` otherwise).

### 7.y The full-screen view and its hotkeys (0.5.3): the contract for Evani.App

The owner's request: a hotkey per paired PC (default **Alt+Shift+1** for the first other PC, **Alt+Shift+2** for the next, in pairing order) shows that PC's screen full screen **on the monitor the pointer is on**, at home or over the internet, and this PC's mouse and keyboard drive it. The same hotkey again comes back; another PC's hotkey goes straight to that PC; `Ctrl+Alt+Esc` (the release hotkey) always comes back. On a PC with several monitors only that monitor switches; the others keep showing this PC. At home the pointer still crosses the shared edge as before: the hotkey is an extra way in, and crossing the edge opens no view.

**Who does what.** The **agent** owns the hotkeys and the input: its keyboard hook (`link-input`) listens for every switch hotkey, keeps it from the app in front, captures the mouse and keyboard while a view is open and sends them over the link, and lets go of everything on the other PC when the view closes. The **window that shows the picture** is the only thing the client (the tray, or Evani.App) does. A client never listens for the hotkey itself and never sends input: it follows `remote_view`.

**Alt+Shift and the input language.** Windows switches the input language when left Alt+Shift are let go with no other key pressed in between (Ctrl+Shift the keyboard layout; Alt alone opens the menu bar). The hook keeps the hotkey's digit from the app in front, so Windows would see Alt+Shift alone. Whenever it keeps a switch hotkey back it presses and lets go of the mask key at once (virtual key `0xE8`, unassigned in Windows, so no program reacts), and Windows no longer reads it as a language switch or a menu. Going back from the other PC, the hotkey's Alt and Shift were typed there, so the agent sends the same mask key there before letting them go. Matching is on exact modifiers as Windows sees them, so AltGr (Ctrl+Alt to Windows) never matches an Alt+Shift hotkey, and AltGr characters type as before.

#### Settings (`GET` / `PUT /v1/input`)

| Field | Meaning |
|---|---|
| `peers[].switch_hotkey` | That PC's hotkey: shown, and settable with `PUT /v1/input` `{"peers":[{"id":…,"switch_hotkey":"Alt+Shift+3"}]}` (`""` puts the default back). Default `Alt+Shift+N` for the N-th paired PC (`""` from the tenth on). Kept in `shared-input.json`, so it survives a restart. |
| `own_switch_hotkey` | An optional extra "back to this PC" hotkey. Default `""` (none); set it with `PUT /v1/input` `{"own_switch_hotkey":"Ctrl+Shift+1"}`, `""` removes it. |
| `hotkey` | The release hotkey (`Ctrl+Alt+Esc`), which also closes a view. |
| `screen` | This PC's monitors `{x, y, w, h, scale_pct}`: the indexes `POST /v1/input/view` takes. |

A switch hotkey needs at least two of Ctrl, Alt, Shift and Win plus one key, can't be the release hotkey, and no two PCs (nor `own_switch_hotkey`) may share one: `bad_request` with a sentence otherwise.

#### `remote_view` (in `GET /v1/input` and every `input` event)

`null`, or while a view is open:

| Field | Meaning |
|---|---|
| `id`, `name` | The PC shown (0.5.0 had only these two). |
| `monitor` | `{x, y, w, h, scale_pct}`: the monitor **here** to cover, in physical desktop pixels as Windows places them (the same numbers as `screen`). |
| `monitor_index` | Its index in `screen`. |
| `remote_monitor`, `remote_monitors` | The other PC's monitor shown (`0`, its main one, for now) and how many it has (`0`: not known, an older Evani.Link). |
| `by` | `hotkey` or `api`. |
| `hotkey` | That PC's switch hotkey (pressing it again closes the view). |
| `back` | Every way back, for a hint: `"Alt+Shift+1 or Ctrl+Alt+Esc"`. |
| `place` | `home` or `internet`. |
| `stream` | The picture stream to open: `/v1/screen/sources/{id}/stream?codec=h264,jpeg&max_fps=30&max_width=1920&max_height=1080` over the internet, `…max_fps=60&max_width=2560&max_height=1600` at home. Use it as given (swap `codec=jpeg` when you can't decode H.264). |
| `full` | The other PC took the view message: its edge gives nothing back, its pointer stays on the monitor shown, and it shows its screen to this PC even with "Share this screen" off. `false` with an older Evani.Link on the other PC: at home, its "Share this screen" must then be on for a picture. |

**Showing it.** When `remote_view` becomes non-null (or its `id` or `monitor` changes): put a borderless, always-on-top window on `monitor` (move it there first, then make it full screen, so it covers that monitor only), open `stream` (section 6; `GET` with the read token is enough) and draw its pictures scaled to fit; the pictures already have the other PC's pointer drawn in. Hide the page's own pointer (`cursor: none`) and take no input in the window: the agent has the mouse and keyboard. When `remote_view` goes back to `null`, close the stream and hide the window. If the stream ends while `remote_view` is still set, open it again after a couple of seconds.

### `POST /v1/input/view`

Opens the full-screen view of a paired PC, exactly as its hotkey does (Evani.App's way in, e.g. a button). Body `ViewRequest` `{"peer": "<id>", "monitor": 1}`; `monitor` (an index into `screen`) is optional: left out, the monitor under the pointer. From another view it goes straight across; the same PC and monitor again changes nothing. Answers `InputState` with `remote_view` set. Errors: 404 `unknown_peer` (not paired), 409 `conflict` with the plain reason ("Share keyboard and mouse is off on this PC.", "<name> isn't ready to be used from this PC yet …" when it is offline, hasn't ticked this PC, or has sharing off, "This PC has 1 monitor; there is no monitor 3.").

### `DELETE /v1/input/view`

Closes the view, as the same hotkey again does: the other PC lets go of every key and button held there (the agent sends its leave message, and the other PC also lets go by itself after about a second of silence if the link drops), and this PC's pointer goes back where it was. No body; nothing happens when no view is open. Answers `InputState` with `remote_view: null`. `POST /v1/input/release` also closes a view (and ends another PC's control of this one).

**Between the PCs.** A new input message, `Open::ViewCaps`, asks the other PC whether it knows views (an older one drops the question), and `Ctl::View { monitor }` follows the usual enter message when it does. Both PCs need 0.5.3 for the full behaviour; with an older PC on the other end the hotkey still opens the view, but its edge can hand the pointer back, and at home its "Share this screen" must be on.

## 8. Diagnostics, adapters and refusals (plan 1.1 robustness 4, 7 and 9)

### `GET /v1/diagnostics`

The text behind About's **Copy diagnostics**.

```json
{ "text": "Evani.Link diagnostics\nVersion: 0.5.3\nBuild: ...", "contains": "Copied: the Evani.Link version and build, ...", "generated_unix": 1763200000 }
```

`text` holds: the agent version and build (commit and date), the operating system and its build, the processor type, this computer's short fingerprint, the firewall state, one line per paired computer (name, short fingerprint, link words and path words), the settings that matter (introductions, Direct only, Never use the signalling service, network adapter, detailed log, Open to jobs) and the last 200 connection-log lines. It never holds a key, ticket, pairing code, API token or peer address: the agent builds it only from facts without them, and then masks every registered secret, anything that looks like an IP address and every long key-like run as a second guard (`link_api::diagnostics::scrub`). Peer addresses appear only as their kind (`lan`, `internet_v4`, `internet_v6`, `relay`) with the short fingerprint. `contains` is the sentence the window shows after copying.

### `GET /v1/adapters`

This computer's network adapters that are up, for Settings' "Use only this network adapter".

```json
{ "adapters": [ { "name": "Wi-Fi", "kind": "wifi", "kind_text": "Wi-Fi", "addresses": ["192.168.1.20"] } ], "chosen": null }
```

`kind`: `wifi`, `ethernet`, `vpn`, `virtual` (Hyper-V, WSL, Docker, virtual machines) or `other`. `chosen` is the `bind_adapter` setting. The window lists "Any (recommended)" first.

#### `unknown_peer`

`{"type":"unknown_peer","fingerprint":"3F9A-12BC-77D0","at_unix":1763200000}`: a computer that is not paired tried to connect and was closed at the pin check (robustness 7). Sent at most once per key per 10 minutes. The agent never admits it and never asks again; the window shows one card ("A computer that is not paired tried to connect...") with Dismiss, remembered per fingerprint, and offers no way to pair from it.

#### `link_refused`

`{"type":"link_refused","peer_id":"...","peer_name":"Omen 16","code":"handshake_timeout","sentence":"..."}`: a link was refused with a typed reason (robustness 9). `peer_id` and `peer_name` are there when the key belongs to a paired computer. Show `sentence`; never show `code`.

### Refusal reasons

Every refusal the core can give, with its plain sentence (`link_core::refusal::RefusalCode`). The window shows the sentence and never invents its own. A test checks that every code in the enum has a row here, and the reverse.

| Code | Sentence |
|---|---|
| `not_paired` | That computer isn't paired with this one, so it was turned away. Pair the two again with Add a computer. |
| `trust_list_unreadable` | Evani.Link can't read its list of paired computers, so it won't link to any of them until the list is fixed or reset. |
| `same_identity` | Another Evani.Link on this computer, or the test program, is using the same identity. Close it first. |
| `handshake_timeout` | The other computer answered but didn't finish connecting within 30 seconds. Evani.Link tries again by itself. |
| `version_mismatch` | The two computers run different versions of Evani.Link. Update the older one. |
| `not_entitled` | This needs Evani Premium, which isn't active right now. |
| `no_direct_path` | The two computers can't reach each other directly, and Direct only is on, so nothing was sent. |
| `introductions_refused` | The introductions server turned this computer away, so it can only find your other computers on the same network. |
| `account_proof_failed` | The other computer couldn't prove it belongs to your account, so it was turned away. |
| `protocol_violation` | The other computer sent something it shouldn't have, so the connection was closed. |
| `protocol_mismatch` | The other computer runs the old connection test. Install this version of Evani.Link on it. |
| `adapter_missing` | The network adapter chosen in Settings isn't connected. Connect it, or choose Any. |
| `transfer_no_space` | The other computer ran out of room for the files. Free some space there and send again. |
| `transfer_source_changed` | The file changed while it was being sent. Send it again. |
| `transfer_busy` | The other computer is already receiving the most transfers it takes. Try again in a minute. |
| `transfer_too_many_items` | That's more than 100,000 files and folders in one go. Send them in smaller groups. |
| `transfer_path_too_long` | A file or folder name in it is too long for the other computer. Shorten it and send again. |
| `transfer_invalid_name` | A file name in it can't be used on the other computer. Rename it and send again. |
| `not_on_this_network` | Same network only: the other PC is not on this network. Put both PCs on the same network, or choose Over the internet in Settings. |

---

## 9. App messages and app files (0.6.0): the contract for Evani.App's "Sync with…"

Two Evani.Apps on two **paired** computers send each other small ordered messages and single files through their agents. Evani.Link only carries them: it never reads, runs or logs a body or a file, and the local record (`GET /v1/log`, kind `app`) says only "3 app messages sent to Omen 16 (evani.sync)." This is not the job engine (no job type, no sandbox, no command) and "Open to jobs" is not needed. Rules the agent enforces:

- **Paired computers on a `ready` link only** (same Evani.Link version, account proof, Premium on both), on a direct path or the owner's own relay when Direct only is off, exactly as job data. Never the introductions service, never a third computer.
- **`from` is the pinned key of the link the data came in on**, stamped by the receiving agent. Nothing a sender writes names a computer or a path.
- **Unpair deletes everything** of that computer, both ways: its outboxes, the messages it sent here, the IDs remembered for it, expectations, file records and received files. Messages queued for a computer that was unpaired are never delivered after a later re-pairing.
- **Retention**: whatever the app has not acknowledged or deleted goes after `retention_days` (default 7); the record says how many.
- **Channels**: `[a-z0-9][a-z0-9._-]{0,31}`, not ending in `.`, and never a Windows device name (`con`, `nul`, `com1`, `nul.sync` ...). Each channel has its own inbox numbering, outbox and folders under `<settings folder>\app\<channel>\`. Evani.App uses `evani.sync`.
- **Token scope `app`**: the agent keeps a second token file, **`api-token-app`**, beside `api-token` (user-only, same format). It may call only `/v1/app/*`, `GET /v1/peers`, `GET /v1/status` and `GET /v1/events`; anything else answers 403 `forbidden`. The full token works too.

### 9.1 Limits

| What | Limit | When it is reached |
|---|---|---|
| One message body | 262,144 bytes of UTF-8; written as JSON at most twice that (so a body full of control characters other than tab and line breaks is refused) | 413 `too_large` |
| Outbox, per (computer, channel) | 4,096 messages or 64 MiB | 409 `conflict` with a sentence |
| All app messages on this computer | 1 GiB of bodies, in and out | 409 `conflict` (sending); "later" (receiving) |
| All inboxes together | 768 MiB (so this computer always keeps 256 MiB to send with) | "later" (receiving) |
| Inbox, per channel | 16,384 unacknowledged messages or 256 MiB | the sender keeps the message queued and tries again (order kept) |
| Inbox of a channel no app on this computer has read (0.6.2) | 64 messages or 1 MiB, until this computer's app fetches, acknowledges or sends messages on it (remembered across restarts) | refused here as `not_read_here` (in the log); the sender keeps it queued and tries again |
| Channels on this computer | 16; an arriving message opens a new one only while fewer than 8 exist (the rest are kept for this computer's app) | 409 `conflict` (here); "later" (arriving) |
| Messages a paired computer may deliver here | about 100 a second, bursts of 400 | slowed down, never dropped |
| IDs remembered to drop repeats | the retention period, at most 65,536 per (computer, channel) | |
| `GET /v1/app/messages` answer | 500 messages, bodies under 768 KiB as JSON (always at least one) | `more: true` |
| `wait_ms` | 0 to 25,000 | more counts as 25,000 |
| Held `GET`s (with `wait_ms`) at once | 8 | a further one answers at once, as `wait_ms=0` |
| One app file | 4 GiB | 413 `too_large` |
| Open expectations, per channel | 64 | 409 `conflict` |
| Expected plus received (not deleted) file bytes, per channel | 16 GiB | 409 `conflict` |
| Free disk kept | the size plus 1 GiB (the transfer headroom) | 409 `conflict`; "later" for an arriving message |

A held `GET` (with `wait_ms`) holds one of the agent's 64 pipe connections; keep one held `GET` per channel. At most 8 are held at once, so held reads never take the connections other programs need. The server has no per-request time limit (30 s applies to the request headers only).

### `POST /v1/app/messages`

```json
{ "to": "a1a1…64 hex", "channel": "evani.sync", "id": "0f0f…32 hex", "body": "…" }
```

Written to this computer's outbox on disk (synced) before the answer. Delivered to the other computer's inbox **in the order posted** per (to, channel), at least once; the receiving agent drops an ID it holds or held. While the link is not `ready` the message waits and goes by itself when the link is back. **The same (to, channel, id) posted again changes nothing** and answers with the message's current state.

```json
{ "id": "0f0f…", "to": { "id": "a1a1…", "name": "Omen 16" }, "state": "queued", "text": "Waiting for Omen 16 to come back." }
```

`state`: `delivered` (the other agent stored it, within about 2 s of the post) or `queued`. Errors: 400 `bad_request` (bad ID, channel or an unknown field), 404 `unknown_peer`, 413 `too_large`, 403 `premium_needed`, 409 `conflict` (outbox full, too many channels, not enough disk).

### `GET /v1/app/messages`

Query: `channel` (required), `after` (default 0), `limit` (1 to 500, default 100), `wait_ms` (default 0). Messages in this computer's inbox for that channel with `seq` greater than `after`, oldest first. With `wait_ms`, an empty answer is held until a message arrives or the time is up.

```json
{ "messages": [ { "seq": 18, "from": { "id": "a1a1…", "name": "Omen 16" }, "channel": "evani.sync", "id": "0f0f…", "body": "…", "sent_unix_ms": 1763200000123, "received_unix_ms": 1763200000140 } ], "next": 18, "more": false }
```

`seq` is this agent's own number for the channel: from 1, never reused, kept across restarts; it may have gaps (after a crash, or where a message expired). Use `next` as the cursor. Errors: 400 `bad_request`.

### `POST /v1/app/messages/ack`

`{ "channel": "evani.sync", "up_to": 18 }`: the app saved everything up to `seq` 18, so the agent deletes it. An `up_to` past the newest `seq` acknowledges everything held. Answer `{ "ok": true, "text": "…" }`.

### `PUT /v1/app/files/expected/{id}`

The **receiving** computer: "take file `{id}` (32 hex) from that computer, exactly this size and SHA-256".

```json
{ "from": "a1a1…64 hex", "channel": "evani.sync", "size": 1048576, "sha256": "9c1e…64 hex" }
```

Valid 24 hours or until deleted. Answer `{ "ok": true, "expires_unix": 1763286400 }`. Errors: 404 `unknown_peer`, 409 `conflict` (no room for `size` plus 1 GiB, 64 expectations, 16 GiB, 16 channels), 413 `too_large` (over 4 GiB).

### `DELETE /v1/app/files/expected/{id}`

Stops expecting that file. A file already arriving for it is cancelled and what arrived is removed. Answer `{ "ok": true, "text": "…" }`.

### `POST /v1/app/files`

The **sending** computer:

```json
{ "to": "a1a1…64 hex", "channel": "evani.sync", "id": "7b7b…32 hex", "file": "7b7b.bundle", "size": 1048576, "sha256": "9c1e…64 hex" }
```

`file` is a plain name (letters, digits, `.`, `_`, `-`; no folders, no device names) inside `<settings folder>\app\<channel>\out\`, where the app put it (the app makes that folder). The agent refuses any other place, a link or junction on the way, or anything that is not a plain file, and checks size and SHA-256 before a byte leaves (409 `conflict` when they differ). Before it sends, it checks again that the file is still a plain file there and that the content it will send is the content it checked (SHA-256 and BLAKE3 read in one pass); a file changed, swapped or linked elsewhere after the post fails as `source_changed` before a transfer starts. It never deletes the file; the app does. The file travels on the transfer engine (checked chunks, resumable after a drop or a restart) and never enters the shared transfer cache. The receiving agent refuses it **before any chunk moves** unless an expectation with the same `from`, `channel`, `id`, `size` and `sha256` is there (`failed.code: "not_expected"`), writes it as `<settings folder>\app\<channel>\in\<from, 16 hex>\<id>.partial\<id>`, checks the whole-file SHA-256, then moves it to `…\in\<from, 16 hex>\<id>` (a place it names itself). One transfer at a time takes an expectation (another is answered `busy`; the sender tries again). Leftovers in the `in` folders that no record needs any more are removed after an hour. The same (to, channel, id) posted again while under way or after it is done answers with its state; after `failed` or `cancelled` it starts again.

Answer: a File, usually `sending`, or `queued` while the link is not `ready`. Errors: 400 `bad_request`, 404 `unknown_peer`, 409 `conflict`, 413 `too_large`, 403 `premium_needed`.

### `GET /v1/app/files`

`?channel=evani.sync` (optional): `{ "files": [ File, … ] }`, both directions, newest first, ended ones for the retention period. A received File appears once its transfer starts (an expectation alone is not a File).

```json
{ "id": "7b7b…", "channel": "evani.sync", "direction": "received", "peer": { "id": "a1a1…", "name": "Omen 16" },
  "size": 1048576, "sha256": "9c1e…", "bytes_done": 1048576, "state": "done", "state_text": "Received from Omen 16",
  "path": "C:\\Users\\me\\AppData\\Local\\Evani.Link\\app\\evani.sync\\in\\a1a1a1a1a1a1a1a1\\7b7b…",
  "failed": null, "created_unix": 1763200000, "updated_unix": 1763200004 }
```

`direction`: `sent` or `received`. `state`: `queued`, `sending`, `receiving`, `done`, `failed`, `cancelled`. `path`: only on a received file that is `done`. `failed`: `{ "code": "not_expected" | "no_space" | "source_changed" | "checksum" | "lost" | "other", "message": "…" }`.

### `GET /v1/app/files/{id}`

One File (the newest with that ID). Errors: 404 `not_found`.

### `DELETE /v1/app/files/{id}`

Cancels it if under way (the other computer is told), deletes a received file and its record, forgets a sent one. Answer `{ "ok": true, "text": "…" }`. Errors: 404 `not_found`.

#### `app_message`

`{"type":"app_message","channel":"evani.sync","seq":18,"from":{"id":"a1a1…","name":"Omen 16"}}`: a message arrived. Never the body.

#### `app_file`

`{"type":"app_file","file":{ File }}`: on every state change, and progress at most twice a second.

### 9.2 Between the two agents (for understanding and the logs)

- Messages: one two-way stream per delivery round (stream kind `7`, `App`), opened by the sender, with a priority between job streams and transfers. Frames (`link_proto::app::AppFrame`, at most 263,168 bytes): `Msg { channel, id, seq, sent_unix_ms, body }` one at a time, oldest first; the receiver answers each with `Ack { seq, outcome }` once it is on its disk: `stored`, `duplicate`, `later` (inbox, quota, disk, channel limit or rate: the sender keeps it and backs off from 2 s to 30 s) or `refused` (a bad channel or body: dropped). For every message the receiver checks that the computer is still paired and the link still ready on an allowed path.
- Files: a transfer with purpose `AppFile { channel, id, sha256 }` and one file named `<id>`; the transfer ID comes from (to, channel, id), so a send after a restart resumes. A refusal carries the reason `not_expected`.

## 10. Camera sharing

From build 0.7.4, both Windows and macOS can send and preview cameras in either direction, including two computers on the same OS. Home uses a separate permission for each camera and paired computer. The preview needs no camera component on the receiver. On macOS, AVFoundation uses a built-in or connected physical camera. Only a local grant can ask for camera permission. Remote requests cannot trigger the Mac permission dialog. For use in other apps, the Windows 11 component below or a separate OS-compatible virtual camera is required.

On Windows 11, the optional virtual camera appears as “<computer name> camera” in call apps. It uses one remote camera at a time on the home network, up to 1280 × 720 at 30 fps. Microphone permission is independent.

Rules the agents enforce:

- The selected peer needs camera access under section 11. The older combined switch supplies the default until a separate decision is saved.
- **Off is instant** (Stop, or the switch turned off for that PC): every picture stops and the camera is closed (its light goes off) at once. The pictures also end at once when the link drops, leaves the home network, or the PCs are unpaired: the sharing agent asks its trust gate again every second while pictures go.
- **Only paired PCs on the home network**: the asking PC must be on the paired list (checked before anything is read) and linked `Ready` on `Direct, same network` (or `Direct, this computer` in tests). Never over the internet or a relay, whatever "Same network only" says; there is no internet switch for the camera in this version.
- Capture starts only when a peer with permission opens a preview or a call app opens its Windows virtual camera. Closing the viewer or revoking permission ends the stream.
- **Nothing is recorded or saved** on either PC: each picture is encoded, sent on a camera connection of its own (`evani-link-camera/1`), decoded, handed to the virtual camera, and replaced by the next one.
- **H.264 when both PCs can, else pictures**: the lending PC encodes H.264 on its graphics card; the using PC decodes it with Windows' own Media Foundation decoder (on its graphics card where it can, else on the processor). When the lending PC's card has no H.264 encoder, or the using PC has no H.264 decoder (a Windows "N" edition without its Media Feature Pack), the camera goes as JPEG pictures (picture mode), decoded by Windows' own image decoder. Evani.Link carries no video library of its own.
- **Windows' camera privacy settings stay in charge** on both PCs and are never changed. When they block the camera, the answer says so plainly (`blocked`), and the virtual camera shows "BLOCKED BY WINDOWS CAMERA PRIVACY" in big letters instead of a black picture; with nothing to show it says "NO SIGNAL", "CAMERA SWITCHED OFF" or "CAMERA IN USE ON THE OTHER PC".
- **The camera component** (`evani-link-camera.dll`, adapted from VCamSample, MIT) lives only in `%ProgramFiles%\Evani.Link\Camera` (administrators can change it; nobody else), registered once on the PC that uses the camera by `evani-link-camera-setup install`, which needs Windows' administrator OK. The agent never asks for administrator rights; it only checks (read-only) that the registration points at exactly that file, that the file is this build's (SHA-256) and that the user can't change it or its folder. It never makes a virtual camera otherwise. The component accepts pictures only on its own locked-down pipe (owned by the signed-in user; only Local Service and Local System may connect besides; a new random name each time, written on the camera's own device key) and refuses to start from anywhere but Program Files.

Typical use:

1. The PC whose camera is used: "Allow peripherals" (section 11) lends it. Follow `camera` events: `in_use_by` says which PC uses it now (show the "<PC> is using this camera" banner and notice with a **Stop** button, which is `PUT /v1/camera {"sharing": false}`).
2. The other PC: the same `GET /v1/camera` and `camera` events. `sources` lists the PCs that let this one use their camera; `setup` says whether the one-time setup is done here (else show the setup step, "Set up the camera (needs a one-time OK from Windows)"); `virtual_camera` says what call apps see.

### `GET /v1/camera`

Both halves in one answer. No body.

```json
{ "sharing": true,
  "in_use_by": { "id": "b2b2...b2", "name": "Omen" },
  "text": "Omen is using this camera.",
  "sources": [],
  "setup": "not_set_up",
  "setup_text": "Set up the camera (needs a one-time OK from Windows).",
  "virtual_camera": { "state": "none", "pictures": 0,
                      "text": "No paired PC on this network lets this PC use its camera." } }
```

- `sharing`, `in_use_by`, `text`: this PC's camera. `text` is "Off. Your other PC can't use this PC's camera.", "On. Your other PC can use this camera in calls on this network. A light and a notice show whenever it does." or "<PC> is using this camera."
- `sources`: the paired PCs, linked on the home network now, that let this PC use their camera (`{id, name}`).
- `setup`: the camera component on this PC: `ready`, `not_set_up`, `update_needed` (an older copy), `unsafe` (the registration or file isn't safe to use: it points elsewhere, or the user could change it; never used until set up again) or `unsupported` (Windows 10 or not Windows). `setup_text` is the plain sentence.
- `virtual_camera`: what call apps on this PC see. `state`: `none` (no PC offers its camera), `needs_setup`, `ready` ("<PC> camera is ready in your call apps."), `in_use` (a call app has it open and pictures come), `no_picture` (a call app has it open but there are no pictures; `text` says why, such as Windows' privacy settings on the other PC, or it was switched off there), `failed` (`text` says why). `name` is the camera's name in call apps ("Omen camera"), `source` the PC it shows, `pictures` how many were shown since a call app opened it (a count only).

### `PUT /v1/camera/source`

Send `{"id":"<device ID>"}` with the full local token to select an offered source for the Windows 11 virtual camera until the agent exits. Returns the camera state. The paired ID identifies the source even when names match. Selection does not open the camera. Close the camera in the call app before switching. An unavailable source or a change during use returns 409. Loss of a selected source never redirects the call to another camera.

### `GET /v1/camera/sources/{id}/stream`

Requires the full token. Starts a camera-only preview from a paired, directly linked computer on the home network. The same framing as section 6 carries JPEG pictures. The camera has its own encrypted connection and consent check. Closing the response stops watching. There is no screen fallback.

### `PUT /v1/camera`

Body `{"sharing": true}` or `{"sharing": false}`. Answers as `GET /v1/camera`. `true` lends it again to the PCs "Allow peripherals" is on for and tells them at once (their `sources` and virtual camera update). `false` (Stop) ends the pictures at once: the other PC's virtual camera shows "CAMERA SWITCHED OFF" (`no_picture`). Errors: 400 `bad_request`, 409 `conflict` (`true` while the switch is on for no PC), 403 `read_only_token`.

#### `camera`

`{"type": "camera", "camera": {...}}` with the shape of `GET /v1/camera`, whenever any part of it changes: the switch, a PC starts or stops using this camera, another PC switches its camera on or off, the setup, or the virtual camera's state.

### 10.1 Between the two agents (for understanding and the logs)

- "Is your camera on?" and "mine is now on/off": the screen stream's `Probe` and `Announce` messages on a link stream of kind `8` (`Camera`). Each agent tells its linked home-network PCs when its switch changes and when a link comes up, and asks theirs when a link comes up. A `Watch` on that stream is refused: a camera's pictures never travel on the link itself.
- Pictures: a QUIC connection of its own (ALPN `evani-link-camera/1`) from the PC whose call app opened the camera, straight to the link's direct home-network address, answered only for pinned keys and closed at once when it arrives from off the home network. Then the same messages as a screen connection (API.md section 6): one stream per picture, late pictures given up, a key picture after a loss, reconnecting by itself. The refusal and end reasons add `blocked` (Windows' camera privacy settings on the sharing PC), and `busy` also means another app holds the camera there.

## 11. Allow peripherals (0.6.4): the contract for Evani.App

The combined “Allow peripherals” switch is retained for existing clients. Build 0.7.4 uses the narrower `media` permissions below. A peer can have camera or microphone access without screen or input access. Read `media.camera` and `media.mic` for saved choices and `devices` for availability on the current link.

Rules the agent enforces:

- **Remembered** in `peripherals.json` in the settings folder, so it holds from the agent's start, before Evani.App runs. A file that can't be read or trusted counts as off for every PC (fail closed, `text` says so) until a `PUT` sets it again; the damaged file is then kept as `peripherals.json.damaged`. Unpairing a PC forgets its switch.
- **Stops**: `PUT /v1/camera` and `PUT /v1/mic` with `false` stop that one device for every PC (not remembered); turning the switch on for a PC lends both again.
- If the combined switch has never been chosen, `chosen` and `allowed` are false. Explicit media choices still apply. Keyboard, mouse and screen retain their own switches.
- **On** ticks that PC in Keyboard & mouse (and turns sharing on), lends it the screen, the camera and the microphone. **Off** unticks it in Keyboard & mouse and ends every stream of that PC at once (`sharing_stopped`); its own switches can't let it back in while it is off.
- **Older peer**: a PC on another Evani.Link version is `update_needed` and gets nothing new (its link isn't `Ready`, so no device is lent to it at all); `text` says which PC needs the update.
- The camera and microphone are lent on the home network only (`not_home_network` otherwise); the release hotkey and pairing are never touched.

### `GET /v1/peripherals`

```json
{ "peers": [ { "id": "a1a1...a1", "name": "Omen", "allowed": true, "chosen": true,
               "changed_unix_ms": 1763200000000, "state": "ready",
               "text": "Omen may use this PC's keyboard and mouse, screen, camera and microphone.",
               "devices": { "input": true, "screen": true, "camera": true, "mic": true } } ],
  "supports": { "input": true, "screen": true, "camera": true, "mic": true },
  "text": "Allow peripherals is on for Omen." }
```

`state`: `ready`, `update_needed`, `not_home_network`, `not_linked`. `devices`: what that PC may use on this PC right now. `supports`: what this PC can lend (`input` is false without Evani Premium, `camera` off Windows, `mic` with no microphone).

### `PUT /v1/peripherals/media`

Use `{"id":"<paired computer ID>","device":"camera","allowed":true}` for the camera and `"device":"mic"` for the microphone. This updates only that device for that computer. It never grants keyboard, mouse, clipboard or screen access. The response has the same shape as `GET /v1/peripherals`. Each peer's `media` object shows the two independent switches. `devices` shows current availability. An older agent without `media` must be updated to use individual switches. The older combined switch replaces individual choices for the named computer.

### `PUT /v1/peripherals`

Body `{"peers": [{"id": "a1a1...a1", "allowed": true}]}` (1 to 64 PCs, each once; no per-device fields). Answers as `GET /v1/peripherals`. Errors: 400 `bad_request`, 404 `unknown_peer` (a PC isn't paired: nothing changes), 403 `read_only_token`. An agent before 0.6.4 answers 404 `not_found`: fall back to `PUT /v1/input` and `PUT /v1/screen/share`, and hide the camera and microphone.

#### `peripherals`

`{"type": "peripherals", "peripherals": {...}}` with the shape of `GET /v1/peripherals`, whenever it changes: a `PUT`, a PC linking or going away, a version difference. Show notices from this event: it says what was applied.

## 12. Microphone sharing (0.6.4): the contract for Evani.App

A paired computer on the home network can use a physical microphone on another Mac or Windows PC. Hardware opens while a listener is present. The receiver can use Evani.Link Microphone in call apps or explicitly preview sound in headphones. Readers get 48 kHz mono PCM. Link saves no media.

### `GET /v1/mic/setup`

The full local token can list physical `inputs` (each with `id`, `name`, `system_default`), `preferences`, driver availability (`installed`), bundled setup availability (`can_install`), active call delivery (`live`) and a short `text` status. Enumeration never opens the mic. Hardware IDs stay local. The system default is used only for older grants that have no saved input. Unplugging a selected mic cannot substitute the system default.

### `PUT /v1/mic/setup`

This route requires the full local token. The result has the shape above.

- `{"action":"choose","input":"<local hardware ID>","follow":false,"mouse":null}` saves one physical microphone for the computers allowed to listen. The separate per-computer permission still applies. The agent sets `preferences.local` when the selected physical mic can also feed this computer’s native input on demand. A selected remote input takes priority. Stopping that route leaves the input silent until a new explicit choice. With `follow` enabled, choose a paired ID for `mouse` if the mouse is plugged into that computer. Null means this computer. The owner sends silent frames to the inactive side. Select **Evani.Link Microphone** in both apps for that mode. Direct hardware capture in another app is outside Link’s control.
- `{"action":"receive","source":"<paired computer ID>"}` uses that computer for call apps on this computer when it offers a mic on the local network. The route survives restarts, waits for an application to open Evani.Link Microphone, and reconnects only to the same paired source. `{"action":"receive","source":null}` stops the call route. Pair removal clears that source. An unavailable driver or missing permission never sends sound to speakers.

### `GET /v1/mic`

```json
{ "sharing": true, "in_use_by": { "id": "b2b2...b2", "name": "Desk" },
  "text": "Desk is listening to this microphone.",
  "sources": [ { "id": "b2b2...b2", "name": "Desk" } ] }
```

`sharing`, `in_use_by`, `text`: this PC's microphone. `sources`: the paired PCs linked on the home network that lend this PC their microphone now.

### `PUT /v1/mic`

Body `{"sharing": false}`: the lending PC's **Stop** (the listener gets `ended` `sharing_stopped`). `{"sharing": true}` lends it again, only to computers with permission for this device (409 `conflict` when it is on for none). Errors: 400 `bad_request`, 403 `read_only_token`.

### `GET /v1/mic/outputs`

The full local token can list the receiver’s audio outputs. Each entry has an opaque `id` and a display `name`. Device IDs stay local.

### `POST /v1/mic/sources/{id}/listen`

Send `{"output":"<local output ID>"}` to play a shared microphone on that output for a temporary preview. Uses the same permission gate and stream as the raw microphone route. Only framed JSON status records return to the window. Closing the response stops playback. A missing output is an error and never redirects audio to another device.

### `GET /v1/mic/sources/{id}/stream`

Listens to the PC `{id}`. Only with the full token (a `read_only` token gets 403 `read_only_token`). Errors before the stream starts: 400 `bad_request`, 404 `unknown_peer`, 409 `link_not_ready` (retryable), 409 `conflict` (not lent, not on the home network, in use by another PC; the message says which). Success: **200** `application/x-evani-audio`, the screen stream's records (section 6: 4-byte big-endian length, then the body):

- `body[0] = 1`: JSON. First `{"type":"started","codec":"pcm_s16le","sample_rate":48000,"channels":1,"frame_samples":960,"source":{"id":"…","name":"…"}}`; `{"type":"stalled","waited_ms":…}` every second while the feed is paused (Evani.Link reconnects for up to 30 s: keep the request open and play silence); `resumed`; last `{"type":"ended","reason":"sharing_stopped","message":"…"}` (`sharing_stopped`, `blocked`, `capture_failed`, `closing`, `error`). Skip what you don't know.
- `body[0] = 3`: sound. `[1]` flags (bit 0: sound was lost just before this record, start the buffer again), `[2..10]` seq, `[10..18]` pts_us, `[18..26]` captured_unix_ms (big-endian), then 960 samples of signed 16-bit little-endian mono at 48 kHz (20 ms). Paced in real time; a slow reader loses the oldest records.

Several readers may open the same source at once: the agent keeps one feed per source. Closing the last one closes the other PC's microphone.

#### `mic`

`{"type": "mic", "mic": {...}}` with the shape of `GET /v1/mic`, whenever it changes.

### 12.1 Between the two agents

- "Do you lend me your microphone?" and "I now lend / no longer lend it": `link-audio`'s `Probe` and `Announce` on a link stream of kind `9` (`Audio`), answered only through the trust gate.
- Sound: a QUIC connection of its own (ALPN `evani-link-audio/1`) from the listening PC to the link's direct home-network address, answered only for pinned keys and closed at once from off the home network; `Hello`, then `Started` and a `Chunk` every 20 ms until `Ended`. The trust gate, the switch and the path are checked again every second.
