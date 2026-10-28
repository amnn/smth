# Atomic attention publication and acknowledgement

A wrapper around tmux changes the agent's state after smth reads it but before
smth switches panes. The wrapper publishes `running`, `exit`, then `waiting`.
The new waiting state must have a different sequence number, so the pending
acknowledgement cannot clear its attention. The wrapper fixes the order of these
operations without relying on sleeps.

    :b jj tmux cat sh chmod
    :t rename-session -t 0 runner
    :t new-session -d -s work cat
    :v RUNNER=$TMUX_PANE
    :e TMUX_PANE=work:0.0
    :$ smth agent waiting
    :e TMUX_PANE=$RUNNER
    :w wrappers/tmux

```sh
#!/bin/sh
if test "$1" = switch-client; then
    read -r mode < "$HOME/race-mode"
    case "$mode" in
        publish)
            TMUX_PANE=work:0.0 smth agent running
            TMUX_PANE=work:0.0 smth agent exit
            TMUX_PANE=work:0.0 smth agent waiting
            ;;
        fail)
            shift 3
            set -- switch-client -t '=missing:' "$@"
            ;;
    esac
fi
exec "$HOME/../bin/tmux" "$@"
```

    :$ chmod +x wrappers/tmux
    :w race-mode

```text
publish
```

Before switching, the client must be in `runner:0.0` and the work pane's agent
record must be `waiting 1`, from the first publication above.

    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t show-options -pqv -t work:0.0 @smth.agent.state

Smth reads `waiting 1`, but the wrapper publishes `running 1`, `exit 1`, then
`waiting 2` before the switch. The client must move to `work:0.0`, while the
record stays `waiting 2`: the acknowledgement of `waiting 1` must not clear the
new update's attention.

    :t respawn-pane -k -t runner:0.0 'PATH="$$HOME/wrappers:$$PATH" smth --no-base --switch work; tmux wait-for -S entered; cat'
    :t wait-for entered
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t show-options -pqv -t work:0.0 @smth.agent.state

Return to `runner:0.0` and check the client's location before switching again.
This invocation omits the `PATH` override, so it uses the real tmux binary rather
than the wrapper. Smth reads `waiting 2`, and no intervening publication changes
it. The client must move to `work:0.0` and the record must become `waiting 2 .`.

    :t switch-client -t runner
    :p runner:0.0
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t respawn-pane -k -t runner:0.0 'smth --no-base --switch work; tmux wait-for -S entered; cat'
    :t wait-for entered
    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t show-options -pqv -t work:0.0 @smth.agent.state

Publish sequence 3, then inject a failing switch. The remaining acknowledgement
command must not run: the runner remains active and the record stays `waiting 3`.
The root CLI reports failure as status 1.

    :t switch-client -t runner
    :p runner:0.0
    :e TMUX_PANE=work:0.0
    :$ smth agent waiting
    :e TMUX_PANE=$RUNNER
    :w race-mode

```text
fail
```

    :t respawn-pane -k -t runner:0.0 'PATH="$$HOME/wrappers:$$PATH" smth --no-base --switch work >out 2>err; echo $? >status; tmux wait-for -S entered; cat'
    :t wait-for entered
    :$ cat status

    :t display-message -p '#{client_session}:#{window_index}.#{pane_index}'

    :t show-options -pqv -t work:0.0 @smth.agent.state

Eight simultaneous publishers each send four identical attention updates. All
32 increments must survive, producing `waiting 35` from sequence 3. The child
commands all target the same pane through the overridden environment.

    :e TMUX_PANE=work:0.0
    :$ sh -c 'for worker in 1 2 3 4 5 6 7 8; do (for update in 1 2 3 4; do smth agent waiting || exit; done) & done; wait'
    :t show-options -pqv -t work:0.0 @smth.agent.state

At the largest supported sequence, a fresh signal must fail without changing
metadata, rather than silently reusing an identity through numeric rounding.
Running and exit still succeed and retain that counter; discovery hides exit.

    :t set-option -p -t work:0.0 @smth.agent.state 'waiting 9007199254740991'
    :$ smth agent waiting

    :t show-options -pqv -t work:0.0 @smth.agent.state

    :$ smth agent running
    :t show-options -pqv -t work:0.0 @smth.agent.state

    :$ smth agent exit
    :t show-options -pqv -t work:0.0 @smth.agent.state

    :e TMUX_PANE=$RUNNER
    :$ smth --no-base --json --query work

---
vim: set ft=markdown:
