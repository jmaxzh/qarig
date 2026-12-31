# 0043. Sharing a machine: a session ends only its own jobs, and a job can have a machine to itself

- Status: Accepted
- Date: 2026-12-31
- Amends: [0033](0033-commands-without-an-agent.md) (what a command can ask for), [0038](0038-what-an-agent-is-told.md) (what an agent is told)

## Context

Once the sessions of one user all worked through qarig, they still got in each other's way, in two places where qarig knew enough to prevent it:

- **A session stopped another one's job.** It took the first running job of the list for its own, which was still queued. The hub had recorded
  who dispatched the job and who asked to stop it, and did not compare them. The rule "do not stop other people's jobs" was in the text the agents
  read. The list did not say whose a job is.
- **Builds ran next to measurements.** A measurement held the screen, and jobs that need no screen started on the same machine: four times in one
  evening. In one run the other processes used about nine times the usual CPU time, and the numbers went into the result unnoticed. The
  script waited for an idle machine before each run, which says nothing about the minutes after. A job had no way to say that it
  needs the machine to itself.

## Decision

**A session ends only its own jobs**

- `stop` and `cancel` answer `conflict` when both sessions are known and differ. Nothing changes. The message has the title, the session and the way to do it
  all the same: `--other-session`, `other_session`.
- The hub checks, so the CLI and the MCP server behave alike. Who has no session is not asked: the board, a person at a terminal.
- A job that has ended or is stopping answers as before: there is nothing to protect.
- `JobView.dispatchedBy` says whose a job is, and `qarig status` marks one's own at the end of the line, where no column moves.

**A job can have a machine to itself**

- `requires.alone`, `--alone`: it starts when no other job runs on the node, and none starts there while it runs, whatever it is.
- **The node is kept for it from the moment it waits for nothing else.** Otherwise small jobs would keep getting in before it. Not earlier: with a locked screen or
  without quota the machine would stand empty for nobody. Jobs dispatched before it still go first, and only one node is kept.
- It holds no device while it waits.
- Its setup shares the machine, as does an agent that repairs the setup: only the job itself measures. The setups of others wait.
- It is one more requirement in what the hub stores already and is derived from the attempts that run, so there is no migration, nodes of every version do, and it
  holds after a restart of the hub.

## Consequences

- **Others wait longer.** A job of minutes can wait for a measurement of an hour. Agents are told to split a long series into several jobs.
- **It covers what qarig starts.** A virus scan, the machine's owner and work over SSH are not seen: a measurement still has to record what else ran.
- Agents working for one session have the same identity and can end each other's jobs. A session that takes over the work of another one
  has to say so once per job.
- An older hub refuses `alone` and `otherSession` (`invalid_request`); neither is sent unless it is asked for.

## Alternatives considered

- *Only marking one's own jobs in the list*: the job was stopped by a command that never looked at the line.
- *A resource `machine` in each node's configuration*: every other job would have to ask for it too.
- *Draining the node for the time of a measurement*: it holds for everybody, does not wait for what runs, and a session that dies leaves the machine closed.
- *Only reporting which jobs ran at the same time*: cheap, but the time is spent by then.
