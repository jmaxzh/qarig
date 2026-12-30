# 0037. Removing what jobs left: by age, and only with the hub's word

- Status: Accepted
- Date: 2026-12-29
- Amends: [0025](0025-m2-multiple-machines.md) (when worktrees and job directories go), [0029](0029-local-code-and-files.md) (how long files that went along
  are kept), [0036](0036-a-directory-for-a-series-of-jobs.md) (nothing of a series was removed)

## Context

The directories of series ([0036](0036-a-directory-for-a-series-of-jobs.md)) hold packages, unpacked programs and logs, and nothing removed them. A node
cannot tell alone when one may go: a job that waits to go on from an earlier one is known only to the hub, and it can wait for longer than anything is
kept, for a device or for a machine that is off. Worktrees had the same gap, and so had job directories, from which a job that goes on reads the agent's session.

Removing too early loses work; removing too late fills a disk, which somebody sees and can deal with. So every doubt keeps.

## Decision

- **A series goes 7 days after its last job ended** (`[node] keep_series_days`; `0`: never): its directory and its temporary one, both or neither.
- **The node asks the hub first** (`ask_removal`), for a series, a worktree and a job directory alike: before it looks at the files and again right before it
  removes. The hub says `free` only when it knows every attempt that used the directory and no unfinished job is of the same series. It also names
  the directories unfinished jobs are to work in; the node compares them, since only it knows what a path leads to.
  - No connection, no answer, `later` (a restored hub that has not reconciled yet) or a value the node does not know: it stays.
  - The hub does not know an attempt, or the attempt is of an earlier registration of the node: worktrees and series stay. A job directory does not: nobody can
    go on from it.
  - A hub before protocol 1.11 cannot be asked: worktrees and job directories go as before, series stay.
- **The week has to have passed by both clocks.** The hub says how long ago the last of the jobs finished. A node whose clock was behind when a job ended would take
  what it left for old as soon as the clock is set right.
- **What was to be sent back has to have arrived.** A file that was never made counts as settled. One that is there but could not be sent keeps the
  directory. Evidence and files to send back that the hub never took keep the job directory, whatever its age; the hub asks for them however long ago the job
  ended. Before, both gave up after 14 days.
- **A repository in the directory of a series keeps it.** Whether its commits exist elsewhere cannot be told without running git with a configuration an agent wrote.
- **What stays is shown**, with the reason and its size: `qarig status --nodes`, `NodeView.storage`, `doctor`. `qarig node remove-dir <node> <directory>`
  removes one of them. A person's word stands in for the hub's knowledge and for files that did not arrive, and for nothing else: not for a job that needs the
  directory or may still run there, changes in a worktree, or a repository. Its age counts still, since it may have been used after it was listed.
- **Below 5 GiB free on the disk jobs work on a node gets no new job** (`[node] min_free_work_disk_bytes`). Running jobs go on. The job says what it waits for
  (`disk_low`), and somebody is told, as for a locked screen.
- **Files that went along with jobs or that commands sent back take at most 20 GiB on the hub** (`[hub] max_job_files_bytes`). Above it the least recently used go. Not
  those of a job that has not finished, nor those sent, used or fetched within a day, nor evidence.

## Consequences

- Protocol 1.11 (`ask_removal`, `storage`, `removal_answer`, `remove_directory`, `heartbeat.workDisk`, `series_directory.removeAfter`), hub schema 11, node
  schema 7. Neither program opens the other version's newer database, so going back means putting back the backup.
- While the hub is off nothing is removed. A machine that is on for a week without it keeps a week more.
- Worktrees of a node that was registered anew, or that a restored hub does not know, no longer go by themselves.
- A job dispatched in the moment between the hub's last word and the removal finds the directory gone and is told so. Nothing is lost that somebody waited for when
  the hub was asked.
- The record of a series that was removed stays, so that a job that goes on from it is refused instead of starting in an empty directory.
- Files that came back and that nobody fetched within a day can go from the hub over the 20 GiB, and the originals a week later. The limit counts only then.
- Sizes are counted once after each use while no job runs, files shared between directories at full size in each.

## Alternatives considered

- *The hub decides what goes*: it does not know what is on the disk, and a node that was away would act on an old decision.
- *Telling the node of every job that waits*: what is not said because of a lost connection would look like nothing waits.
- *Removing sooner when a disk is full*: on a small disk a week becomes a day, and it has to stop for jobs that arrive meanwhile. First the week has to prove too long.
- *A way to remove a repository or changes by force*: whoever is sure can delete them on the machine, and the rest then goes by itself.
