# 0044. What a command opens stays open as long as the screen is kept

- Status: Accepted
- Date: 2026-12-31
- Amends: [0015](0015-execution-semantics.md) (nothing of an attempt outlives it), [0042](0042-checks-of-commands.md) (what `--hold` keeps),
  [0043](0043-sharing-a-machine.md) (when a machine is free for a job of its own)

## Context

`--hold` keeps the screen between two commands, so that the caller can look at the screenshot and decide on the next click. The first try on a real screen
showed that it kept an empty screen: the node ends everything a command started when the command ends, and the window went with it. The next command found
nothing to click on. Everything had to go into one command again, which is what `--hold` was made to avoid.

## Decision

- **While a series of commands holds a device, the node keeps open what they leave running.** Without a hold nothing changes: a job leaves nothing behind.
- It is over when the hold is: with `qarig release`, or 15 minutes after the last command of the series ended. The hub tells the node (`let_go`), before it gives the
  device to anybody else.
- **The node does not depend on hearing that.** It ends the programs by itself when the time is up, before a job of another series takes one of the devices, before other
  code comes into their directory, and when the node program stops. One that was killed ends them at its next start (on Windows they end with it).
- A command that was stopped or timed out leaves nothing: whoever stops it wants it gone. Setup steps and agents leave nothing either.
- The job ends as always, with its devices given back; the hold alone says who may use them. The node goes on reading what the programs print, or they would fail at their next line of output.
- **A job that wants the machine to itself waits for a hold**, whatever device it is: what stays open would be part of the measurement. The machine is not kept for it meanwhile, or the
  commands that go on could not start and the hold would run out while its caller works.

## Consequences

- Node protocol 1.14 (`start_job.keep`, `let_go`), node schema 9 (`launches.kept_running`). An older node ends the programs with the command as before.
- A program that is open keeps its files open: on Windows the next command cannot replace them. It has to close the program first, or the caller lets go.
- A caller that forgets to let go leaves a window open for 15 minutes on a machine nobody else gets the screen of.
- Upgrading a node closes what is kept open. It waits for jobs, not for holds.

## Alternatives considered

- *Telling callers to start the program outside of the job* (a scheduled task, WMI): nobody would end it, and the node would not know of it.
- *One long job that takes its steps one by one*: a second way to give commands, with an end of its own to get wrong.
- *Keeping every program a command leaves*: a forgotten server would stay on the machine for good.
