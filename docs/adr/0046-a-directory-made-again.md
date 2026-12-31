# 0046. A directory made again: going on after what a job left is gone

- Status: Accepted
- Date: 2026-12-31
- Amends: [0036](0036-a-directory-for-a-series-of-jobs.md) and [0037](0037-removing-what-jobs-left.md) (going on from a series that was removed), [0045](0045-room-for-a-directory.md) (who needs room)

## Context

What jobs leave goes a week after the last of them ([0037](0037-removing-what-jobs-left.md)). A review can take longer than that, and then `continue` ended with "the worktree was
removed: dispatch a new job". The new job had none of what the agent had learnt, and whoever dispatched it had to put the task, the checks, the setup and the files together again.

Hardly any of that was lost. The agent's session lies with the agent's program, not in the directories qarig removes; the node only read the session's id from one of them, although its
database has it too. The commit, the steps and the files are recorded on the hub. A worktree is removed only when git knows everything in it, and code with a
repository of its own once its changes were kept.

What must not happen is that an agent goes on as if everything were there, or that a check passes on less than what was tested before.

## Decision

- **Going on from an agent's job makes its directory again**, on the same node and under the same path: what the agent remembers is right again, and Claude Code finds a session only by the directory it ran in.
- **The hub decides it**, when the job is continued, from the directories the node lists (`storage.directories`, [0045](0045-room-for-a-directory.md)). Only the hub can put the steps in front that have to run again.
  What is not known for certain counts as there: the node is away, the list was cut, the job ended within the hour. The node then looks for itself. If nothing is there it refuses the job, and continuing once more makes it again.
- **At the version that was tested**: the commit the job had, or the code that was sent along while the hub still has it. `ref` and `local` say another one, as always.
- **Refused, with what to do, when something git knew would be missing**: the code sent along is not kept any more, or a job had changed it. `qarig changes` still has those changes.
- **Every step of the setup runs again**, from the first, and the files that came along with the jobs so far go along again. Names of files the hub no longer keeps are told to the agent; when the
  steps use such places the job is refused.
- **The agent is told** that the directory was made again and that whatever git does not track is gone. The dispatcher is told what it was made with (`DispatchResponse.madeAgain`).
- **It needs room like a new directory** and claims it from its own first job on, not from the earlier ones of the series: two that wait would otherwise keep each other out for good.
- **What lies beside the code** (files that came along, `{out}`) can go although the worktree stays, when changes keep it. An agent then gets an empty place and is told. Before, it was refused.
- **A command that goes on by itself (`run --in`) is refused as before.** It takes what the last one left for granted, and nobody would read a notice.

## Consequences

- Protocol 1.16 (`node_info.makesAgain`, `continues.again`), hub schema 17. The node's schema stays. With an older node the hub refuses at once.
- An agent's own notes, screenshots and packages are not there again. What it showed as evidence is on the hub.
- If the agent's program has removed the session itself, the job ends with that program's error; `newSession` goes on without it.
- The commit is the one at the start of the job. If its agent checked out another one, the directory is made with the first.

## Alternatives considered

- *Keeping directories longer*: at 7 GB each a week is what the disks hold.
- *The node makes it again by itself when it finds nothing*: the job would start without what its setup had installed, and look as if the code were broken.
- *Asking the dispatcher first*: the answer is always yes, and `madeAgain` says it. Where it could be no, it is refused.
- *Applying the changes that were kept*: whether they are still wanted after a week, on that commit, is for the one who has the code.
