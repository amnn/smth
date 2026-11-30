# Visit attention on session entry

The `work` session has two panes: A (`work:0.0`) and B (`work:0.1`). Each runs
`cat` to keep it open. Setting `TMUX_PANE` to pane A's address lets us run
`smth agent waiting` on its behalf.

The checks below show that the client is still in `runner:0.0` and pane A's first
update is `waiting 1`. Because the agent in pane A needs attention, `work` sorts
ahead of `runner` despite coming after it alphabetically.

    :b jj tmux cat
    :t rename-session -t 0 runner
    :t new-session -d -s work cat
    :t split-window -d -t work:0 cat
    :v RUNNER=$TMUX_PANE
    :e TMUX_PANE=work:0.0
    :$ smth agent waiting
    :e TMUX_PANE=$RUNNER
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t show-options -pqv -t work:0.0 @smth.agent.state

    :$ smth --no-base --filter --order '-attn +name'

Switch to work through smth. The client must move to pane A (`work:0.0`), and
its agent record must become `waiting 1 .`. Each `wait-for` below waits for the
smth command to finish; the location and metadata queries check its effect.

    :t respawn-pane -k -t runner:0.0 'smth --no-base --switch work; tmux wait-for -S entered; cat'
    :t wait-for entered
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t show-options -pqv -t work:0.0 @smth.agent.state

Select pane B directly in tmux and check that the client is in `work:0.1`. Leave
for runner, then return through smth. The agent in pane A is still waiting, but
its update has already been acknowledged. No agent needs attention, so returning
through smth should leave pane B selected.

    :t select-pane -t work:0.1
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t switch-client -t runner
    :p runner:0.0
    :t respawn-pane -k -t runner:0.0 'smth --no-base --switch work; tmux wait-for -S entered; cat'
    :t wait-for entered
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

Publishing `waiting` again changes pane A's record from `waiting 1 .` to
`waiting 2`, without an intervening `running` update. The next switch must
select pane A rather than pane B and write `waiting 2 .`. JSON must still count
one waiting agent, now acknowledged, and omit the attention field.

    :e TMUX_PANE=work:0.0
    :$ smth agent waiting
    :e TMUX_PANE=$RUNNER
    :t show-options -pqv -t work:0.0 @smth.agent.state

    :t switch-client -t runner
    :p runner:0.0
    :t respawn-pane -k -t runner:0.0 'smth --no-base --switch work; tmux wait-for -S entered; cat'
    :t wait-for entered
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t show-options -pqv -t work:0.0 @smth.agent.state

    :$ smth --no-base --json --query work

With no agent needing attention, sorting falls back to runner before work.
After returning to runner, `--next -` has no destination and must leave the
client in `runner:0.0`.

    :$ smth --no-base --filter --order '-attn +name'

    :t switch-client -t runner
    :p runner:0.0
    :t respawn-pane -k -t runner:0.0 'smth --no-base --next -; tmux wait-for -S entered; cat'
    :t wait-for entered
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

Add panes in windows 2 and 10, then give all four panes updates needing attention.
Pane A advances from sequence 2 to `succeeded 3`; pane B and the pane in window
10 receive their first updates, `failed 1` and `waiting 1`. Window 2 uses a
legacy bare `waiting` record. The listing below captures all four starting
records, without acknowledgement dots.

    :t new-window -d -t work:2 cat
    :t new-window -d -t work:10 cat
    :e TMUX_PANE=work:0.0
    :$ smth agent succeeded
    :e TMUX_PANE=work:0.1
    :$ smth agent failed
    :e TMUX_PANE=work:10.0
    :$ smth agent waiting
    :e TMUX_PANE=$RUNNER
    :t set-option -p -t work:2.0 @smth.agent.state waiting
    :t list-panes -s -t work -F '#{window_index}.#{pane_index}: #{@smth.agent.state}'

The first switch selects pane A (`work:0.0`) by window/pane index. Its record
becomes `succeeded 3 .`; the other three records must remain unchanged.

    :t respawn-pane -k -t runner:0.0 'smth --no-base --switch work; tmux wait-for -S entered; cat'
    :t wait-for entered
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t list-panes -s -t work -F '#{window_index}.#{pane_index}: #{@smth.agent.state}'

Leave and return three more times. Each switch acknowledges one update, so the
next switch skips that pane: first pane B (`work:0.1`), then `work:2.0`, then
`work:10.0`. This checks pane ordering within window 0 and numeric window
ordering: 2 before 10, not the reverse order a string comparison would produce.
The final listing must show all four records acknowledged, including the legacy
record normalized to `waiting 0 .`.

    :t switch-client -t runner
    :p runner:0.0
    :t respawn-pane -k -t runner:0.0 'smth --no-base --switch work; tmux wait-for -S entered; cat'
    :t wait-for entered
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t switch-client -t runner
    :p runner:0.0
    :t respawn-pane -k -t runner:0.0 'smth --no-base --switch work; tmux wait-for -S entered; cat'
    :t wait-for entered
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t switch-client -t runner
    :p runner:0.0
    :t respawn-pane -k -t runner:0.0 'smth --no-base --switch work; tmux wait-for -S entered; cat'
    :t wait-for entered
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t list-panes -s -t work -F '#{window_index}.#{pane_index}: #{@smth.agent.state}'

    :t switch-client -t runner
    :p runner:0.0

---
vim: set ft=markdown:
