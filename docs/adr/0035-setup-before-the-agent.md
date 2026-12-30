# 0035. A setup before the agent: a job can wait for another one

- Status: Accepted, amended by [0040](0040-repairing-the-environment.md) (what happens when a step fails)
- Date: 2026-12-27
- Amends: [0028](0028-questions-messages-and-continuing.md) (what continuing does), [0033](0033-commands-without-an-agent.md) (a command
  can be several steps, and an agent can go on from it)

## Context

Installing dependencies and building often takes longer than the test. Left to the agent, it looks at the output again and again while
nothing depends on it, and holds the screen meanwhile. `qarig run` followed by a dispatch in the same directory avoids that, but whoever
dispatches has to come back in between with its whole conversation, decide by itself that a failed build ends it, and
gets neither files nor another version into that directory. After a fix the old build is still there and nothing says so.

## Decision

- **A dispatch can carry steps** (`setup`): a name, a program with its arguments, a directory. The node runs them one after the other in the
  job's directory, without an agent, until one fails.
- **They are a job of their own**, of the runtime `command`, created in the same transaction. The job itself stays `queued` and names it
  (`jobs.setup_job`, `JobView.setup`). There is no new state or outcome: older clients and boards would not read them.
- **The job starts when every step ended with exit code 0**, on the same node, in the directory as the steps left it. Its agent is told
  which steps ran. Otherwise it ends without starting: a failed step makes it `completed` and `blocked`, with the step, the exit code and the
  end of the output; a setup that was stopped stops it; anything else is `infra_error`. Its checks count as not tested and cannot be
  changed to passed.
- **The setup holds no device and takes no agent's place**, but only a node that can run the job runs it: logged in, with quota, with
  the phone connected. What is merely in use is waited for afterwards. A locked screen is said while the steps run, not after them.
- **Another version means all steps again.** `continue` with `ref` or `local` checks it out and runs every step: what they built is out of
  date, and git does not see it, since build output is ignored. With the same version it goes on at the first step that has not passed
  or is another one than before.
- **What the steps made is only good while nobody else sets the directory up.** Right before a job or a setup starts, the hub looks at what
  ran there since. In a worktree, where another job may have checked out another version, it asks for the version; in a directory of the
  machine's owner the steps run again. A command somebody ran there does not stop a job, but makes a failed setup start from its first step.
- **Which step it is at comes before the step** (a `plan` step), so after a crash it is known where it stopped. Nothing runs again by itself.
- **A setup has a time limit**, two hours unless said otherwise: a command that prints nothing does not count as quiet. It is separate from the job's.
- **Whoever dispatches decides** whether steps go first. The tool descriptions say when they should not.

## Consequences

- Protocol 1.9 (`node_info.setup`, `start_job.setup`), hub schema 9. Older nodes get no job with a setup.
- The steps run without a sandbox, as commands do, and the same setting allows them (`[policy] allow_commands`). This is so for agents with
  few permissions too: whoever may dispatch could run the same with `qarig run`.
- Every step is a process of its own. A server it starts, or a variable it sets, is gone in the next one.
- A job with a setup counts twice towards the limits of unfinished jobs.
- A job stays on the machine its setup ran on, also when another one is free first. Machines whose devices are free are taken first.
- If the job waits longer than the node keeps worktrees, its directory may be gone; it then ends with that reason.

## Alternatives considered

- *Steps as part of preparing an attempt*: the screen would be reserved for all that time, and a failed build would count as a rejection, which
  removes the worktree and offers the job to another node.
- *A store of named, versioned setups*: every job keeps its steps already, and `of` uses them again.
- *Deciding by rules or by how long it took before*: commands differ too much, and old times say little about the next version.
- *Refusing them for agents with few permissions*: it protects nothing that `qarig run` does not open.
