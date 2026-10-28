# Acknowledged agent indicators

The fixtures cover four sessions: `pending` has an unacknowledged waiting
agent, `seen` has an acknowledged failed agent, `mixed` has one unacknowledged
and two acknowledged successes, and `gone` has an exited agent. Set their
records directly: this test checks how the picker displays them, while
`visit-attention` checks how switching acknowledges an update.

The JSON query checks that `mixed` counts its one unacknowledged and two
acknowledged successes separately, with one window needing attention.

    :b jj tmux cat
    :t rename-session -t 0 runner
    :t new-session -d -s pending cat
    :t set-option -p -t pending:0.0 @smth.agent.state 'waiting 7'
    :t new-session -d -s seen cat
    :t set-option -p -t seen:0.0 @smth.agent.state 'failed 8 .'
    :t new-session -d -s mixed cat
    :t set-option -p -t mixed:0.0 @smth.agent.state 'succeeded 5'
    :t split-window -d -t mixed:0 cat
    :t set-option -p -t mixed:0.1 @smth.agent.state 'succeeded 6 .'
    :t split-window -d -t mixed:0.1 cat
    :t set-option -p -t mixed:0.2 @smth.agent.state 'succeeded 7 .'
    :t new-session -d -s gone cat
    :t set-option -p -t gone:0.0 @smth.agent.state 'exit 9'

    :$ smth --no-base --json --query mixed

Launch the picker and hide the preview. Only the `pending` and `mixed` sessions
have attention pips. The acknowledged failure in `seen` and the two acknowledged
successes in `mixed` use dimmed default text colour, both in their rows and in
the header. The unacknowledged success stays bright green. The `gone` session
has no agent indicator.

    :t new-session -d -s ui 'smth --order=+name; cat'
    :t resize-window -t ui:0 -x 100 -y 12
    :p ui:0.0
    :settle -d 2s
    :k C-p
    :snap --color

Filter to the `seen` session so its row is selected. The failure glyph stays
dim and uses the default text colour, with no attention pip. The header still
includes the bright and dimmed success counts from `mixed`, even though that
session is filtered out of the list.

    :t respawn-pane -k -t ui:0.0 'smth --query seen --order=+name; cat'
    :settle -d 2s
    :k C-p
    :snap --color

Publish `failed` again to pane `seen:0.0`. Its record changes from `failed 8 .`
to `failed 9`, removing the acknowledgement. Restart the picker to load that
update: the failure indicators in the selected row and header become bright,
and the `seen` session has an attention pip again.

    :v UI_PANE=$TMUX_PANE
    :e TMUX_PANE=seen:0.0
    :$ smth agent failed
    :e TMUX_PANE=$UI_PANE
    :t show-options -pqv -t seen:0.0 @smth.agent.state

    :t respawn-pane -k -t ui:0.0 'smth --query seen --order=+name; cat'
    :settle -d 2s
    :k C-p
    :snap --color

---
vim: set ft=markdown:
