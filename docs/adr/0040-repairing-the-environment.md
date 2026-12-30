# 0040. Repairing the environment: a failed setup step is looked into before anybody is asked

- Status: Accepted
- Date: 2026-12-30
- Amends: [0035](0035-setup-before-the-agent.md) (what happens when a step fails)

## Context

Steps before the agent save the model's waiting, but a failed one ended the job. Most of what fails there is the machine: a missing tool, a
wrong version, a lock, a full cache. An agent that installs by itself gets past such things; with a setup the dispatcher had to come back with its whole
conversation, find out what was wrong on a machine it does not see, and dispatch again. The fixed part had made the run more fragile than leaving it to the model.

## Decision

- **When a step fails, an agent looks into it.** It is a job of its own with the definition of the agent that waits, on the same node and in the same
  directory. It gets the step, the end of its output and what comes after, and is told to leave the code under test as it is.
- **It holds none of the job's devices**, so others can have the screen meanwhile, and it is not a part of the testing agent's session, which starts with a clean
  context and reads what was repaired as a quote.
- **Exit codes decide whether it helped, not the agent.** The steps go on from the one that failed, in a new setup. Only "the code is at fault" and
  "cannot be repaired" are taken at its word: they end the job as `blocked`, with what it found.
- **The same step is repaired at most twice, one job's setup at most six times.** Different steps can each need something; the same one failing a third time will not get better.
- **Only after an exit code or a timeout.** After a stop, a lost machine or a rejection nobody knows what still runs there.
- **Only agents with `full-access`** do it, by default; others could change little. Whoever dispatches can switch it off (`repair: false`, `--no-setup-repair`).
- **The job stays `queued` all along** and names its latest setup and the repairs. There is no new state, and nodes need not know of any of it.

## Consequences

- Hub schema 13 (`jobs.setup_repair`, `jobs.repair_of`); no change of the protocol.
- A failed step can now cost quota and minutes. A repair costs less than a dispatcher that comes back, and it stops early when the code does not compile.
- The agent works outside a sandbox, as the steps and the agent they are for do. Changes to files git tracks show in the report as before (`changedFiles`).
- Steps that had passed are not run again after a repair. An agent that removed what they made leaves a gap the next step usually trips over.
- A repair can hide that a machine is set up badly. What was done is in the report of the job, for whoever wants to fix it for good.

## Alternatives considered

- *Starting the testing agent with the error*: it would hold the screen while it installs, and carry the output of the installation through the whole test.
- *Asking the dispatcher*: it does not see the machine, and each round costs its whole conversation.
- *Trying the step again without a model*: helps against a broken download only, and hides the rest.
- *A new state for the job*: older clients and boards would not read it.
