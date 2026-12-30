# Telegram plugin

`brg-telegram` sends requests from allow-listed Telegram users to a team's
configured member. The member can reply in the original chat and topic.
Install it with the brg release installer, `make install`, or
`cargo install --locked --path plugins/telegram` from a checkout. Keep the
installer's binary directory on `PATH`.

## Set up a bot

1. Create a bot with [BotFather](https://t.me/BotFather) using `/newbot`.
   Keep the token private and register it as `TELEGRAM_BOT_TOKEN` for the
   root tree. See [registered plugin secrets](../../docs/format.md#registered-plugin-secrets).
2. Ask each requester to open the bot's private chat and send a short test
   message. Use numeric Telegram user IDs in `TELEGRAM_MENTION_USERS`.
   Before starting the listener, you can read the IDs from your own bot's
   `getUpdates` response. The first column below is the user ID and the
   second is the chat ID. Run it privately with the token already injected
   into the shell environment. Keep shell tracing off and use a bot you
   control. The pipeline prints only IDs.

   ```sh
   printf 'url = "https://api.telegram.org/bot%s/getUpdates"\n' "$TELEGRAM_BOT_TOKEN" | curl --disable --silent --fail --noproxy '*' --config - | jq -r '.result[]?.message? | select(.from.is_bot == false and .sender_chat == null and (.from.id | type) == "number" and (.chat.id | type) == "number") | [.from.id, .chat.id] | @tsv'
   ```

3. For group use, add the bot and check that it can send messages and set
   the 👀 and 👍 reactions. Telegram's default privacy mode can deliver
   replies to the bot while withholding ordinary `@BotUsername` mentions.
   If you need ordinary group mentions, disable privacy with
   `/setprivacy` in BotFather and re-add the bot to the group. A group
   admin bot also receives ordinary group messages. [Telegram bot privacy](https://core.telegram.org/bots/features#privacy-mode)
4. Use one polling process per bot, including across teams. Stop any other
   poller and remove a webhook from a previous setup before starting.
   Telegram uses the same update queue for these integrations.
   [Telegram Bot API getUpdates](https://core.telegram.org/bots/api#getupdates)

## Configure the team

Declare the plugin without `path:`. Set `delivers_to` to the intended role
and grant only the actions its members need.

```yaml
plugins:
  telegram:
    process: [brg-telegram, listen]
    delivers_to: lead
    env:
      TELEGRAM_BOT_TOKEN:
      TELEGRAM_MENTION_USERS: "500000000042,500000000043"
      TELEGRAM_POST_CHATS: "-100200300"
    actions:
      reply: brg-telegram reply <request_id> <text>
      react: brg-telegram react <request_id> <eyes|done>
      post: brg-telegram post <chat_id> <text>
```

`TELEGRAM_MENTION_USERS` is a required comma-separated list of positive
numeric user IDs. Set `TELEGRAM_POST_CHATS` to a comma-separated list of
numeric chat IDs to enable proactive posts. Group and supergroup IDs
are signed. The post list is independent of the requester list. brg
sets `BORGCHART_DELIVER_TO` and `BORGCHART_STATE_DIR` for the plugin process.
Set those variables if you run it directly from the owner shell.
`brg-telegram listen --once` runs one poll and tries pending deliveries.

## Requests and actions

In a private chat, a listed person can send a new text message directly to
the bot. In a group, the new text must contain a Telegram mention entity
for the bot or reply to a message sent by the bot. The listener skips
edits, messages sent as a chat, bot senders, and unrelated chatter.
Skipped message text stays out of the journal, diagnostics and message bus.

Use the request ID in the message from `external:telegram` when you
reply or react.

- `brg-telegram reply <request_id> <text>` replies to the original message,
  including in its topic when Telegram supplied one.
- `brg-telegram react <request_id> <eyes|done>` sets the bot's reaction
  to 👀 or 👍 on the original message.
- `brg-telegram post <chat_id> <text>` posts to a listed chat without a
  request ID.

Quote the text as one shell argument. Replies and posts accept up to
4,096 characters of plain text. Use `brg-telegram --help` for the command list.

The delivered message keeps the person's ask separate from the quoted
Telegram message. The quote is bounded and line-framed as evidence.
The listener holds quotes only in memory until delivery, so a pending
request recovered after a restart may arrive without its quote. **Once
delivered, quoted text remains in brg's bus history.**

## Failures and recovery

The listener records each accepted request before polling with a higher
offset. After a restart it resumes pending deliveries and deduplicates
messages it already journaled. It retries failed deliveries every 15
seconds, gives up after an hour and retains requests for 14 days. After
brg accepts a delivery, the listener attempts the 👀 reaction once.
A crash during delivery can leave a duplicate copy in the bus. Both
copies carry the same request ID.

Check the plugin in `brg status` for polling, delivery and automatic
reaction failures. A 401 calls for checking or rotating the bot token.
A different bot account needs its own plugin state directory.
A 409 calls for stopping the other poller or removing its webhook.
Polling retries back off from one to 60 seconds and wait longer if
Telegram asks. If an action times out, inspect the chat before repeating
it. The plugin makes one API write attempt per action.
