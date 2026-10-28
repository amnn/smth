# Agent integration

Agent harnesses can publish pane-scoped lifecycle state to `smth`. The picker
shows that state on live sessions, calls attention to settled or blocked agents,
and switches directly to a pane with outstanding attention.

## Publishing lifecycle state

Publish transitions from the tmux pane where the harness is running:

```sh
smth agent idle
smth agent running
smth agent waiting
smth agent succeeded \
  --title "Implement notifications" \
  --summary "Implemented the requested change"
smth agent failed
smth agent exit
```

Harnesses can publish `idle`, `running`, `waiting`, `succeeded`, or `failed`.
These states represent a ready harness, an active run, a run waiting for user
input, and the two terminal outcomes of a settled run. `exit` stops tracking the
agent, retaining an invisible `exit` record so its signal sequence is not reused.

`--title TEXT` and `--summary TEXT` supply one-shot notification text for that
transition. Neither value is persisted in tmux metadata. Every `idle`, `running`,
or `exit` update also invokes the configured notification clear command, including
repeated updates. Clearing runs after publishing the state (including the `exit`
tombstone), and failures never make a successful metadata update fail. See
[Notifications][note] to configure delivery and clearing.

`smth agent` writes the state to the `@smth.agent.state` user option on the
invoking pane, selected through `$TMUX_PANE`. The value uses the format `state
[sequence [ . ]]`: absent sequence means 0, and a trailing `.` means the
signal was acknowledged by smth. For example, `waiting 7` is outstanding and
`waiting 7 .` is acknowledged. Writers always include the sequence, including
zero (`idle 0`, `running 0`, `exit 0`); legacy bare names remain
readable. Each attention publication advances the sequence, including repeated
identical states; other states retain it (`running 7`, `idle 7`, `exit
7`). Inspect it with:

```sh
tmux show-options -pqv -t "$TMUX_PANE" @smth.agent.state
```

[note]: notifications.md

## Picker indicators and attention

The session list summarizes agent state at the right edge of every live session
row. Its header aggregates the same summary across all live sessions,
regardless of the active filter.

| State     | Indicator | Needs attention |
| --------- | --------- | --------------- |
| Waiting   | `⏸`      | Yes             |
| Failed    | `×`       | Yes             |
| Succeeded | `✔`      | Yes             |
| Running   | `▶`      | No              |
| Idle      | `○`       | No              |

An indicator appears by itself for one agent, or with a count for multiple
agents in that state. Acknowledged indicators and counts are dimmed, while
pending groups remain bright; dim middle dots separate groups. When a state has
both pending and acknowledged agents, it appears in two separately styled
groups. A session may contain multiple tracked harnesses as long as each runs
in its own pane.

![Agent panes transitioning through lifecycle states][demo]

Panes containing unacknowledged waiting, failed, and succeeded agents are
marked as needing attention. When `smth` switches to a session containing a
pane that needs attention, it will select that pane and its window during the
switch, acknowledging it in the process. If there are multiple panes needing
attention, `smth` selects the first one in numeric window/pane order.

Acknowledged agents no longer contribute to a session's attention state, and
focus will not switch to their pane when switching to their session. Manually
switching to a session or a pane in it that needs attention will not
acknowledge that signal.

[demo]: assets/agent-attention.gif

## Pi extension

This repository is also a [Pi package][pkg].
After installing the `smth` binary, install its Pi lifecycle extension directly
from this repository:

```sh
pi install git:github.com/amnn/smth
```

The Pi package is isolated under `extensions/pi-smth` and includes both the
lifecycle extension and an on-demand `smth` session-control skill. For local
development, load that workspace package without installing it:

```sh
pi -e ./extensions/pi-smth
```

The extension activates when Pi is running inside tmux. It publishes `idle`
when the Pi session starts, `running` when an agent run starts, `succeeded` or
`failed` once the run fully settles after automatic retries, compaction, and
queued follow-ups, and `exit` during session shutdown. Settled updates include
a bounded summary of the final assistant text.

Notification titles use the current Pi session name as `pi · TITLE`, or just
`pi` when the session is unnamed. Session naming is left to Pi or dedicated
session-naming extensions.

Pi does not expose a generic lifecycle event for arbitrary prompts that block
on user input, so the extension does not infer `waiting` state.

The bundled skill activates when Pi is asked to inspect, create, switch, close,
delete, flag, or unflag `smth` sessions. It starts with `smth --json`, carries
the returned `base` and `session` identity into a strict lifecycle command, and
avoids direct tmux or jj workspace mutations. It distinguishes close from
delete and requires confirmation before deletion unless the user already made
an explicit deletion request. See [Scripting][script] for the complete CLI
contract.

[pkg]: https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/packages.md
[script]: scripting.md

### Development

Validate the extension package from the repository root with:

```sh
pnpm install
pnpm check
```

The full check verifies formatting, type-checks the package, runs its tests,
smoke-tests extension loading without a model request, and audits dependencies.
