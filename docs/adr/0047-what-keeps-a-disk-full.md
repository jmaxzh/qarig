# 0047. What keeps a disk full: changes in a worktree, old backups, and nobody told of qarig

- Status: Accepted
- Date: 2026-12-31
- Amends: [0037](0037-removing-what-jobs-left.md) (changes keep a worktree), [0038](0038-what-an-agent-is-told.md) (a skill nobody asked for), [0041](0041-heavy-work-elsewhere.md) (whose changes
  are kept elsewhere), [0046](0046-a-directory-made-again.md) (what is gone with a worktree)

## Context

The machine the work is dispatched from ran full again, a day after heavy work could go elsewhere ([0041](0041-heavy-work-elsewhere.md)). Looking at who had filled it found five things:

- **Nobody had been told.** The skill says to read it before building or testing here. It was not installed, and nothing said so: `up --install` updates a copy that is there. Fourteen
  sessions built and tested on the full machine that day; ten of them never used qarig.
- **A full disk kept the work here.** Below 1 GiB the hub refused every file, also the few kilobytes of code that were to go to a machine with room. The session copied them over SSH instead.
- **A worktree with a change stayed for good.** Commands run in worktrees of a branch too, and a build that touches one file git knows is enough. Code that was sent along had its changes kept
  elsewhere before its directory went; a worktree had not.
- **Every upgrade left its backup.** What an upgrade replaced goes at the next start that is none. A machine that is only ever started by upgrades had all of them.
- **`qarig changes` did not exist**, although the hub told people to use it when a directory cannot be made again ([0046](0046-a-directory-made-again.md)).

## Decision

- **A worktree goes for its age also with changes in it.** What only it has is packed first, as for code that was sent along: files that git does not ignore and that differ, commits
  that were checked out there and that no branch, tag or remote leads to. The copy is unpacked again and compared before anything goes. It stays `[node] keep_code_days` (30) on the node.
- **It is measured from the latest commit the remote has**, not from one that only the owner's checkout on that machine knows: the bundle has to fit any clone.
- **The hub is told for every job that worked there** (`code_changes`) and gets a copy. So going on from any of them is refused with the way to the changes, instead of making the directory again
  without them.
- **What cannot be kept, or not be said, keeps the worktree** with the reason, as before: a repository or a submodule in it, more than 2 GiB, a file git was told not to look at, an operation that is half done.
- **Files are read ahead, eight at a time, before git compares their contents** on Windows. git opens one after the other, and a virus scanner looks at each for about 10 ms: a directory with
  78,000 files took more than the quarter of an hour git gets, and would have stayed, changed or not. With readers it is about two minutes.
- **`qarig changes JOB` shows what a job changed; `--out DIR` fetches it** as a git bundle and says how to read it.
- **Files of up to 64 MiB are taken until 256 MiB are left** on the hub's disk, larger ones until 1 GiB. The board and `doctor` warn from 1 GiB on. A refusal says how much is free and how much is needed.
- **A program that an upgrade started removes what earlier upgrades left**, and keeps the latest backup until the next start.
- **`up --install` and `doctor` say when Claude Code or Codex is used on this machine and has no qarig skill**, what comes of it and the command that installs it. Installing it stays the user's decision.

## Consequences

- No new version of the protocol or of a database. A hub before 1.13 does not understand `code_changes`: the copy is on the node only.
- After 30 days changes nobody fetched are gone. Before, they stayed until somebody looked at the machine, which nobody did.
- A person who names a directory (`node remove-dir`) hears that changes keep it only when the hub does not know the jobs that worked there: nobody would find the copy.
- What only `.git/info/exclude` or the user's own ignore file hides is kept as well.

## Alternatives considered

- *Installing the skill with the hub*: writing into another program's configuration is for the user to ask for ([0038](0038-what-an-agent-is-told.md)).
- *A hook that stops builds and tests here*: which commands are heavy cannot be listed, and stopping the wrong one costs more than a full disk.
- *Looking for changes after every job in a worktree*, as for code that was sent along: reads the whole repository after each command, for what is needed once.
- *Removing changed worktrees sooner when the disk runs full*: see [0037](0037-removing-what-jobs-left.md).
