# Defining a brg team template

Templates, teams, roles, child teams up to `max`, teams as members and the lifecycle verbs (`create`, `up`, `start`, `stop`, `delete`) work today. [concepts.md](concepts.md) records the design; [format.md](format.md) describes the shipped format. Items marked **Open** are not decided yet. For command syntax, `brg … --help` is the authority; the tables below are a short summary.

## The files

A real team template lives in [`dev-team/`](../templates/dev-team/): the team this repository is developed with, plus [`dev-design-team/`](../templates/dev-design-team/), a design panel. They are siblings of [`engineering/`](../templates/engineering/), whose root lead seats both, through roles referring to them by name (see "Teams as members"). The sketch below is a smaller version of it:

```
devteam/
├── template.yaml          # who is on the team, and which plugins they may use
├── orchestrator.md    # one file per role: models and standing instruction
├── implementer.md
├── reviewer.md
└── includes/base.md   # shared text, pulled in with {{includes/base}}
```

The template folder is shareable: it says nothing about one machine or one project. What belongs to you (auth, trust, where templates are found) is in brg's configuration, `~/.config/borgchart/config.yaml`; the folder a team works in is given at `brg create devteam <folder>`.

### `template.yaml`

```yaml
default: claude                        # vendor for members that don't name one

roles:
  lead:
    prompt: orchestrator.md
    vendor: codex
  implementer:
    prompt: implementer.md
    vendor: codex
    parent: lead
    start: false                       # the lead creates it when there's work: brg create <team>/implementer
  reviewer:
    prompt: reviewer.md
    vendor: claude
    parent: lead
    start: false
```

- **Roles** have a role file (`prompt`), an optional `vendor`, a `parent`, and `start`. The key under `roles:` names the role. `start: false` means its members are created on demand. Each role keeps up to `max` members (default 1), running or stopped. Roles also have optional `restricted_access: true` for members that read untrusted text (unrestricted by default) and plugin grants.
- **`parent`** makes the org chart, and messages follow it: a member writes to its parent or its children. The top member can also write to an outside caller (`external:NAME`).
- **Plugins** are plain programs, declared under `plugins:` (a folder in the template, or `shared:<name>`, with the variables they receive and the actions members may be granted). brg runs only what `template.yaml` lists. A member can use only the actions it's granted; each granted action appears in its instruction with an absolute path. Secrets reach the plugin through a private file, never the agent's environment.
  - A plugin may also declare a long-running `process` (a watcher of some outside source) with `delivers_to: <role>`: a role in this file, not another team's member. Receiving work is separate from holding actions; the program may route further as its README describes.
  - `bus.alert` validates a plugin/action reference; it does not invoke the action. Message delivery and follow-up use the commands under "Getting a member's attention".

### Role files

```markdown
---
models: {claude: opus medium, codex: sol high}
---
You are the implementer on a development team. The lead assigns you one bounded task at a time, in your own checkout.

{{includes/base}}
```

- **`models`:** pins a model, and optionally an effort, per vendor. Only the member's own vendor needs an entry; `templates/dev-team/` names both, so a new member can choose the other vendor with `brg create <team>/<role> --set vendor=codex`, without changing the template. For a dev child team use `--set lead.vendor=claude`; its role choices appear in `status --json` before start, with separate `vendor`, `model` (name only) and `effort` fields. Only explicit choices are stored; other keys follow the current template at each start.
- A Codex tier such as `sol` selects the newest visible version at each start. The member’s status shows the full model name.
- **Body:** the standing instruction. It's sent once, when the member starts.
- **Includes:** one level deep.
- **Another template's role file:** a line `{{templates/<template>/<role>}}` takes that role's instruction body wholesale, so a private template can reuse a shared lead and add its own lines ([format](format.md#reusing-a-shared-template)).

### Teams

```
$ brg create devteam ~/work/project
devteam-k3f9  template ~/.config/borgchart/templates/devteam · folder ~/work/project
└─ lead-q8m3            codex gpt-6.2-astra high  started
   ├─ implementer       not created (start: false)
   └─ reviewer          not created (start: false)
```

- **`create`** makes a new team in that folder, with a suffixed ID; run it twice and you have two. Every team has durable messages.
- **Per role** in `template.yaml`: `restricted_access`, extra vendor `args` and `worktree: true` for members that each need their own checkout. Standing rules go in the template's own files; context for one piece of work goes to the lead in a message.
- **Secrets** declared with an empty `env` value or `{secret: NAME}` must be [registered](format.md#registered-plugin-secrets) before the team starts. `brg secret list <tree>` shows registered and missing names.

## Commands

A small top level for people. `brg --help` and `brg <command> --help` give the full syntax; inside a member, the help also covers plain message drafts, acknowledgement and the one `msg wait`.

| Command | What it does |
| --- | --- |
| `brg validate <template>` | Check everything without starting anything |
| `brg create <template> <folder>`, `brg create <team>/<role>` | Make a new team, or a role's member, and start it. Prints the tree with each member's model and what happened. |
| `brg up <team>` | Start the team or apply plugin changes to a running team and its running children. A current root lead can reconcile any running top-level team and its running children. |
| `brg start <team>/<member>` | Start one member. |
| `brg stop <team>[/<member>]` | Stop the team or one member. |
| `brg delete <team>[/<member>] [--force]` | Remove a stopped team or member. Unread messages require `--force`; running or unknown liveness, or a member with kept children, is always refused. A deleted member's ID stays issued. |
| `brg status [team] [--json \| -w \| -i]` | The live tree: who is idle, working or blocked, with positive unacked message counts. JSON includes `member`, `role`, `parent` (a member ID), `start_id` (the current incarnation, when recorded), and `unacked`, including zero with a readable bus. An unreadable store omits counts and adds a check note. |
| `brg templates` | Your templates, each with its teams |
| `brg attach <team>/<member>`, `brg logs <team>/<member>` | Watch a member |
| `brg msg send [--external NAME] TARGET TEXT [--reply-to ID]` | Record a message, then optionally type it; outside callers without team context default to `external:owner`; `-` reads stdin |
| `brg msg …` | Durable messages and store health, below |

**Messages**, mostly used by members:

| Command | What it does |
| --- | --- |
| `brg msg list [--member ID \| --external NAME] [--full] [--json]` | List every unacked message, oldest first; --full includes bodies |
| `brg msg read ID [--json]` | Read one message, including an acknowledged one |
| `brg msg ack ID… [--external NAME] [--json]` | Acknowledge messages addressed to you |
| `brg msg wait [--external NAME] [--timeout SECONDS] [--full] [--json]` | Wait for your inbox: new messages at once, existing ones after 60 seconds if still unacked; timeout 60–86400, default 86400. The 60 s floor matches the loop guard on every nonzero exit except fenced, including timeout |
| `brg msg integrity-check [--json]` | Report gaps and unreadable files. The audit is read-only. With [automatic packing](bus.md#automatic-packing) enabled, a command can pack an eligible range after output |

**Addressing.** `devteam-k3f9/lead-q8m3`. Inside a member, a bare member ID means its own team; everywhere else the team is named in full ([concepts](concepts.md#names-and-ids)). Only `create` takes a role name. Member commands and messages refuse a role name, listing its kept members or naming `brg create <team>/<role>` when it has none. Bus commands take `--team ID` outside a member. Without team context, an outside caller defaults to `external:owner` for send, list, ack and wait; `--external NAME` overrides it (refused inside a member), with replies at `external:NAME`. A plugin process with only `BORGCHART_TEAM` set must still name `--external NAME` to send, ack or wait.

## How members talk

- **`msg send`** writes a durable message, then queues its tagged envelope as the next Codex turn or uses guarded Claude typing, including during a Claude turn. Members can send to other addressable members in their tree. If either member is restricted, the route must connect a parent and child. Only root members of the tree's root team also send to outside callers. Outside callers without team context default to `external:owner`; `--external NAME` overrides it. Between teams in the tree, members use full `team/member` addresses; the tree shares one store and message IDs, with the same queue, typing and restricted delivery rules across edges. Parentless unrestricted members of independent top-level teams may also send by full address, without `--from` or `--allow-unknown`. One record belongs to the recipient's store; `--reply-to m1` references a message from that peer to you in your own store and is saved as `<your-tree>:m1`. Other sends between independent trees are refused. Peer requests give no owner authority or additional access to the other tree. Status, logs and attach already reach every tree. The same-user checks guard mistakes, not hostile processes.
- **`interactive: true`** roles are never typed into, even with `--allow-unknown`: Claude members are inbox-only; every Codex member gets each message through `codex queue` as its next turn, regardless of this setting. False is the default. The setting is frozen per start and invalid on restricted or nested team roles. Ordinary recipients explicitly ack when taking responsibility; typing does not ack. Treat a duplicate ID from typed delivery and msg wait as the same work. Restricted records require no ack and give no new permissions or inbox recovery.
- **Stored success is success.** An ordinary send returns 0 once committed, even when input is suppressed or uncertain. Never republish it automatically. Restricted postcommit delivery failure returns nonzero with its ID; retries may duplicate history and input.
- **Work is prose.** The lead writes a brief file, sends a message naming it and starts the helper. The helper reads `msg list --full`, acks once it takes responsibility, writes its report atomically and replies naming it with `reply_to` the brief message. The lead verifies the report and the work as its role says, stops the helper, then checks status shows it stopped before reusing the checkout. One writer per checkout and one piece of work per helper are team rules. Progress and delegation live in pull request descriptions and comments.

**Getting a member's attention.** Ack everything you have taken on. A Claude member then arms one `msg wait` with its Bash tool in background mode. A Codex member runs no wait: it finishes its turn, and brg queues each new message into its session as its next turn. For a waiting Claude member, new unacked messages return at once; messages already there wait 60 seconds and return only if still unacked. Errors wait at least 60 seconds too, except fenced, explicit help and signals. On exit 9 wait again; on exit 8 (`fenced`) stop waiting and tell the owner. A message left unacked wakes a waiting member about once a minute.

By each brief's existing deadline, check ordinary records' ack/status. Start a stopped recipient; if idle and unacked, send one follow-up referencing the original ID with `--reply-to`; otherwise escalate. Do not busy-poll, republish stored successes or routinely force-delete pending work. See [the bus](bus.md#attention).

## Secrets

Plugin secrets come from the root team's [registered store](format.md#registered-plugin-secrets). An owner-shell start approves the declaration, plugin folder and template folder for each plugin that uses secrets. Members can start those plugins with that approval. These checks prevent mistakes, and a member running as your OS user can still edit the store. To rotate a value, pipe the replacement into `brg secret add <tree> <NAME>` and run `brg up <tree>`. The affected plugins restart. At stop, brg removes each plugin's 0600 settings file. The tree's separate 0600 store survives stops until the root is deleted. Unrestricted members run as your OS user and can read either file.

## Roles with several members

Some roles are needed as work appears, sometimes several at once: three implementers on three tasks:

```yaml
roles:
  implementer:
    prompt: implementer.md
    parent: lead
    start: false
    max: 3                             # up to three kept members, running or stopped
    worktree: true                     # optional; each member gets its own git worktree
```

- **Starting a member.** Each `brg create <team>/implementer` starts one new member, with its own suffixed ID. Past `max` it's refused, listing all kept members, stopped ones included. For `max: 1`, the refusal points to `start`. Each member gets the same role file and its own name; with `worktree: true`, its own worktree too.
- **The tree** shows every kept member with its state and unacked count. A `max > 1` role with no kept members gets one dim line:

  ```
  devteam-k3f9
  └─ lead-q8m3          codex gpt-6.2-astra high  working
     ├─ implementer-x7k2 claude opus medium   working
     ├─ implementer-p7xm claude opus medium   idle
     └─ reviewer        not created (start: false)

  devteam-k3f9
  └─ lead-q8m3       codex gpt-6.2-astra high  idle
     └─ implementer  on demand (none created)
  ```

  Ended members stay in the tree as stopped members until deleted.
- **Addressing.** `devteam-k3f9/implementer-x7k2` reaches one member. A bare `implementer` is always refused where a member is expected, listing the kept members or naming `create` when it has none.
- **Messages go to a member.** The lead chooses a full member ID; there is no role queue.

- **Parents.** `parent:` and a plugin's `delivers_to:` require a `max: 1` agent role. Parent links determine the message routes a restricted member can use. A person may manage anything; a member at its latest running start may create, start, stop or delete anything below it along recorded parent edges, including members and child teams at every depth. The caller's start is checked in its own team under the registry lock. Members cannot manage themselves, ancestors, siblings or independent teams except during [root lead reconciliation](cli.md#runtime), and a child team's roots cannot manage their own child team or each other. Stopped, replaced and incomplete starts are refused. Creating a child requires a kept parent member.
- **Folders.** Members work in the team's folder, usually the repository. With `worktree: true`, brg adds each new member or child team its own git worktree from that folder when it issues it (`create`, or `up` when it gives a `start: true` role a new member), detached at the folder's `HEAD`, or on a new branch with `brg create <team>/<role> --branch <name>`. Worktrees live beside brg's state folder, at `~/.local/state/borgchart-worktrees/<address>` (with `/` written as `.`); the command that adds one names it, and `status --json` gives it as `worktree`. `delete` removes a clean one unless another registered tree uses it or a folder inside it, refuses one with uncommitted work or committed work not accounted for by remote-tracking refs, and with `--force` leaves it as it is. Members without a worktree share the folder; the team's instructions still enforce one writer per checkout.
- **Taking work and attention** remain team rules. The lead chooses a member, gives it one brief, tracks its reply and checks its deadline. An ended member remains addressable with unacked counts until deleted; the lead can restart it with `brg start <team>/<member>`.

## Teams as members

A role can be a whole team, so teams form a tree: a team's roles can be teams, and every member has a parent (except the root), children and a subtree. The member with no parent is the **root**; the lead at the top of a tree is its **root lead**. [`engineering/`](../templates/engineering/) is the real tree: its root lead runs dev teams, design panels, solo implementers, researchers and monitors for this repository's engineering.

```yaml
# engineering/template.yaml, shortened
roles:
  lead:   {prompt: lead.md, start: true, interactive: true}
  dev:    {template: dev-team, parent: lead, start: false, max: 4, worktree: true}
  design: {template: dev-design-team, parent: lead, start: false, max: 2}
```

- **A team role's member is a child team:** a team of the role's template, nested in its parent, with its own members, notes and state, working in its own worktree (`worktree: true`) or in its parent's folder. Members that start read the child team's current template files.
- **`template:` names another template:** `template: dev-team` resolves through the configured template directories, exactly like `brg create dev-team`. Missing or ambiguous names fail validation. There is no same-installation restriction or nested-path compatibility. Templates can be siblings while runtime working folders and addresses still nest. A template also runs independently with `brg create dev-team` in a checkout.
- **New child teams use the current catalog.** Existing child teams retain their recorded source folders. Missing referenced templates remain tolerable for observing/stopping running teams, but validation, child team creation and a fresh full start refuse them.
- **Child teams are created stopped.** `brg create <team>/dev` makes the child team and, for `worktree: true`, its worktree; it prints its ID and folder and starts nothing. `brg up <team>/<child-team>` starts the child team's `start: true` roles. A tree's teams may share folders, so the checkout check is between trees.
- **Addresses nest:** `<team>/<child-team>/<member>`, for example `engineering-h4k2/dev-a7k2/lead-c4nd`. A child team's ID is its full path. A target resolves by the longest registered team prefix, then a member, a role or nothing. A child team's top members (those with no parent role) get their parent's full address in `BORGCHART_PARENT`.
- **Escalation follows `parent:` one level at a time.** A child team's top members hang under the member of the team role's `parent`. Only the root writes to `external:NAME` or another independent tree's root lead; a child team's lead writes to its parent. Unrestricted members may also message other unrestricted members in the tree directly by full address.
- **Authority is the whole subtree.** A member, at its latest running start, may create, start, stop or delete anything below it along recorded parent edges, at any depth: its child members, the child teams under it, and their members and child teams. Never itself, its ancestors, its siblings or their subtrees, so a child team's top member can't stop or delete its own child team. A member may run `brg cleanup <team>` on its own team for direct leftovers or on a team below it for recursive cleanup. A person may act on anything and may run cleanup across all teams.
- **Root lead reconciliation.** A parentless member of a top-level team at its latest running start may use plain `brg up <team>` on any running top-level team, including its own. It applies changes to running child teams and skips saved stop snapshots. Direct child targets and all other lifecycle operations follow the ordinary subtree rules.
- **Stopping cascades.** `stop` of a child team or of the root's team stops members deepest first, marking the child team `stopping` so nothing new is created or started inside it meanwhile; a later `stop` finishes an interrupted one. `up` brings back the child teams that were running. `delete` of a team with kept child teams is refused, listing them.
- **Cycles are refused,** a team containing itself directly or not, at `validate` and again at `create` and a full restart. There's no depth limit. Every runtime tree shares one message store; no bus opt-in is needed.
- **Check seating before each launch.** The lead lists the launches caused by each `create`, `up` or `start` and runs `brg-seat route <vendor> <model>` for each. The [seating plugin](../plugins/seat/README.md) answers `go` or `wait` from subscription quota. Unknown or failed usage is wait, never another vendor or model. The launch commands do not run this check automatically.
- **One tree store:** messages across child team edges use full member addresses and plain tree-wide reply IDs. Child team deletion preserves history and checks unacked messages to its members under the tree lock; deleted recipients no longer count as pending work.

## What you never see

- **Storage.** One message store per team tree at its root, with continuous numbering across stops, starts and template-file changes. Reads scan it; there is no index or archiving.
- **brg versions.** Members call `"$BORGCHART_BIN"`, the brg that started them.
- **Configuration changes** reach members when they next start, without stopping their running siblings.

## Limits

- **Trusted, same-user operation.** Members can reach each other's terminals; nothing isolates them.
- **A reboot stops every team.** brg refuses a state folder under `/tmp`, so messages survive it.
- **Restricted members have no inbox recovery.** Granted plugins can send to their parent.

## Open

- **Sessions:** whether separate groups of teams (`--session`) are needed at all. They are kept minimal for now.
- **Secrets:** how a hosted brg would map them to a cloud secret manager.
