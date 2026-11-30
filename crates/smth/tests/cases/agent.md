# Agent lifecycle state

The agent subcommand should publish each supported lifecycle state to the
invoking tmux pane's `@smth.agent.state` user option. Exit, idle, and running
start with an explicit zero sequence; attention publications then allocate
sequences 1, 2, and 3.

    :$ smth agent exit
    :t show-options -pqv @smth.agent.state

    :$ smth agent idle
    :t show-options -pqv @smth.agent.state

    :$ smth agent running
    :t show-options -pqv @smth.agent.state

    :$ smth agent waiting
    :t show-options -pqv @smth.agent.state

    :$ smth agent succeeded --title "release ready" --summary "ready now"
    :t show-options -pqv @smth.agent.state

    :$ smth agent failed --title -still-titled --summary -still-safe
    :t show-options -pqv @smth.agent.state

The command should target `$TMUX_PANE`, even when it identifies a pane other
than tmux's active pane. Save the runner's default locally, override the child
environment for this command, then restore it for later commands. The new pane
starts at `waiting 1`, while the original remains `failed 3`.

    :t split-window -d -t 0:0
    :v DEFAULT_PANE=$TMUX_PANE
    :e TMUX_PANE=0:0.1
    :$ smth agent waiting
    :e TMUX_PANE=$DEFAULT_PANE
    :t show-options -pqv -t 0:0.1 @smth.agent.state

    :t show-options -pqv -t 0:0.0 @smth.agent.state

Exiting agent tracking should retain the sequence in an `exit 3` tombstone,
which discovery treats as untracked.

    :$ smth agent exit
    :t show-options -pqv @smth.agent.state

Unsupported actions should be rejected before tmux metadata is changed.
Running and exit retain sequence 3; the rejected start action leaves running alone.

    :$ smth agent running
    :$ smth agent start

    :t show-options -pqv @smth.agent.state

    :$ smth agent exit
    :t show-options -pqv @smth.agent.state

---
vim: set ft=markdown:
