# Slack plugin

`brg-slack` watches a channel for ID notices or listens for allow-listed leading
mentions as requests. Install
from a checkout with `make install` (or `cargo install --path plugins/slack`)
and keep `BINDIR` on PATH. It needs nothing else at runtime; building it needs
a C compiler for TLS. TLS uses bundled roots, so a TLS-intercepting proxy fails
certificate verification. Declare the plugin without `path:`:

```yaml
plugins:
  slack:
    process: [brg-slack, watch]
    delivers_to: triager
    env:
      SLACK_APP_TOKEN:
      SLACK_BOT_TOKEN:
      SLACK_CHANNEL_ID: C0000TEST
    actions:
      read: brg-slack read <ts>
      thread: brg-slack thread <ts>
      promote: brg-slack promote <ts> <reason>
      react: brg-slack react <ts> <reaction>
      reply: brg-slack reply <thread_ts> <text>
      page: brg-slack page <user_id> <text>
```

Grant only the actions a role needs. The process runs in the template folder;
actions run in the member's folder. Use `brg-slack --help` for the command list.
The [slack-devops example](../../examples/slack-devops) provides a complete team.

## Channel watch

Enable Socket Mode for the Slack app and create an app-level token with
`connections:write`. Subscribe the bot to `message.channels` for public channels
and `message.groups` for private channels. Give it `channels:history` and,
for private channels, `groups:history`; install the app and invite its bot to
the configured channel. Add `chat:write` and `reactions:write` for the write
actions you grant. Register `SLACK_APP_TOKEN` and `SLACK_BOT_TOKEN` for the root tree.

`watch [--once]` listens for message events in `SLACK_CHANNEL_ID` from its own
workspace. Notices contain timestamps and fixed labels, never Slack text.
Top-level posts and replies reach the recipient, including plain replies in
threads whose parents are older than `SLACK_WINDOW_HOURS`. Edits and deletions
are skipped. `thread_broadcast` replies and explicitly allowlisted bots'
`bot_message` posts qualify; the plugin's own bot is always skipped. Without
an allowlist, every human qualifies.

Use **one Socket Mode listener per Slack app**. Slack distributes events among
connections. To run watch and mentions together, use separate Slack apps and
separate state directories. Set
`SLACK_SKIP_MENTIONS: "true"` on watch if mentions of its bot should
bypass channel intake.

For several Slack apps in one root tree, give each app distinct registered
names. The alerts app's plugin entry could use these aliases.

```yaml
env:
  SLACK_APP_TOKEN: {secret: ALERTS_SLACK_APP_TOKEN}
  SLACK_BOT_TOKEN: {secret: ALERTS_SLACK_BOT_TOKEN}
```

Register `ALERTS_SLACK_APP_TOKEN` and `ALERTS_SLACK_BOT_TOKEN` with `brg secret add`
under the root team ID. Use different registered names for the other apps,
including apps declared in child teams.

The first `hello` establishes a baseline without replaying history. Each later
`hello`, including reconnects, catches up from the saved last timestamp or
`now − SLACK_WINDOW_HOURS`, whichever is later. Catch-up reads **one page of up
to 200 channel messages**: posts and broadcasts qualify. Plain thread replies
during downtime can be lost, and older messages beyond that page can be missed.
A catch-up error makes health not ok while socket events continue; a successful
catch-up clears it. Catch-up can hold acknowledgements for up to five seconds
after each `hello`. Slack may redeliver those envelopes; `seen` absorbs
the duplicates. Prove scopes, downtime and reconnect behavior with the app
before relying on it.

Startup authentication failures retry with backoff from one to 60 seconds in
normal mode.
The listener refreshes on `disconnect` after closing its socket. Other socket
failures reconnect with the same backoff, reset on `hello`. It pings after 30 idle
seconds and reconnects after 90 seconds without a frame. `--once` follows refreshes
and connection-count rechecks, then finishes after a socket close/error and
sends at most one more batch. Connection setup errors exit non-zero.

Watch and mentions both recheck when a `hello` reports more than one connection.
They keep listening and acknowledging events while waiting at least a minute
for each of two fresh readings. Health stays ok for this count until both
readings are elevated. It then asks you to check for another listener, and
rechecks at most once every 15 minutes. A clean `hello` clears the fault and
resets the sequence. An early refresh leaves the recheck schedule in place.
How long Slack counts a closed connection is unknown. A stale count could
outlast both quick checks.

Before a refresh or recheck, the listener waits up to one second for the
WebSocket close handshake. Only rechecks add a two-second pause before
reopening. A continuously high count can cause up to 97 recheck interruptions
in its first 24 hours (two quick checks and up to 95 further checks), then
up to 96 per day. The first day can include 194 seconds of intentional pauses,
up to 97 seconds of close waits, and variable reopen and network time. Ordinary
disconnects are separate.

Slack uses acknowledgements to decide whether to retry an event. Events during
an interruption may go unreplayed, and watch recovery is limited to the page
described above. Mentions and plain thread replies can be lost during a gap.
[Slack Socket Mode documentation](https://docs.slack.dev/apis/events-api/using-socket-mode/).

## Mention requests

Use one listener per Slack app, in public channels the bot has joined. This mode
needs `app_mentions:read`, the bot event `app_mention`, `channels:history`,
`chat:write` and `reactions:write`, plus an app-level token with
`connections:write`. With `users:read` and `channels:read` the request also
adds a line with the person's and the channel's Slack names, marked as
labels; without them it gives the IDs alone. Direct messages and private channels are unsupported.

```yaml
plugins:
  slack:
    process: [brg-slack, mentions]
    delivers_to: lead
    env:
      SLACK_APP_TOKEN:
      SLACK_BOT_TOKEN:
      SLACK_MENTION_USERS: U0000ALICE
    actions:
      thread: brg-slack thread <request_id>
      reply: brg-slack reply <request_id> <text>
      react: brg-slack react <request_id> <reaction>
```

Pipe each token from your secret manager into `brg secret add`.

```sh
example-secrets read fake://slack/app-token | brg secret add orchard-north SLACK_APP_TOKEN
example-secrets read fake://slack/bot-token | brg secret add orchard-north SLACK_BOT_TOKEN
```

brg keeps the registered values across stops. To rotate a token, register the
replacement and run `brg up orchard-north`. brg supplies
`BORGCHART_DELIVER_TO` and `BORGCHART_STATE_DIR`, which direct runs must set.
`mentions [--once]` accepts only `app_mention` events in the bot's workspace,
from a listed human, with no bot ID or subtype, whose text contains
`<@BOT_USER_ID>` or `<@BOT_USER_ID|` anywhere. Other events receive only a
Socket Mode acknowledgement; their text is never logged or stored.

The listener journals the request before acknowledging Slack. It delivers the
request inline to the fixed member from `external:slack`, with its ID, reply and
thread commands, and a reminder to ignore a copy already taken. The request is
the listed person's ask under the member's standing rules. Earlier thread text,
including that person's earlier messages, is framed evidence with no authority.
An unrestricted recipient with host tools therefore receives other people's text;
framing cannot prevent all attempts to steer it. To let the lead use vendor
settings, leave out `restricted_access: true`; brg validation warns about an
unrestricted plugin target.

Request IDs look like `C0000EXAMPLE-1700000000.000100`. `thread`, `reply` and
`react` accept them: reads/replies use the recorded channel and root thread;
reactions use the request message. Expired records fail before a Slack call.
For IDs without a record, see [Starting messages](#starting-messages).
Timestamp targets still use `SLACK_CHANNEL_ID`; `read` and `page` remain
channel-only. Grant a member actions from only one Slack entry.

A request stores at most 4,000 characters with a visible truncation marker.
Thread context uses one API attempt with a roughly five-second deadline and no
rate-limit sleep: root plus up to the latest 19 earlier replies returned, at
most 1,000 text characters per message with a marker for cuts, and 8,000 bytes
for the block. A single page
of up to 1,000 messages is fetched; a partial-page notice warns that later
replies may be missing. The full body stays below 15,000 bytes. Fetch failure
adds a notice and still delivers the request. Other people's context is not
stored in request files; delivered bodies remain in bus history.

Pending requests retry on a wake and every 15 seconds, oldest first. brg exit 0
marks a request sent, then adds `eyes` once. Reaction failure affects health and
is not retried; health keeps the error until a later reaction succeeds.
Delivery failure keeps it pending; after one hour it becomes failed and health
stays not ok. A failed request is not retried: ask the requester to mention
again, then delete its `req-<id>.json` from the plugin state directory to clear
health. Records expire after 14 days. A restart delivers pending records. A
crash after sending but before marking sent can deliver a copy; the ID
identifies it. Actions do not take the listener's state lock.

Stop any other Socket Mode listener for the app before cutover. Slack distributes
events between connections. Mentions uses the same connection-count rechecks
as [channel watch](#channel-watch).
Startup authentication failures retry with backoff from one to 60 seconds in
normal mode. The listener refreshes on `disconnect` after closing its socket.
Other socket failures reconnect with backoff from one to 60 seconds, reset on
`hello`. It pings after 30 idle seconds and reconnects after 90 seconds without
a frame.
Normal mode runs continuously; `--once` finishes after a socket close/error,
draining pending delivery and exiting non-zero on a connection setup error,
and still follows refreshes and rechecks. Mentions during downtime can be lost.
Without `eyes`, delivery is unconfirmed. Replies need another mention to
start a new request. The owner should prove scopes, downtime and reconnect
behavior with the app before relying on it.

For watch coexistence, use a separate Slack app, plugin entry and state directory.
`SLACK_SKIP_MENTIONS: "true"` filters only mentions of watch's own bot, anywhere in the text;
it does not filter mentions of another app's bot. Unset or any other value
preserves ordinary watch behavior. Mention intake needs only `app_mention`,
not a `message.channels` subscription.

## Starting messages

A second team can post as the same bot with only `SLACK_BOT_TOKEN` and
`SLACK_POST_CHANNELS`. Posting needs no listener. Keep one Socket Mode
listener per app. Invite the bot to each channel and grant it `chat:write`.

With `SLACK_POST_CHANNELS: "*"`, an invitation grants permission to post.
Anyone who can invite the bot decides where it can post. Slack enforces
membership, so the app must **not** have
[`chat:write.public`](https://docs.slack.dev/reference/scopes/chat.write.public/),
which allows posting in public channels without an invitation.

```yaml
plugins:
  slack:
    env:
      SLACK_BOT_TOKEN:
      SLACK_POST_CHANNELS: "*"
    actions:
      post: brg-slack post <channel_id> <text>
      reply: brg-slack reply <message_id> <text>
      thread: brg-slack thread <message_id>
      react: brg-slack react <message_id> <reaction>
```

Use the printed ID or any `<channel>-<ts>` in an allowed channel. When there
is no request record, `reply` and `thread` take the timestamp as the thread
root and `react` targets that message. Other channels require a request record.
Only `post` and replies to these unrecorded IDs allow `<@USER>` in the text,
and only for IDs listed in `SLACK_MENTION_USERS`.

## Actions

- `watch [--once]`: listen for channel message events and deliver ID notices;
  see [Channel watch](#channel-watch) for setup and catch-up limits.
- `read <ts>`: read a top-level post and the title, title link and text of its
  first four attachments. Attachment output adds at most 2,000 characters per
  post, including line prefixes and a `[truncated]` marker if either limit is exceeded.
- `thread <ts-or-message-id>`: read up to 200 thread
  messages. Both commands start with an untrusted-data warning, frame each message
  with timestamp/author/edit metadata, prefix every text line with `| `,
  escape control characters except newline/tab, and redact both Slack tokens.
- `promote <ts> <reason>`: send a fixed notice to the member's parent, with
  `--from` validating that route. The reasons are `outage`, `deploy`,
  `security`, `question`, `other`. No Slack text is forwarded. For restricted Codex,
  success prints `queued; brg sends it when the command returns`; brg's
  PostToolUse hook sends as the member to its parent only and reports failures as
  extra context. Permanent refusals are removed. If brg cannot start, the send
  stays queued and is only retried at the next tool call, which may be the member's
  next wake; uncertain sends need inspection before
  retrying (see [bus delivery](../../docs/bus.md#attention)). Claude sends directly.
- `react <ts-or-message-id> <reaction>`: use `eyes` or `done` to add eyes or a white check mark.
  An existing reaction succeeds.
- `post <channel_id> <text>` sends up to 4,000 characters as a top-level
  message and prints `<channel>-<ts>`. Slack refusals show the error code.
  For `not_in_channel`, invite the bot. Check the channel before retrying
  an uncertain post.
- `reply <ts-or-message-id> <text>`: post in the target thread, at most
  1,500 characters.
- `page <user_id> <text>`: post a top-level mention of an allowlisted user in
  `SLACK_CHANNEL_ID`, followed by at most 500 characters. Paging is disabled unless an allowlist is
  configured. After a failed request, check the channel before retrying; Slack
  may already have posted it.

All writes refuse empty text, either Slack token, user mentions except as allowed above,
Slack `<!…>` controls (except `<!date^…>`), and plain `@here`, `@channel` or
`@everyone`. Local refusals and usage errors exit 2. Slack errors (including
`not_in_channel`) and other failures exit 1. Errors print one plain stderr
line. Quote multiword text as one argument. No page audit log is kept.

## Configuration

| Environment | Meaning |
| --- | --- |
| `SLACK_BOT_TOKEN` | Required bot token. Register it with `brg secret add`. |
| `SLACK_CHANNEL_ID` | Required for watch, read, page and timestamp-based actions; not needed for mentions, post or channel-qualified IDs. |
| `SLACK_APP_TOKEN` | Required for watch and mentions; app-level token with `connections:write`. |
| `SLACK_MENTION_USERS` | Required for mentions: non-empty comma-separated human user IDs (`U…` or `W…`), with no empty entries. |
| `SLACK_SKIP_MENTIONS` | Set exactly `true` on watch to skip posts and replies that mention its bot. |
| `SLACK_WINDOW_HOURS` | Positive retention and reconnect catch-up bound, default 24 hours. Seen timestamps and pending items expire by their own timestamp. |
| `SLACK_ALLOW_IDS` | Comma-separated user/bot IDs; empty or unset means every human. |
| `SLACK_PAGE_IDS` | Comma-separated user IDs allowed for paging; empty/unset disables it. |
| `SLACK_POST_CHANNELS` | Comma-separated channel IDs or `"*"` for every channel the bot has joined. Applies to posts and actions on unrecorded message IDs. Empty or unset disables both. |
| `SLACK_API_BASE` | Local fake API test hook; leave unset for Slack. |

brg supplies `BORGCHART_BIN`, `BORGCHART_STATE_DIR`, the resolved
`BORGCHART_DELIVER_TO`, and member identity/parent for actions. Give the bot
`channels:history`, `reactions:write` and `chat:write`; add `groups:history` for
private channels. Install the app and invite the bot to each configured channel.
Slack's app/token restrictions also apply to reading threads.

`watch` requires `BORGCHART_STATE_DIR`. When running it directly, set it to a
dedicated state directory. New directories are private; existing directory permissions are preserved.
Watch exits on a state-directory or lock failure at startup, as mentions does.

## Delivery and limits

Watch journals accepted timestamps and pending notices to `cursor.json` before
acknowledging Slack. Pending intake items are sent oldest first on event or
catch-up wakes and every 15 seconds, at most six items and 900 UTF-8 bytes per
batch. Exit 0 from brg means sent: remove exactly that batch and save the cursor.
Every other result, including a timeout, keeps it for retry; a refused batch of
several items is first sent again one item at a time, because a restricted
recipient accepts only a short notice. Sending runs off
the socket thread and releases the cursor lock, so a slow send cannot delay
acknowledgements. Health writes `ok`, UTC `at` and `detail` to `health.json`.
Connection errors, confirmed elevated connection counts, delivery errors and
catch-up errors make it not ok.
Listening health includes the count of ignored envelopes.

Promotions send once and print brg's result, including its message ID, on success.
On failure they exit 1 with brg's sanitized error; the member retries the action.
The action retains its member identity and `--from` validates the parent route.
The plugin gives each direct brg call 60 seconds and kills its process group
on timeout.

State files are created with mode 0600. One plugin state lock is held for the
listener's run; cursor and health snapshots use a temporary file and rename.
A crash after an intake send but before saving its removal, or a failed send
that already reached brg, can repeat an ID notice. Pending items remain available
for retry until their own timestamps leave the retention window. Restricted
recipients have no inbox recovery; check plugin health after failures.

Thread reads return at most 200 messages. Slack rate limits honour Retry-After,
capped at 60 seconds, with at most three retries per call.

Run the fake-backed tests with:

```sh
tools/cargo-slot cargo test -p brg-slack --locked
```
