# t3-live: T3 Code live activities

Shows active [T3 Code](https://github.com/pingdotgg/t3code) agent threads on the
Naarchy island: **project · status · thread title · elapsed**, with interactive
Plugin API 2 click actions.

```
 naarchy · running · Fix pill width on notch displays · 12m  +2
```

| Thread state | Island | Priority |
|---|---|---|
| a request is waiting for you (`pendingRequestCount > 0`) | `needs you` | 70, outranks files and music |
| `preparing`, `queued`, `starting`, `running` | the status | 40 |
| `waiting` (turn over, background work draining) | `finishing` | 30 |

Threads leave the island when they complete, fail, are interrupted, or are settled.

## API 2 click actions

`t3-live` speaks Plugin API 2 (`api = 2`, backwards-compatible with `api = 1`
when a host negotiates `api = 1`) and attaches safe, read-only `invoke` click
actions to active island items:

- **2+ active threads (`token = "cycle"`):** clicking the island activity cycles
  focus immediately through the active threads in island headline order (boosting
  the focused thread to priority 85 so you can inspect every running agent without
  waiting for the next poll, then wrapping back to automatic priority order).
- **1 active thread (`token = "refresh"`):** clicking triggers a rate-limited
  immediate refresh against the local T3 Code MCP server.
- **Protocol `dismiss` (`token = "dismiss"`):** also supported on stdin `invoke`
  to locally hide an activity until its run/status changes or `refresh` runs.

All click actions are strictly local and read-only: `t3-live` never modifies T3
Code threads or server state and never leaks credentials or tokens in actions.

## Sandbox policy (`sandbox = "none"`)

`plugin.toml` explicitly declares `sandbox = "none"` because `t3-live` reads
`~/.t3/userdata/server-runtime.json` and may invoke your local `t3` CLI to mint
a read-only `orchestration:read` MCP token — host paths outside a
`sandbox = "strict"` `bubblewrap` mount namespace. If you enable
`plugins.require_sandbox = true` in `~/.config/naarchy/config.toml`, Naarchy
will intentionally refuse to run `t3-live` fail-closed.

## Install

Requires Python 3.8+ (standard library only) and a running T3 Code nightly
server (`t3 serve` or the `t3code` service).

```bash
naarchy plugin install contrib/plugins/t3-live
naarchy plugin run t3-live           # optional: see what the island will show
```

If Naarchy is running, `install` reloads and starts `t3-live` automatically
(on older `v0.5.3` daemons, run `systemctl --user restart naarchy`).

## How it talks to T3 Code

Everything goes through T3 Code's MCP server: streamable HTTP at
`<origin>/mcp`, MCP protocol `2025-06-18`, bearer auth.

1. **Origin** comes from `~/.t3/userdata/server-runtime.json` (`origin`, usually
   `http://127.0.0.1:3773`), honoring `T3CODE_HOME`, or from `T3_URL`.
2. **Credential.** On first run the plugin asks the local CLI for a read-only
   MCP client session, once:

   ```bash
   t3 auth session issue --scope orchestration:read --subject mcp-client \
     --label "Naarchy live activities" --ttl 30d --token-only
   ```

   It is stored in `~/.local/share/naarchy/plugins/t3-live/mcp-token` (0600).
   When T3 rejects it (expired or revoked), the plugin mints a new one at most
   every 10 minutes. Revoke it any time with `t3 auth session list` /
   `t3 auth session revoke <id>`. To manage the token yourself, set
   `T3_MCP_TOKEN` (and `T3_LIVE_AUTO_TOKEN=0` to forbid minting).
3. **Tools** (all read-only): `t3_project_list`, then `t3_thread_list` per project
   with `statuses = [preparing, queued, starting, running, waiting]`, then
   `t3_thread_read` for each active thread (cached per run) to get the run's
   `startedAt` and `pendingRequestCount`. An outside MCP client has no calling
   thread, so `t3_thread_list` needs an explicit `projectId`.

Polling is every 4 seconds (`T3_LIVE_INTERVAL`). When the server is down the
island is cleared and the plugin keeps retrying quietly.

## Debug

```bash
T3_LIVE_ONCE=1 contrib/plugins/t3-live/bin/t3-live                         # one JSON snapshot
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest contrib/plugins/t3-live/test_t3_live.py
```

## Limits

- Local environment only: the T3 server listens on loopback. Remote
  environments (other machines) would need their own credential and a tunnel.
- T3 has no MCP push notifications for thread status yet, so this polls.
