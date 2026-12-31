# 0042. Checks of commands: the caller says what it found, and the screen stays meanwhile

- Status: Accepted
- Date: 2026-12-30
- Amends: [0027](0027-checks-and-evidence.md) (who reports a result), [0033](0033-commands-without-an-agent.md) (what a command's verdict is), [0036](0036-a-directory-for-a-series-of-jobs.md)
  (what stays between two jobs of a series), [0039](0039-what-was-not-tried.md) (who says what was not tried)

## Context

Whoever dispatches is often an agent itself, and works on the other machine step by step with `qarig run`. Of 51 jobs of a week of real use 50 were such
commands. That is often right: when the steps are known and print little, a second agent only costs more. Two things were missing.

- **What it found went nowhere.** The report has checks only from agents. A command is `passed` when it exits with 0, which says that a script ran and nothing about
  what somebody wanted to know.
- **The machine was gone in between.** A command holds the screen while it runs. While its caller looks at the screenshot and decides on the next click,
  the job of somebody else may start and close the window. The way around was a job that only waits, which the instructions forbid for good reason.

## Decision

**Checks**

- `qarig run --check "A1=..."` asks for checks like a dispatch. The node is not told: there is no agent there to report, and nodes of any version will do.
- **The exit code decides nothing.** Until its caller has said what it found, each check counts as not tested and the job is `blocked`. `qarig run` still ends with the
  exit code of the command, since scripts rely on it.
- `qarig review JOB CHECK RESULT --reason ... --untested ... --evidence FILE` says it. It is stored like the report of an agent, so that the board, the report, its
  export and how long evidence is kept are the same. The latest one counts.
- **The rules are those for agents.** `passed` needs `untested`, empty when nothing was left out. Evidence is a file the command sent back, or another command of the same series; one that
  is not there is refused.
- Changing the result of an agent stays what it was: a review next to the agent's own result, without evidence.

**Holding a device**

- `qarig run --resource screen --hold` keeps the device for the series: the commands that go on from this one pass, everybody else waits and sees which job holds it and until when.
- **It ends by itself**, 15 minutes after the last job of the series ended, or with `qarig release`. While one runs the time stands still. **A job of the series that only waits in the queue
  does not keep it**: it may wait hours for something else.
- What goes on (`--in`) takes the devices and the hold over without naming them. A command that forgot `--resource screen` would otherwise click on a screen
  that is somebody else's by then. When the time was up it waits in line again.
- It is a row at the hub, not a job without a process: a node would report such a job as lost.
- A hold keeps no place among the jobs of a node, only devices.

**Command or agent**: steps known and short output, run commands; look and decide at every step or much output, dispatch an agent. That is one line in the skill.

## Consequences

- Hub schema 15 (`jobs.hold`, `holds`). The node protocol stays as it is.
- `JobView.verdict` of a command with checks is what its caller said; `untrusted.verdictSummary` has the exit code.
- Who says that a check passed is the one who wants it to pass. The evidence and what was not tried are there for whoever reads the report; nothing checks them.
- A device can stand idle for 15 minutes when a caller forgets to let go of it. The output of the command says how.

## Alternatives considered

- *Exit code 0 means that all checks passed*: that is the mistake [0039](0039-what-was-not-tried.md) was about.
- *Storing it as a changed result*: there is nothing to change, and reviews have neither evidence nor what was not tried.
- *Holding the device as long as anything of the series is queued*: a job waiting for quota would keep the phone for hours.
