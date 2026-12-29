# 0036. A directory for a series of jobs, files in and out of it, and evidence for a year

- Status: Accepted
- Date: 2026-12-28
- Amends: [0014](0014-security-boundary.md) (where an agent with few permissions may write), [0027](0027-checks-and-evidence.md) (where evidence may
  lie, how long it is kept), [0029](0029-local-code-and-files.md) (where files go), [0033](0033-commands-without-an-agent.md) (what a command can
  get, send back and go on from)

## Context

A job makes more than changes to a worktree: packages, unpacked programs, scripts, logs. Only jobs with a worktree of their own had a place for
such files, and most jobs run elsewhere. The others went wherever the agent chose, belonged to nobody and were never removed.

`qarig run` could neither bring a script along nor bring a result back, and each command started afresh. Whoever measures or tests in rounds
moves a file for about every second command, and so went back to `ssh` and `scp`, where qarig sees nothing.

## Decision

- **A series is a job and those that go on from it**, its setup included. It has one directory on its node,
  `<worktree_root>/j-<first job>-<lease epoch>/`, wherever its jobs run: `files/` with what came along, and `out/<job>/` for what each makes.
  - Not in the worktree: a repository inside would keep the worktree for good, and a build that removes untracked files would take what came along.
  - One `out` per job. With a shared one, a round that broke off would bring back the results of the round before.
  - The lease epoch is in the name because a hub restored from a backup gives job numbers out twice.
  - Recorded in `node.db` before it exists. A directory in the way that is not recorded is refused and never touched.
- **A command's temporary files** go to `qarig-<node>-<lease epoch>` in the system's temporary directory: same disk, same rules as before, but known to
  belong to the job. An agent keeps the system's own, through which its plugins talk to other programs.
- **Commands get files (`--file`), send files back (`--save`) and go on (`--in <job>`)**, on the same node, in the same directory, as it is.
  - Files come back however the command ended. What was not there is said for each path and does not change how the command ended.
  - The end of the job does not wait for the files, so the next job can have the screen. A job of the same series does wait: it could change them.
  - `--in` takes any ended job that started: a command, a setup, an agent's job. It never starts elsewhere instead, and takes no `--ref`: another
    version is another start.
- **`{files}`, `{out}` and `{out:N}`** in a command stand for the paths, which the caller cannot know. Only in a command that uses one of the three
  options, and in the steps of a setup: in any other the braces are its own. `${out}` stays, since it is a shell's variable. `QARIG_FILES` and `QARIG_OUT` say the same to every job.
- **The jobs of a series run one at a time.** The hub holds the others back (`waitingFor.reason = series`).
- **An agent is told one thing**: what it makes goes there, and what it changes in the machine's settings it changes back. With `workspace-write` its
  own `out` is the one directory Codex may write besides its working directory. Claude Code has one list of further directories to read and
  write, so it may write `files/` too, as it could when they were in the worktree.
- **Evidence is kept for a year** (`[hub] keep_evidence_days`), other files for 30 days as before. Nothing can make evidence again, and it is small.

## Consequences

- Protocol 1.10 (`node_info.series`, `start_job.places`, `start_job.save`, the events `saved_files` and `series_directory`), hub schema 10, node
  schema 6. Older nodes still get files into worktrees, but none of the rest (`unsatisfiable_requirements`, `series`).
- Files that came along are no longer in `.qarig/files/` of the worktree. Steps of a setup that named that path have to say `{files}`.
- **Nothing in these directories is removed yet**, except empty ones and those of jobs that never started. `status` and `report` say where they are and how
  large. Removing them by age needs a question to the hub first (does a waiting job need them?) and comes next.
- An agent with full access and a command can still write anywhere on the machine. The directory gives what they make a home; it does not stop them.
- Files sent back and evidence count towards what one node may have on the hub (64 GiB). Whoever sends back many large files reaches it before they expire
  after 30 days; the board says so. A limit that removes the least used of them comes with removing by age.
- A saved file is stored twice for a moment: the node copies it before the next job can change it, and deletes the copy once the hub has it.

## Alternatives considered

- *Looking for new files after each job*: which places to look at cannot be listed, and what appeared meanwhile can be somebody else's.
- *A directory per job*: a setup's package would not be where the test looks for it.
- *Taking everything in `out` back*: a build puts gigabytes there of which one file matters.
- *Failing the command when a file is missing*: a failed test without its result file would look like a problem of qarig's.
