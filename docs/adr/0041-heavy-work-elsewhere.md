# 0041. Heavy work elsewhere: a command on the code as it is here, round after round

- Status: Accepted
- Date: 2026-12-30
- Amends: [0029](0029-local-code-and-files.md) (what the job's directory is, who has the changes), [0033](0033-commands-without-an-agent.md) (a
  command needs no node), [0036](0036-a-directory-for-a-series-of-jobs.md) (going on with other code), [0037](0037-removing-what-jobs-left.md)
  (when a directory with changes goes), [0038](0038-what-an-agent-is-told.md) (what an agent is told, and when)

## Context

Several agents that install, build and test on one machine fill its disk while the others stand empty. Cleaning up comes too late and
cannot keep up. In a week of real use about 1,400 such commands ran on the machine of the orchestrators and about four through qarig, for reasons
that were ours: a command could not take along code that was not committed, the next round needed a new directory with everything installed
again, what a formatter changed there did not come back, the caller had to choose the machine, and a tool installed there was not found until the
node started again. Nobody was told that the machine ran full, because no job waited for it.

Two reviews of the first design, one looking only for lost changes and one only for pushes nobody wanted, found that a job's worktree is the wrong
place for this. It shares branches, stashes and settings with the repository of the machine's owner: `git push --all` publishes the owner's branches,
`git stash pop` takes the owner's stash, and the commit that carries what was not committed is the one checked out, so any push publishes it.

## Decision

**The same as here**

- `qarig run --local -- COMMAND` runs a command on the code of the current directory as it is, in the same directory there. The whole command moves;
  qarig does not look at what it does. `--in JOB --local` is the next round: only files that differ are written, so installed dependencies stay.
- **Code that comes along gets a repository of its own**, for commands and agents alike. It borrows the objects of the registered one. It is on the commit
  and the branch the code was on, and what was not committed there is not committed here.
- **Nothing can be pushed from it.** Test machines have no reason to push. Every push address leads to a place whose name says so, which is what git prints.
  A hook refuses what rules of the machine's owner lead elsewhere. There is no switch. Fetching works. Whoever reads a command's output is told that only the push failed, and to suggest to the user to split a
  script that tests and pushes in one go.
- **What changed comes back.** After each job in such a directory the node says which files differ from what was sent. `qarig apply JOB` or
  `run --apply` writes them into the checkout.

**Nothing is lost**

- **Nothing is replaced or removed that was not kept first**, on either side, whoever changed it and whenever. The node packs every file git does not ignore, the
  branches, commits and stashes made there, also commits that only a log still names, into a git bundle in its data directory. It stays 30 days (`[node] keep_code_days`), also when the directory
  goes. The hub has a copy for convenience, never the only one.
- **Code that arrived only in part is not worked with.** When a replacement breaks off, only new code may go there next.
- What cannot be kept is not replaced: a repository inside, more than 2 GiB, an ignored file in the way of a new one.
- **The node never trusts the repository a job had.** A job can name programs for git to run in it. The node has a git directory of its own for each such directory,
  finds changes and checks out with it, and makes the job's anew each time.
- **Writing here is all or nothing.** Only files, never the index, branches or stashes. A file changed on both sides, one the job set back to
  the last commit although it had a change that was not committed, one git does not show, another commit or branch now: nothing is written, and it says
  why. A copy of the checkout is kept first, and what was replaced comes back when a later file cannot be written.
- **Commits stay commits.** They are in the bundle; no branch is moved. Moving the branch that is checked out made the next commit undo them.

**Any machine will do**

- Without `--node` the hub chooses: who has the repository, takes commands and has room (`[hub] room_bytes`, 15 GiB), then by the owner's priority, the
  number of jobs and the room. Room is a condition and not the first criterion, since the largest disk may be the slowest.
- **A missing tool is installed, not avoided.** It does not count when a machine is chosen; the message says to install it there. `--installs` marks such a command:
  one at a time on a node, and `status --nodes` lists them. Each program starts with the `PATH` as it is configured then.
- **The rule is told where the work begins.** The skill is to be read before heavy work here, not only before work on another machine.
- **A machine that runs out of space says so**, though no job waits for it: the tray once, and every `qarig run` without `--local` in a line, with the machine that has room.

## Consequences

- Protocol 1.13 (`start_job.subdirectory`, `code.branch`, `node_info.codeChanges`, the event `code_changes`), hub schema 14, node schema 8. A command with code needs
  such a node; agents with code still run on older ones, in a worktree as before.
- The first round is slow: a new directory with everything installed. A later one took 15 seconds more than the command itself with 73,000 files, hub and node on one
  busy Windows machine: about 70 times git is started to look, keep and replace. That is little for tests that run for minutes, and much for a command that
  takes a second. It was 35 before `git status` looked for changed files instead of `git ls-files --modified`, which looks at one after the other (7 seconds
  each time, twice a round): measure with a repository of real size.
- A checkout stays here for editing. What is saved is what gets installed and built.
- A directory with changes goes after its week like the others; until now it stayed for good.
- Jobs with a `ref` still share the owner's repository.
- One way to push is left, never to `origin`: the owner's own git rules lead push addresses elsewhere, the machine is logged in there, and the script skips
  hooks (`--no-verify`, a `core.hooksPath` of its own).
- What does not go through qarig is not moved, and what is on the disk already stays.
- Copies of code are not masked: with secrets replaced they would be broken. They may hold what `--local` may hold.
- Whether a file is a program and symbolic links cannot be written on Windows; they are listed.

## Alternatives considered

- *Push from the test machine when its owner allows it*: it needs accounts there and checks for every way to publish something wrong, and nobody needs it.
- *A line in the output that says not to push*: it is read after the push.
- *Taking the difference before and after a command for all there is to lose*: what an earlier job or the owner had left would go unnoticed.
- *Writing back without being asked*: tests often change files in passing.
- *Choosing the machine with the most room*: a slow disk made one installation take half an hour.
