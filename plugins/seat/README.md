# brg-seat: seating

`brg-seat` is an optional plugin, built from this folder, that answers one question before a lead launches a member: does this vendor's subscription have room for this model?

```sh
brg-seat route claude opus            # add --refresh to skip the cache
brg-seat route codex astra
brg-seat route codex gpt-6.2-astra
```

| Answer | Exit | Meaning |
| --- | --- | --- |
| `go: …` | 0 | launch |
| `wait: …` | 3 | don't launch; check again later |
| usage error | 2 | wrong arguments |

Anything else, including an error or a missing executable (127), means wait. A wait never authorizes another vendor or model. The command only checks quota: it launches nothing and changes no settings, and brg's own `create`, `up` and `start` leave that check to you.

Codex accepts `astra`, `sol`, `terra` and `luna`. The route answer names the model selected from the visible picker. A member can select a newer version at its next start. For a full model name, a newer visible version in its tier adds an advisory line and the quota decision still applies to the requested model.

## What it checks

It asks the installed vendor CLI for subscription usage, using your existing login: Claude's `get_usage` control request, or Codex's `app-server` usage endpoint. It never reads credential contents.

- **100% of a relevant window:** wait.
- **90%:** go, with a warning that stays until usage falls below 80%.
- **Anything it can't establish** (denied, unknown model, missing or malformed data, no CLI, no login, no network, unwritable cache): wait.

A relevant window is the shared one or the model's own; haiku has no window of its own, so only the shared ones apply. Retry advice names a reset time only when every relevant hard limit has one, and it is not a promise of access.

## Declaring it

A team declares the plugin and grants its action to the roles that launch members:

```yaml
plugins:
  seat:
    actions:
      route: brg-seat route <vendor> <model>
roles:
  lead:
    prompt: lead.md
    plugins: {seat: [route]}
```

The executable is found on the `PATH` the team was created or fully started with, so install `brg-seat` beside the `brg` of the same revision and keep that directory first on `PATH` ([setup](../../CONTRIBUTING.md#running-the-engineering-teams)). A running team keeps the `PATH` it captured; a full stop and start, from the root, picks up a new one.

Teams that use API keys leave the plugin out: a subscription reading can't authorize API spending.

## Cache

Readings are cached in `$XDG_CACHE_HOME/borgchart/seat-v2` (or `~/.cache/borgchart/seat-v2`), private to your user.

- A reading lasts at most 120 seconds, less if a reset comes sooner. `--refresh` skips a cached reading.
- A failed check is not retried for 30 seconds, even with `--refresh`.
- The cache holds normalized quota figures and the newest visible Codex slug for each recognized tier.
- The cache is disposable. Clear it when no check is running.

## History

The engineering timer runs `brg-seat record` hourly. Each successful reading appends one JSON line with a UTC timestamp, the vendor, and each window's key, scope, percent used and reset time. Unavailable vendors are skipped. With both vendors available, history grows by about two lines an hour per running engineering timer.

The file is private (0600) under brg's state directory at `seat/history.jsonl`. To read percent used over time, with the vendor and window on each row:

```sh
jq -r '. as $r | .windows[] | [$r.timestamp, $r.vendor, .key, .used_percent] | @tsv' "${BORGCHART_STATE_HOME:-${XDG_STATE_HOME:-$HOME/.local/state}/borgchart}/seat/history.jsonl"
```

## Limits

- **Account switches.** A reading is tied to the CLI's identity and the metadata of its credential and settings files. If those change during a check (a token refresh does this), the answer is wait, and the next check starts fresh. A switch that changes only a keychain entry isn't visible, so the previous account's reading can be reused for up to 120 seconds.
- **Stale Claude replies.** The plugin trusts the usage reply as returned. A reply that is silently stale can allow a launch near the real limit.
- **Members may route elsewhere.** The check runs with hooks, MCP configuration and setting sources disabled; a launched member honors user settings that the check didn't see.
- **Tests use fake vendors.** Before relying on it, run both checks from the lead's real environment with the vendor CLI versions you'll use.
