# `brg` commands

A **team template** is a folder holding `template.yaml`; a **team** is a template running in one working folder, with its members, messages and notes ([concepts](concepts.md)). `brg create <template> [folder] [--name <name>]` makes a team; `up`, `stop` and `delete` act on it, and are safe to repeat.

**Naming things.**
- **A template** is a path to its folder (starting with `/`, `./`, `../` or `~/`) or a name looked up in the search paths of brg's configuration (`templates:` in `~/.config/borgchart/config.yaml`, or `$BORGCHART_CONFIG`; see [the format](format.md#configyaml)). Two folders with one name are refused, listing both; `templates/x` without `./` is refused with that hint.
- **A team** is `<template>-<suffix>` (`dev-team-k3f9`), and a **member** `<role>-<suffix>` (`lead-q8m3`). A bare name is a role; only `create` takes one. Every member command and message refuses a role name, listing its kept members (including stopped ones) or naming `brg create <team>/<role>` when it has none. Outside a member, name the team in full: `dev-team-k3f9/lead-q8m3`. Inside a member, a bare member ID means its own team (`$BORGCHART_TEAM`). brg never guesses a team from a template's name or from which teams run.
- **A child team** has its full path as its team ID, for example `oncall-h4k2/dev-a7k2`. Addresses resolve the longest registered team prefix: `up oncall-h4k2/dev-a7k2` starts the child team, `stop oncall-h4k2/dev-a7k2/lead-c4nd` stops just its lead, and `create oncall-h4k2/dev-a7k2/helper` creates an agent member inside it. Child teams can contain further child teams. Every address segment must be a valid ID; empty segments, `.`, `..`, absolute paths and trailing `/` are refused before reading the registry.
- **Message commands** (`msg`, except `msg send`) take `--team ID`. It is required outside a member; inside one, it can only repeat the member's own team.

**Create-time choices.** For one agent, use bare keys: `brg create oncall-h4k2/helper --set vendor=codex,model=example-model,effort=medium`. For a child team, name its agent roles one level down: `brg create oncall-h4k2/dev --set lead.vendor=codex --set worker.effort=high`. Repeat `--set` or separate choices with commas; each key can appear once per role. Only `vendor`, `model`, `effort` and `remote_control` are settable. `remote_control=true` enables Claude Remote Control with login auth; `remote_control=false` overrides a template or team choice of true. Both persist on starts and resumes. Top-level `create <template>` takes no choices.

For Codex, `--set model=astra` selects the newest visible Astra model at start. The other tier aliases are `sol`, `terra` and `luna`. Status shows the resolved slug while that launch is running. A stopped member configured with a tier shows that tier until its next start. If the picker is unavailable, pin a full slug.

Only explicit keys are stored. At every start or resume, the team's choices for the role and then the member's choices layer over the current template, key by key. Vendor alone uses that vendor's pin; model alone keeps that vendor's pinned effort; effort alone keeps the resolved model. An ordinary unpinned role, including an explicit choice of its own vendor, uses vendor defaults. A vendor change needs a pin or an explicit model; effort needs a model. A vendor change is refused on roles with `args`, `connectors` or `remote_control`. Invalid choices refuse before fetching, issuing IDs or adding worktrees. If a template edit makes a stored choice invalid, its start refuses and names the member or child team to delete and create again. Unrelated members can still start or be created. For a running member, status shows the recorded vendor, model and effort and uses that vendor's pane rules. A launch using the vendor's defaults has no model or effort to show. For stopped members and uncreated roles, status shows the selection for the next start. If a stored choice is invalid, status keeps the row and its explicit `overrides` and shows the refusal in `detail`. In that case a stopped member shows any recorded vendor with null model and effort, and an uncreated role shows null for all three fields.

**Completion.** `BRG_COMPLETE=<shell> brg` prints the shell's registration (bash, zsh, fish, elvish or powershell). Load it when the shell starts, so it always matches the installed brg: in fish, put `BRG_COMPLETE=fish brg | source` in `~/.config/fish/completions/brg.fish`; in bash, `source <(BRG_COMPLETE=bash brg)` in `~/.bashrc`. On each tab press the shell runs brg with the same variable, and brg prints subcommands, flags, template names, team IDs and `<team>/<member>` addresses of kept members. It reads brg's records without a lock, so a tab press writes nothing and starts nothing. It uses `clap_complete`'s dynamic completion, which is outside semver; reload the shell after upgrading brg.

`brg <command> --help` documents each command. The bus pages cover message submission and examples (`msg send --help`), all unacked messages (`msg list --help`), the one wait and its outcomes (`msg wait --help`), store health (`msg integrity-check --help`), and packing (`msg pack --help`).

| Command | What it does |
| --- | --- |
| `brg validate <template> [--json] [--probe]` | Check the template folder and brg's configuration without starting a team. For each `brg-timer run <file>` process, the timer installed beside brg checks the schedule file. Lists each role's instruction files in order (`roles.<role>.sources` in `--json`) and identifies built-in run roles in text output. `--probe` also lists each vendor's MCP connectors (this starts your MCP servers) |
| `brg create <template> [folder] [--name <name>]` | Make a new team from the template working in `folder` (the current folder by default; it must exist), usually the repository it works on; start its `start: true` roles and plugin processes, and print its ID and tree. By default brg chooses a random suffix. For example, `brg create orchard --name north` makes `orchard-north`. Use lowercase letters and digits in words joined by single hyphens, up to 24 characters and 40 for the full ID. Choose a suffix no top-level team has used, including deleted teams. |
| `brg create <team>/<role> [--name <name>] [--branch <name>] [--repo <name>] [--run <schedule>] [--set [<role>.]<key>=<value>]` | For an agent role, make and start the next member (`<role>-<suffix>`) up to the role's `max` (default 1). `--name` makes the new member's or child team's ID `<role>-<name>`, named for its task: lowercase letters and digits in words joined by single hyphens, at most 24 characters, never a role's name, an ID the team issued before or another ID's suffix. For a team role, make a stopped child team; start it with `up <team>/<child-team>`. For a `worktree: true` role, brg first adds the new member's or child team's git worktree, on the new branch `--branch` names or detached at the folder's `HEAD`, and prints a line naming it, `<team>/<member>  folder <path>` (as `create <template>` and `up` do for each worktree they add). With `--repo`, select a real clone directly in the tree's top folder and start at origin's fetched default tip instead (below). Both flags require a role with `worktree: true`. Kept members and child teams count, running or stopped. At the limit, list them and refuse; for `max: 1`, point to `start`. A child needs its parent role to have a member. `--set` chooses vendor, model or effort for this creation (above). A timer process can pass `--run <schedule>` to mark a scheduled run of an eligible role granted its `done` action, or of its built-in `<plugin>-run` role. The built-in role requires `--run` and `--set vendor=<vendor>,model=<model>` and also accepts `effort` |
| `brg up <team>` | Start missing members and reconcile plugins. A stopped team brings back its `start: true` roles, the members running at its last stop and the child teams that were running. On a running team, brg restarts changed plugin processes, updates changed action-only plugins, unregisters removed plugins and applies the same changes recursively to running child teams. Stopped scheduled run members and stopped child teams stay stopped. Child team failures appear alongside the other results. Running members keep their sessions and get a restart command if the installed brg or their role template changed. If no work was needed, brg says `nothing to change`. An unfinished cascade must be completed with `stop` first |
| `brg start <team>/<member>` | Start that member again, or say it is already running |
| `brg up <team> --resume`, `brg start <team>/<member> --resume` | Start as above, but reopen each member's last vendor session (Claude `--resume`, Codex `resume`) instead of a new conversation, with a short note that its last turn may have been cut off. Every member's SessionStart hook records its session when it starts. A member started on its own with no recorded session is refused; a whole team starts such members fresh and says so, as it does a member whose role changed vendor since its session. Child teams that `up` restores resume too. A fresh start replaces the recorded session once the new one reports in, so resume before starting fresh. A resumed conversation keeps the opening prompt it started with: changes to the role's prompt or commands since then reach it only through a fresh start |
| `brg up <team> --template <path>` | Point a stopped team at its template folder's new place (the same template name), keeping its ID and messages |
| `brg up --check-caller` | Check whether the launch identity belongs to a current root lead. Used by `make up` before installing and by its preview. It changes no state |
| `brg stop <team>[/<member>]` | Stop one member or the whole team. Every full stop marks the team and all its child teams `stopping`, then stops deepest first, including teams with no child teams or team roles. `create`, `up` and `start` anywhere inside are refused until the cascade finishes. Unknown liveness keeps the mark and the folder held. Run `stop <team>` again to finish an interrupted cascade; a second stop keeps the record of who ran |
| `brg stop -r <team>/<member>` | Stop the member and its recorded subtree deepest first, including child teams. A member caller may target descendants, never itself. Holds the registry lock for the walk, so other lifecycle changes wait. Stops at the first failure before ancestors; repeat the command to finish. Each stopped member is removed from the next full-start snapshot. With a team target, this is the existing full stop |
| `brg delete <team> [--force]` | Remove a stopped team: its notes, state and registration. Refused unless every member is certainly stopped and its cascade is finished (`--force` never overrides this). Kept child teams must be deleted first. Unacked messages to its kept members (except those sent by the member running delete), unacked external replies at the root, and unreadable storage need `--force`. Child team history stays readable in the tree store and stops counting as pending work; deleting the root removes the store. The working folder is never touched |
| `brg delete <team>/<member> [--force]` | Remove a stopped member's live state, reserving its ID forever within the team. Incoming unacked messages from anyone except the member running delete are listed with a count and need `--force`; unreadable storage also needs `--force`. Its clean worktree is removed unless another registered tree uses it or a folder inside it; a worktree with uncommitted work or committed work not accounted for by remote-tracking refs refuses the delete, and with `--force` stays as it is. Running or unknown liveness is always refused. Kept children and child teams recorded under the member, running or stopped, are refused even with `--force` and listed by full address; delete them first. Immutable messages remain as history; messages to a deleted member no longer count as pending work and new ones are refused. `create <team>/<role>` issues a new ID; `up <team>` also replaces a deleted member of a `start: true` role. |
| `brg destroy <team>` | Stop a whole tree and forget it, so `brg create` starts it fresh. It takes a root team only; a child team is refused, and so is any caller inside a member. It first prints that the tree's notes and messages will be deleted, then stops the tree, then deletes every registration in it and the root's state folder (all child teams' state, the notes and the tree's messages), and removes the clean git worktrees brg added for its members and child teams, by `cleanup`'s rules. The root's own checkout is never touched. Open, unacked or undelivered messages and kept child teams never refuse it, and there is no prompt. If brg can't confirm that every member stopped, nothing is deleted. Working folders, checkouts and other worktrees are left as they are. It ends with the `brg create` command that starts the tree again under a new ID. If some folders couldn't be checked or removed, the tree is still forgotten, but destroy says which and exits 1 |
| `brg cleanup [<team>]` | Remove what brg left behind for deleted members and child teams, found from its records only. Removed: the git worktree brg added for each one, when no registered team, kept member or child team works at or inside it; and their leftover state from an interrupted `delete`. The worktree is removed with `git worktree remove`, never forced, when it is clean: no other repository or worktree inside it (ignored folders included); nothing modified, staged, untracked (ignored files aside) or marked skip-worktree or assume-unchanged; and no commit from its HEAD, HEAD reflog or `refs/worktree/` refs that no remote-tracking ref reaches. Each git command has 60 seconds. Left and listed: a worktree with work in it. A worktree git can't check is left, and the run exits 1. Only a person may omit the team. A member must name its own team or a team in its subtree. Without a team, it also removes state folders named for team IDs brg issued that are no longer registered. When a member names its own team, cleanup removes only that team's direct leftovers. When a member names a team in its subtree or a person names any team, cleanup includes that team's child teams recursively. Work folders, kept members' and child teams' worktrees, other worktrees and messages are never touched. Exits 1 if anything couldn't be checked or removed |
| `brg templates [--json]` | The templates in the search paths, each with its teams (running or stopped), then teams of templates elsewhere. Child teams remain listed as registered teams with their full nested IDs and working folders |
| `brg status [<team>] [--json \| -w \| -i]` | Show a team tree, or, bare, every top-level team with its child teams nested once beneath their parent members. Each child team shows its template and how many of its own members run, with those members beneath it. A header names the team, its template folder and its working folder; on a terminal (and in `-i`, and in the tree `create`, `up` and `start` print) it names the team and its working folder, with the home folder as `~`. Members show vendor, model, state, positive unacked count and details, with `run: <schedule>` for scheduled run members. On a terminal (and in `-i`) the vendor is its one-cell mark, `§` for Claude and `Λ` for Codex, as in `§ opus high`, and a member with no declared model shows the mark alone; piped text keeps `claude opus high`. A member at folder trust is `blocked (folder trust)`. A Claude member at the "Adding a new directory" prompt is `blocked (new folder)`. Both interactive Trees show the full observation age in the state cell when it fits and offer Enter to attach. Plain status and watch keep the `brg attach` command. An agent or team role with no member or child team shows `not created (start: false)` or `not created (start: true)` for `max: 1`, or `on demand (none created)` for `max > 1`. On a terminal (and in `-i`) these rows of `start: false` roles are left out, unless they have choices or a shown row hangs beneath one; piped text and `--json` keep them. A name in italics is a role with no member yet. The last column lists each member’s plugin processes by name in brackets, followed by warnings and other details. A stopped process shows its state in quiet ink, as in `[github, timer: stopped]`. An exit, error or stale report appears beside the name in the alert colour. Processes without a delivery member appear on their team’s first root member by ID, or on their own row when there is no root member. `--json` gives the same tree order; every row's `team` is its full team path. Rows carry `kind` (`member`, `role`, `team` or `plugin`), `name`, `template`, `restricted_access` (a boolean; false on rows without an agent), and applicable `member`, `role`, `parent`, `run` (a scheduled run member's schedule), `start_id`, `liveness`, `unacked`, `worktree` (for a member or child team of a `worktree: true` role), `activity` (for any live member, idle ones included), and `remote_control_url` (when a running Claude session has a known Remote Control address; its name links there on a terminal, outside the watch screen). `vendor`, `model` (name only) and `effort` are separate resolved fields on member and agent-role rows; missing model or effort is null. Rows with choices also carry `overrides`, merging only the explicit team and member keys. Empty roles with choices show their resolved vendor, model and effort in text too. Readable child team rows carry their own team path and a numeric `running` count, excluding deeper child teams. An unreadable child team keeps its row with `state: unreadable`, its error in `detail` and no running count. Parents within a team are local member IDs; a child team's parent is a full member address, and its root members point to the child team's path. `start_id` is retained after stop and changes on restart. Unacked counts for the whole tree come from one store snapshot, including zero for readable counts. An unreadable store omits counts and adds a check note; a busy store asks for a retry. On a terminal, columns are name/tree, state, vendor/model or template, then details. Terminal status, watch and the in-team interactive tree show a `borgchart` summary band above the tree. It puts rows needing you first, followed by working and idle members and unacked messages. Piped text retains its original column order and has no band; piped `-w` keeps its summary under the tree. Painted output uses teal for working members and their summary count, a padded filled red label for attention states and the need-you count, and a gold `◆` for running nested teams. State words and marks carry the meaning as well as colour. On a terminal, `NO_COLOR` keeps the terminal layout and state marks, unpainted; it suppresses filled labels and motion. `-w` refreshes member data every `--interval` seconds. On a painted terminal it opens an alternate screen with `tree` and `messages` tabs: Tab switches, and `q`, Esc or Ctrl-C quits and restores the terminal. The tree uses the same renderer as `-i`, without selection and with the blocked member's attach command under its name. Both live trees fold unmarked rows by default. These include stopped or never-started members, stopped child teams and their descendants, and empty roles that the terminal normally shows. Members with plugin alerts, standalone plugin rows and rows with a state mark stay visible with their ancestors, including alerts (such as exited members), stopping, and unknown or unreadable rows. A `▸` line counts folded children of a common parent by kind. In watch and either interactive Tree, press `a` to show all rows, including empty roles the terminal normally leaves out, and `a` again to fold. The choice lasts for the session. The messages tab shows members and outside parties as nodes, parent routes and outside-message routes as edges, and new messages as directed comets making three slow passes. The newest message’s route stays lit with its ID, including when opening a store whose newest message is already acknowledged. Faint rounded boxes group child teams and their descendants; a child team whose box would enclose another team's node or an outside party has no box. Waiting recipients show `[n]`; the waiting line lists message IDs and the oldest age. An acknowledgement flashes `✓`, and two event lines show sends, acknowledgements with latency, and delivery without acknowledgement. Message bodies and their lengths are never shown. Below 120 columns labels are shortened; hidden labels are counted with a prompt to widen the terminal. A bare watch opens the first tree on the messages tab; j/k or the arrow keys cycle through trees on the messages tab when more than one tree exists, keeping the selected team across refreshes. Its header identifies the tree. Painted watch leaves no final frame in scrollback. Piped and `NO_COLOR` watch keep the plain refreshing output and UTC refresh time, with no tabs. In `-w` and `-i`, working rows share a braille spinner that advances every 500 ms; it stops when none are working. Inside a team, `-i` shows the same tree and summary in a rounded grey border with a bold title. Press j/k or the arrow keys to move, Enter to expand a fold or attach, r to refresh, and q or Esc to quit. Detach with the tmux prefix, then d. Both interactive screens have one footer line for available actions and feedback. Outside a team, `-i` opens Tree with live [Activity](#owner-console-activity) below it. Tab and Shift-Tab switch between Tree and [Needs you](bus.md#damage-and-status). Both views show the Needs you count separately from member alerts. See [owner console keys](#owner-console-keys). Bare screens pick up teams created or deleted at the next refresh. Enter attaches to the selected member in its own team; child team and role rows do not attach |
| `brg secret add <tree> <NAME>` | From the owner shell, register or replace a plugin secret for the root team. Pipe the value from a secret manager. For a running team, use `brg up <tree>` to apply it |
| `brg secret list <tree> [--json]` | List registered names and missing names from the tree's current recorded templates. For each missing secret, show the registered name, team, plugin, env variable and the command to register it. JSON contains `registered` and `missing` arrays. Each missing entry gives its `team`, `plugin`, registered `name` and `env` variable |
| `brg secret rm <tree> <NAME>` | From the owner shell, remove a registered value. Running plugins keep their current values until restarted |
| `brg attach <team>/<member>` | Open a member's live session; detach with brg's tmux prefix, then `d`. brg's tmux server runs without your own tmux config unless brg's configuration sets `tmux.user_config`, and a change to it applies only once every team on brg's server has stopped and the server starts again. To keep your own bindings without a restart, attach from inside your own tmux; brg's prefix is then tmux's default, Ctrl-b (press it twice if your own prefix is Ctrl-b too) |
| `brg logs <team>/<member> [-n LINES]` | Show recent output of a member, or of a plugin process (`<team>/_<plugin>`) |
| `brg msg send [--external NAME] TARGET TEXT [--reply-to ID] [--allow-unknown] [--from MEMBER] [--json]` | Record a message, then queue it for Codex or optionally type it for Claude; `TEXT` may be `-` for stdin. Without team context, outside callers default to `external:owner`; `--external NAME` overrides it. Members retain their fenced identity. Routes between teams in the tree use full addresses and one tree store. Parentless vendor members of independent top-level teams may also send by full address; the record belongs only to the recipient's store |
| `brg msg list [--member ID \| --external NAME] [--full] [--json]` | List every unacked message to you, oldest first; --full includes bodies. --member accepts a bare ID in the caller's team or the team named by --team, or a full address anywhere in the tree. Reports that it checked the open set and numbering tail. Reading never acknowledges |
| `brg msg wait [--external NAME] [--timeout SECONDS] [--full] [--json]` | Checks open messages and the numbering tail. New unacked messages return at once. Existing messages return after 60 seconds if still unacked. Errors also wait at least 60 seconds; fenced/help/signals are exempt. Timeout 60–86400 seconds, default 86400, exits 9. A stopped/exited/replaced member exits 8 (`fenced`); stop waiting. Store lock attempts respect the deadline |
| `brg msg read ID [--json]` | Show one message in full, including an acknowledged one |
| `brg msg ack ID… [--external NAME] [--json]` | Acknowledge messages addressed to you. Acking twice is a no-op. A write failure after an earlier commit or an ack with uncertain durability exits 1 and reports where the batch stopped and what remains. See [acknowledgement results](bus.md#commands) |
| `brg msg integrity-check [--json]` | Audit the whole store, including settled history, for gaps, unreadable files and stray temporaries. Every start in the root team, including adding or starting one member, also audits the whole store. The audit is read-only. With [automatic packing](bus.md#automatic-packing) enabled, a command can pack an eligible range after output |
| `brg msg pack --team ROOT [--dry-run]` | From outside any team, pack full ranges of 1,000 settled messages and finish interrupted cleanup. Use the exact root ID. Preview eligibility and cleanup with `--dry-run` without writing. See [message commands](bus.md#commands) |

**Creating a tree that needs secrets.** Register each name against the new root ID before running `create`. For example, pipe `example-secrets read fake://orchard/pager-token | brg secret add orchard-north PAGER_TOKEN`, then run `brg create orchard --name north`. A create refused for missing names prints their add commands and a retry command with the suffix chosen for that ID. If create issues the ID and rolls back before any window starts, choose a new suffix and register the values again.

**Creating from a folder of clones.** Each child team selects one clone. Teams can share it in separate worktrees. The root lead sequences overlapping work.

```sh
brg create <root>/dev --repo widgets --branch fix-rounding
brg create <root>/dev --repo gadgets --branch fix-rounding
```

`--repo` accepts one immediate child name in the tree's top folder. The child and its `.git` must be real directories: paths, symlinks, linked worktrees and bare repositories are refused. brg asks `origin` for its current default branch (including `master` or a renamed default) and fetches it before the registry lock and before issuing anything. Missing origin, unavailable credentials or network failures refuse creation. Fetch uses the caller's credential configuration with terminal prompting disabled. The original clone's working files, index and checked-out branch stay as they are. Creation prints the repository and short commit, for example `· widgets at 3f2a91c`. Without `--repo`, the start remains the working folder's `HEAD`, so an implementer inside a child team inherits that child team's committed work. Clean worktrees delete without `--force`; deletion, cleanup and destroy find their repositories through Git's own records, ignoring child `.git` files and refusing duplicate ownership.

## Owner console keys

Needs you and Tree use vim-style navigation. Press j/k or the arrow keys to
move one item or row and g/G to go to the first or last. Page Up and Page
Down move by a page with overlap when space permits. Ctrl-u and Ctrl-d move
by half a page. In Needs you, headings and the blank line between visible item
sections take up space in the list pane. Movement always selects a whole item.
The selected item's details appear to the right at 120 columns or more and
below the list at narrower widths. The rule below the list shows the range
when some items are off screen.
Press J and K to scroll long details down and up one line.
Press R on a message to compose a reply. The original replaces the list and
the draft replaces the detail. Use Page Up and Page Down to page through the
original with one line of overlap when space permits. Enter sends a nonblank
reply and Esc cancels it.
In Tree, press a to show all rows and a again to fold quiet rows. Enter
expands a fold or attaches to a member. Detach with the tmux prefix, then d.
When the Tree exceeds its pane, the Activity rule shows the selected row's
position among the current selectable rows, including headers and folds.
For a member it also shows the team path and member name. On narrow screens
the team path is shortened in the middle. If the full member name with
`…/` cannot fit beside the Activity title and row position, only the row
position is shown.
Press r in Tree or Needs you to reread local status. Keys stay active during
the read. Repeated presses during a read queue one more pass. After four
seconds without fresh local data, a marked line under the header shows its age
until a new pass lands. GitHub keeps its own refresh interval. Tab and
Shift-Tab switch views. The footer names the other view and shows the
actions available for the selection as space allows. Action feedback
occupies the footer until the next key.
Esc returns from Tree to the selected need and clears feedback. Esc in
the Needs you list selects the first need.
Press q to quit from the top level or Ctrl-C to quit from any view.

The owner header brackets the current view and shows the Needs you count in
both views. Member alerts, working and idle members, and unacked messages
follow as space allows. Each summary group is shown whole.
The right side of the header shows Local and Reviews separately. Reads that
take longer than about 180 milliseconds show as reading. A complete read shows
its age, and a partial or failed read is marked as such. The header fits the
view tabs, count and its qualifications, and member alerts first. On narrow
screens, compact reading cues (`Local…` or `Reviews…`) and failure cues
(`Local!` or `Reviews!`) can take space from other member groups. Longer cues,
settled ages, and partial labels use spare space. A cue can be omitted when
space runs out.
The Needs you count covers known actionable items. It is
qualified with `reviews unknown` until the first review search finishes,
`reviews partial` when reviews may be missing, and `inbox partial` when an
inbox could not be read. The warning line names the affected trees when space
allows.
Narrow views shorten combined warnings and may show just `unknown` or
`partial`. A partial or failed local read adds a question mark after the count,
as in `0?`, even while a new read is underway. The same mark indicates an
incomplete count when a review or inbox warning cannot fit. If the whole count
and its question mark cannot fit, the number is hidden.
An empty list says “No items found” when a source is stale, partial, has
failed, or is awaiting its first result. “Nothing needs you” means the
latest results are fresh and complete.

## Owner console reviews

Needs you includes open, non-draft pull requests directly requesting the
caller's review, with passing checks or no checks on the current head.
A message shares one item with a review in the sending tree when it names
only one pull request and includes the review's exact URL. Links with extra
paths, queries or fragments count as references to their pull request.
If several messages match, the review goes with the newest one. A paired
item keeps the message's age and counts once in the Needs you total.
Standalone reviews appear under Reviews and take their age from the latest
review request.
The alerts count tracks member alerts separately.

The console uses `gh` from the caller's PATH and its current login on
`github.com` or the host specified by `GH_HOST`. It loads reviews in the
background on entry and at most once a minute while open. Each search examines
up to 20 matches, 50 current reviewers, the latest 50 request or removal
events, and 50 check results per PR. Only rows with complete evidence of
eligibility appear. If the search or any of those pages are truncated,
the Reviews heading shows a notice that reviews may be missing. A transient
read failure clears review rows until the next successful read. A pending
merge keeps its review visible until the operation settles. If `gh` is
missing or signed out, the heading shows how to restore reviews. The heading
with its notice stays visible when review rows are off screen, paired or unavailable.
That standalone heading has no item count.
Reopen the console after installing or signing in to `gh`.

In Needs you, the selected review's details show its description and check
state. Press o to open the pull request in a browser or y to copy its link.
A paired item's details also show the original message and sender. Press
R to reply to that message or e to mark it done. When a review goes away,
its message stays in Needs you until it is acknowledged.
Press m to see the repository, number, title, full head SHA, checks and
merge method in a popover. Once these fields fit on the screen, unmodified y
closes the popover and rechecks the pull request before submitting a merge
for that exact head. The review shows “Merging…” while the console stays
usable. One merge can run at a time. Press n, Esc or q to cancel the
confirmation. Use GitHub to merge pull requests that require a merge
queue. The merge method defaults to a merge commit and can
be set with [`review_merge_method`](format.md#configyaml).

GitHub's asynchronous merge API can merge other open pull requests lower
in a stack. The console checks the complete stack before submitting and
asks you to merge open pull requests below the confirmed one first. The
API guards the confirmed head SHA. Stack membership can still change
between verification and execution.

GitHub commands run without prompts. Verification and each result read have
eight seconds. Submission has a separate twenty-second deadline.
After GitHub accepts the request, the console checks its result after one
second, then two seconds, then every five seconds while it stays pending.
It stops after three consecutive read failures. A pending request that
already exists is followed only when it matches the confirmed head,
method and direct-merge settings.
Reads and merges capture up to 2 MiB of stdout and 16 KiB of stderr.
The browser action waits up to eight seconds for its launcher. The merge
result appears above the footer and stays visible while you navigate or type
a reply. Press Esc outside a reply to dismiss it, or open another merge
confirmation.

A refusal or failure from GitHub shows a safe first-line reason when
available, or guidance to check the pull request. An authentication error
prompts you to sign in to gh. A personal access token permission error
prompts you to check the token's permissions for the pull request.
If GitHub says the PR was already merged or queued, or the result is
uncertain, the console reads the exact pull request again with its own
eight-second deadline. It reports whether GitHub shows the PR as merged,
still open or closed without a merge, and notes a changed head on a
merged PR. A still-open PR could be queued or processing. Check the pull
request on GitHub if the outcome remains unknown. Each confirmation
submits at most one merge.

Quitting during a confirmed merge leaves the interactive screen and names
the PR and wait limit. The console lets verification and submission finish
and stops polling for the result. It discards queued terminal input,
including Ctrl-C, before restoring normal input and printing the result.
If the merge may still be processing, it names the PR to check on GitHub.

## Owner console Activity

Only `brg status -i` from an outside caller shows Activity previews. The panel
at the bottom of Tree considers the last 64 message IDs in each readable tree,
including acknowledged and member-to-member traffic. A backwards clock step can
put a message with a later timestamp outside the last 64 IDs. Naming a team
scopes Tree. Activity shows one unpadded log line per message, like
`roads-west  14:05  span-fir/lead -> @owner  Survey complete`. The bold label
names the sender's root tree or, for an outside sender, the message's store
tree. Member paths are relative to that root. A child path keeps its root if
its first segment below the root matches a root tree ID from the snapshot or
recent message addresses, including the row's root. A recipient in another
tree includes its root. Outside names start with `@` in either direction, so
`@owner` is distinct from a member shown as `owner`. Sender and recipient use
different colours, with plain UTC time, arrow and preview. Rows are sorted by
the full recorded time, newest first, then by store tree name and newest
sequence in that store. A busy or unreadable store can leave gaps while other
trees' traffic stays visible.

An ID with a generated-format suffix can display as its role when the
snapshot confirms that role and its short name is unambiguous at that team
path. Kept and stopped members, issued IDs in the root record, and addresses
from the recent message windows all count when checking for conflicts.
Addresses with no confirmed role keep their full names.

The console keeps up to 64 recent rows for display and takes up to 1 KiB from
the start of each message. The preview uses the space left by that row's
labels. Narrow widths shorten long labels with `…` and keep the `@` on outside
names. Long paths with similar endings can still look alike in narrow panes.
Below 36 columns, Activity shows the team and preview, and below seven
columns it shows the preview alone. A trailing `…` marks a preview cut by
the available columns or the 1 KiB input cap. A short terminal shows an
`Activity hidden` rule with room for the Tree position cue. Viewing Activity
leaves message state untouched.

## Runtime

- **tmux:** brg runs its own tmux server (`tmux -L borgchart`) with its own config; your `~/.tmux.conf` is read only with `tmux.user_config` in brg's configuration. Each team is one session, `brg-<team>`, with one window per member and per plugin process (`_<plugin>`).
- **Folders:** members start in the team's working folder, or in their own git worktree for a `worktree: true` role. brg's own files live in the team's state folder (`$XDG_STATE_HOME/borgchart/<team>/`, or `$BORGCHART_STATE_HOME/<team>/`): `notes/` and brg's private files, plus `messages/` at the tree root only. All child teams share that root store. A working folder that is the same as, inside or around brg's state folder is refused (brg's worktrees live beside it, in `<state>-worktrees/`), and so is a restricted member's folder around the template folder; a state folder under `/tmp` is refused.

- **Child teams:** child teams share the team's folder unless their role sets `worktree: true`; then brg adds each new child team its own git worktree when it issues it (`create`, or `up` when it gives a `start: true` role a new member), detached at the folder's `HEAD` or on `create --branch <name>`, and `delete` removes it when clean and unused by other trees. Starting an existing member never adds one.
- **Member lifecycle callers:** a person may act on anything. A member at its latest running start may create, start, stop or delete members and child teams anywhere in its subtree. It may also run `brg cleanup <team>` on its own team for direct leftovers or on a team in that subtree for recursive cleanup. Authority follows recorded parent edges within a team and across child teams; the caller's start is checked in its own team under the registry lock that covers the change. Outside the root lead reconciliation below, members cannot manage themselves, ancestors, siblings or independent teams, or create independent teams; ask a person, or declare a team role and use `brg create <team>/<role>`. A child team's roots cannot manage their own child team or each other. Stopped, replaced and incomplete starts are refused. Creating a child requires a kept parent member. Parent roles and plugin `delivers_to:` targets must name agent roles with `max: 1`.
- **Root lead reconciliation:** a member of a top-level team with no recorded parent may use plain `brg up <team>` from its current running start on any running top-level team, including its own. This starts missing `start: true` members and applies plugin changes in the target and its running children, skipping saved stop snapshots. If a plugin change would close a team's last live window, brg leaves that plugin running and tells the owner which `brg up <team>` command to run. Direct child targets, `--resume`, `--template` and other commands use ordinary permissions.
- **Checkouts:** `create`, `up` and `start` warn on stderr and proceed when a member's folder is the same as, inside or around a folder a team in another tree holds: one of its members runs there, brg can't tell that member stopped, or the team has an unfinished stop cascade. For each overlapping pair of folders, the command warns once per other top-level tree and counts its running members there, including child teams. Members of both trees can change the same working files. A fully stopped team holds no folder against other teams. Members of the same tree may share a folder without a warning.
- brg starts and resumes Codex members with `--no-daemon` to select the embedded server required by their per-session settings. This suppresses the shared background server warning.
- **Permissions:** Unrestricted Codex members run with `--approve-for-me`: workspace-write sandboxing, network access and automatic review for operations outside their routine writable roots; unrestricted Claude members get `messages/` and `notes/` through session settings (`permissions.additionalDirectories`). A role's own `--add-dir` replaces those folders; Claude may ask about each such folder, and brg leaves the prompt for a person. Restricted members keep their existing gate and writable-folder restrictions.
- **Environment:** windows start with a small environment copied from your shell (`PATH`, `HOME`, `LANG`, `TMPDIR`, `XDG_*`, `BORGCHART_CONFIG`, …), plus what each needs: `BORGCHART_TEAM`, `BORGCHART_MEMBER`, `BORGCHART_ROLE`, `BORGCHART_NOTES`, `BORGCHART_BIN` and the current start ID `BORGCHART_INCARNATION`. Child team roots' windows also get `BORGCHART_PARENT`, their parent's full address. With `auth: api_key`, each member gets its own vendor's key (`ANTHROPIC_API_KEY` or `OPENAI_API_KEY`) by name; with `login`, neither. Plugin secrets come from the root team's [registered store](format.md#registered-plugin-secrets). Shims read 0600 plugin settings files, which brg removes at stop. The root team's separate 0600 store survives stops until the root is deleted. Unrestricted members run as your OS user and can read either file.
- Claude members start with `CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=false` so suggested prompts do not look like drafts during message delivery. They also get `CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP=1` so Claude keeps background `brg msg wait` commands running under memory pressure.
- **Plugin actions:** shims require the invoking member's own launch identity and preserve its incarnation. Missing, mismatched, stopped or replaced identities are refused before the action runs; direct operator invocation is refused too. Store identity must be readable.
- **Restricted start-up check:** a restricted member's gate must report in when it starts. If it doesn't, or the member stops at any prompt first, the start stops it rather than let it run unprotected. The one exception is its vendor's folder-trust screen (Claude or Codex): the start leaves it there and says to attach. brg never answers Codex's, and answering either yourself is your decision to trust that folder; `msg send` still refuses the member until its gate reports in.
- **Inactive gate:** `msg send` refuses any restricted member whose gate has not reported in, and `status` shows it as `gate-inactive`.
- **Copy mode:** a member's pane that tmux has in copy mode (or another mode, after scrolling back in `brg attach`) would send keys to tmux, not the member. So `msg send`, the wake and a start's folder-trust answering type nothing into it until it leaves that mode (usually `q`), and `status` adds that to the member's details.

## States

`status` reads each member's state from its screen with per-vendor rules (bundled; override in `$XDG_CONFIG_HOME/borgchart/rules/<vendor>.yaml`):

| State | Meaning |
| --- | --- |
| `idle` | Waiting for input |
| `working` | In a turn |
| `blocked` | At a prompt that needs a person. For Codex's question panel, status shows `question-prompt` and the `brg attach <team>/<member>` command to open the pane and answer. `blocked (folder trust)` at its vendor's folder-trust screen, with the detail "waiting at folder trust: `brg attach <team>/<member>`" (`--json` keeps `"state": "blocked"` with `"rule": "trust-dialog"`). `blocked (new folder)` at Claude's "Adding a new directory" prompt, with the detail "waiting at Claude's \"Adding a new directory\" prompt: `brg attach <team>/<member>`" (`--json` keeps `"state": "blocked"` with `"rule": "add-dir-dialog"`). |
| `unknown` | Running, but no rule matched (e.g. after a vendor update changed the screen) |
| `gate-inactive` | A restricted member whose gate hasn't reported in; it gets no input |
| `exited` | The program ended (with its status when tmux knows it) |
| `not created (start: false)` or `not created (start: true)` | A role with no member yet (a row with `kind: role`), following its `start` setting |
| `on demand (none created)` | A `max > 1` role with no kept members |
| `not started` | A member that has never started in the team |
| `stopped` | Ran and has ended; printed `stopped (should be running)` for a `start: true` member while the rest of the team runs, with `"expected_running": true` in `--json` |
| `stopping` | A team or child team has an unfinished stop cascade; run `brg stop <team>` to finish it before creating or starting inside |
| `unreadable` | A kept child team could not be read; its detail shows the error. Other readable members and child teams remain visible in text, JSON, watch and interactive status |

Plain status and plain watch can show `blocked since <UTC timestamp>` and the attach command for a blocked member. Both interactive Trees and painted watch show the full age in the state cell when space allows, for example `blocked (folder trust) 20m` or `blocked (new folder) ?` when the observation age is unknown. Additional prompt information, such as a permission dialog or a trust prompt for the whole repository, appears under the member’s name. `--json` includes the same timestamp as `blocked_since` when recorded. The timestamp marks the first recorded status observation of the block in this start and survives closing and reopening status. When status records that the pane is idle or working, a later block gets a fresh timestamp. A restart always starts fresh. Changes between observations can go unseen. Status reads panes during lifecycle operations. If status can't read the current pane or update its state, it can still show the member, and the timestamp may be absent.

A `blocked`, `stored` or `uncertain` send to a running recipient adds `delivery <outcome> since HH:MMZ: <reason>` to its row until the next `typed` or `queued` delivery, or until an ordinary member has no unacknowledged messages. Claude sends outside the screen-verification size budget create no alert. `--json` includes `delivery: {outcome, reason, at, id}`. Inbox-only interactive Claude members and stopped recipients create no delivery alert, and a restart ignores the previous start’s record.

For a running Codex member, status checks for a session recorded for this start after a 30-second startup grace; a missing session adds `brg can’t deliver to codex <version>: no Codex session recorded for this start`. For a running, non-interactive Claude member that reads `idle`, each status refresh checks the styled input box. An unreadable layout adds `brg can’t read <vendor> <version>’s input box: <reason>`. A readable box in Vim normal mode is fine. Delivery and unreadable-box failures give the row a red `!` and count in “need you”; `blocked`, `exited` and `gate-inactive` keep their own marks.

A running member with a version absent from `rules/wake.yaml` (or its `$XDG_CONFIG_HOME/borgchart/rules/wake.yaml` override) shows `<version> not verified: run the live tier (CONTRIBUTING.md)` and `verified: false` in JSON. If the rules cannot be read, the notice shows that error instead. Verified versions have `verified: true`. This is a plain notice and does not count in “need you”.

States are advisory: they gate `msg send` for safety, not access.

### Activity

A vendor's rule file may also say where its terminal title describes the session. Claude Code titles its terminal with its own short summary of the topic, so `status --json` can include `"activity": "Review open GitHub issues"`. It is the session's topic, not its current step, it changes when Claude Code retitles the session, and it is cut at 60 characters. Codex's title names the folder, so Codex members show none. The text is the agent's own: treat it as a label, not a report. The rule is `activity:` with a `title` pattern whose first capture group is the text, and optional `none` patterns that discard it:

```yaml
activity:
  title: '^\S (.+)$'
  none: ['^Claude Code$']
```

Stopping a team continues through its readable child teams even when another child team's
state is unreadable, then reports the unreadable child teams and exits non-zero. Restore
their state and retry `stop` to finish the cascade. Kept child teams, including unreadable
ones, must be deleted before deleting their parent team. If the recorded tmux socket
is absent or refuses connections, its windows are gone: members with no recorded
process, exited processes, or starts recorded under a different machine boot let
the cascade finish. A single-member or `-r` stop also succeeds when the recorded server
is absent for a member with no recorded start, an ended start or an old-boot start.
Each start stores the Linux boot ID or macOS boot-session UUID; a missing or unreadable identity remains conservative. Reachable live panes
still count as alive. A surviving or unconfirmed same-boot process keeps it marked; the refusal names the member and PID to end
before retrying `brg stop <team>`. Other server errors keep it marked: fix the
reported error, then retry `stop`. Stopping a child team separately removes
it and its descendants from every ancestor's next full-start restore list.

## `brg msg send`

- **Identity and route:** without team context, outside callers default to `external:owner` for send, list, ack and wait; `--external NAME` overrides it. A plugin process with only `BORGCHART_TEAM` set must still name `--external NAME` to send, ack or wait. Members cannot use it and can send to other addressable members of their tree. If either member is restricted, the route must connect a parent and child. Only root members of the tree's root team may send to `external:NAME`. Between teams in the tree, use the full `team/member` address. The tree shares one store and numbering; queue, typing and restricted delivery use the recipient's own start and guards across edges too. The delivered envelope and long-message pointer label same-tree senders outside the recipient's parent and children as “a member of your tree, not your parent.” Lifecycle subtree authority does not widen message routes. `--from MEMBER` asserts a parent route within one team, not authorship: members must name themselves; external relays stay `external:NAME` and their envelope says “relayed for MEMBER.”
- **Independent trees:** parentless unrestricted members of different top-level teams may message one another by full address, without opt-in. Child-team roots, non-root or restricted members, `--from` and `--allow-unknown` refuse. Only the recipient's store gains a record and allocates its ID; text names its tree and JSON includes `store`. Missing stores or damage in the open set, numbering tail or named reply references refuse without initialization. A stopped target returns `stored`, exit 0. The sender is fenced in its own tree just before commit while only the recipient store is locked; a stop in that last instant may still allow its final message. The envelope labels another tree's root member, not the owner. No other-tree lifecycle, read, list, ack or secrets access is added, and member `--team` remains own-team only. Status, logs and attach already reach every tree. These same-user checks prevent mistakes, not hostile processes running as you.
- **Durable first:** ordinary sends commit before delivery. Every Codex recipient gets its next turn through `codex queue`, after any running turn; `interactive` and `--allow-unknown` have no effect on that path. The queue command uses the recipient's recorded base environment and current session. A stopped or replaced start is never queued, and queue never gets `--resume`. An interactive Claude recipient stays inbox-only; other Claude recipients get guarded typing. Code 0 means the ordinary record committed, including stored, blocked or uncertain delivery. If a record was linked but its directory could not be synced, code 5 reports uncertain durability and names its ID and store. Inspect it before retrying.
- **Queue outcomes:** exit 0 is `queued`, or `blocked` when an existing pane rule recognizes a prompt awaiting a person; the turn is still queued once. A nonzero queue exit leaves ordinary messages `stored` with its reason. With no answer within ten seconds, delivery is `uncertain`: may have been queued; do not resend. On a start under 30 seconds old, send waits up to five seconds for a current session. Drafts and screen layout do not block queueing. Queueing leaves UI pickers unanswered. A recognized blocked pane names its rule and an attach command; a person must answer before its turn can run.
- **Guarded Claude input:** one tagged bracketed paste followed by Enter, including while Working. Re-read the exact incarnation/pane and preserve drafts. Visible dialogs and copy mode prevent input; unknown state needs `--allow-unknown`, which does not override other guards. Recheck exact composer contents before Enter. No guarantee closes the race after that check, or orders concurrent typing.
- **Claude screen verification:** wait up to three seconds for paste rendering and for submission after Enter. Envelopes fit at most 3 lines and 800 bytes, plus ten estimated screen lines limited to half the captured pane rows. Claude Code 2.1.326 folds pastes above 3 lines or 800 characters. Larger ordinary messages get a one-line pointer to `msg read ID`; restricted delivery refuses before commit. Wide or combining characters can fail exact verification after paste. Never clear a draft automatically. If verification leaves text behind, the recipient or a person controlling its pane must inspect it before further input; senders without pane access should notify that owner.
- **Text and references:** at most 16 KiB of body, plus bounded envelope bytes; newline and tab are allowed, other controls and leading `/` or `!` refused. `TEXT` of `-` reads stdin. Repeat `--reply-to ID` for existing tree-wide message IDs (up to 32), with plain references such as `m1`. In a cross-tree send, each ID must name a message from that exact peer to you in your own store; it is saved as `<your-tree>:m1`. Missing, malformed or unrelated references refuse before publication. The recipient acks locally; the sender cannot see its ack, so reply when taking a request on. Keep the printed ID and tree to match replies.
- **Acknowledgement:** ordinary recipients explicitly `msg ack ID` when taking responsibility. Typing never acks; ignore an already-acked duplicate from a msg wait. Message content retains the sender's authority, not the owner's authority.
- **Restricted:** Codex preflights a live start with a pane, active gate marker and session recorded for this start before recording; Claude preflights the live gate/pane, empty composer and typing budget. Immutable `ack_required: false` records get no ack hint or new grants. A postcommit failure is `recorded-not-delivered`, or `uncertain` for an unanswered queue call, and returns nonzero with its ID. Retry may duplicate history and uncertain input. There is no inbox recovery.
- **JSON:** retains `ok`, `code`, `message`; adds `outcome`, committed `id`, `store` (the tree holding that ID), `delivery` (`typed`, `queued`, `stored`, `blocked`, `uncertain`, `recorded-not-delivered`) and reason. `blocked` means committed but waiting for a person; do not resend.

| Code | Outcome | Meaning |
| --- | --- | --- |
| 0 | `committed` | Ordinary record committed, or restricted record committed and submitted; not proof of accepted work |
| 2 | `usage` | Syntax/flags or missing outside identity |
| 3 | `not-alive` | Unaddressable target, or restricted target not running |
| 4 | `blocked` | Restricted dialog or copy mode prevents input |
| 5 | `refused` | Text, identity/fencing, route, reference or storage refusal; restricted input failure/uncertainty, with committed ID when present |
| 5 | `uncertain` | A linked record's directory could not be synced. Inspect the reported ID in its owning store before retrying |

## Worktree removal checks

`delete` and `cleanup` preserve uncommitted work, skipped index files and nested repositories. For committed work, they check HEAD, its reflog and private worktree refs against local remote-tracking refs. A tip is accounted for when it is reachable from a remote-tracking ref, or merging it into a remote-tracking tip succeeds without changing that remote tip's tree, including commits with no content change. Its ancestors are then accounted for too. This allows squash-merged branches and equivalent rewrites to be removed; changed amendments and conflicting rewrites still refuse when their old content cannot be accounted for. Refusals list the remaining commits by short hash and subject.

These checks do not fetch. Fetch remote updates before retrying a refusal; stale remote-tracking refs can also retain work a remote has since deleted. With no remote-tracking refs, committed work stays. When a custom merge driver is configured, content comparison is skipped and unaccounted commits are listed and kept without failing the cleanup run. Content checks disable merge renormalization so they cannot invoke configured filters.

For a finished member or child team whose work is pushed or reported, a lead may clear reviewed old history when deletion refuses only commits “on no remote and not accounted for by content”; never use `--force`. First require empty `git -C <worktree> status --short` and a remote branch listed by `git -C <worktree> branch -r --contains HEAD`. Check every refused commit against the member's report as an earlier version of pushed work or a deliberately dropped commit; push or report any real unreported work and stop. Record the full hashes and subjects in the cleanup report using `git -C <worktree> show -s --format='%H %s' <refused-hashes>`. Run `git -C <worktree> checkout --detach HEAD`, then `git -C <worktree> reflog expire --expire=now HEAD`: detaching at the same commit avoids branch-reflog fallback while leaving shared branch history intact. Never use `--all`, which expires other worktrees' reflogs too. List private refs with `git -C <worktree> for-each-ref --format='%(refname) %(objectname)' refs/worktree/` and delete each reviewed ref with `git -C <worktree> update-ref -d <ref> <objectname>`. Retry plain `delete` (or run `brg cleanup <team>` for an already-deleted member's leftover worktree); every other removal check still applies.
