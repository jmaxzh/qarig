# 0045. Room for a directory: kept from before a job starts until its series is over

- Status: Accepted
- Date: 2026-12-30
- Amends: [0037](0037-removing-what-jobs-left.md) (what a nearly full disk keeps away), [0041](0041-heavy-work-elsewhere.md) (how much room a machine needs to be chosen)

## Context

A node took new jobs as long as 5 GiB were free. That says nothing of what a job is about to write: with one repository a directory took 1.3 GB when the job only
read code and 7.4 GB once everything was installed and built. Two jobs that start together both see the same free space. A build that finds the disk full
after twenty minutes fails with an error that looks like one of the code. At the same time the limit kept away the small command that would have cleared the disk, and
nobody was told when the disk ran full below a job that was running.

## Decision

- **A job that makes a directory needs room for it.** That is what the directories with this repository took on this node, the largest of the last ten and a
  fifth more. Not an average: many jobs only read code and would hide the one that installs. While none was measured it is `[hub] room_bytes` (15 GiB). A job can say
  it itself (`requires.room_gib`, `--room`), which is also the way out when one unusual directory made the figure too high.
- **Sizes outlive the directories.** The node keeps them in a table of their own and measures a directory after each job, as soon as no job runs.
- **The room is kept until the series is over**: for the setup, the agent that repairs it and the job, as one. Jobs that are not of the series see what is left. How much
  of it was written already is not known while the job runs, so all of it counts, beside the free space that has shrunk already. A small disk therefore runs fewer jobs side by side than it might.
- **Who goes on in a directory is not asked again.** Its room was kept when the directory was made, and a series must not lock itself out. The same holds for
  commands without a repository, which may be what clears the disk; for them not even the 5 GiB count.
- **A disk that runs full below a job is said** to whoever waits for the job (`disk_low` in `wait`), once, and again at the earliest after half an hour. The job goes on. Whether its agent
  clears something, a job is stopped or nothing is done is for the one who knows what the job is worth.
- **Waiting says why, in numbers**: how much the directory needs, how much is free, how much of that is kept. `room` ends by itself when the jobs before it end; `disk_low` needs somebody.
- **What a job did to the disk is shown**: free before and after, and what is in its directory (`JobView.disk`).
- **A task that has a directory already is pointed to it** when it dispatches a job that makes another (`DispatchResponse.earlier`). Only a hint: a clean directory can be what is wanted.

## Consequences

- Protocol 1.15 (`storage.repos`, `storage.directories`, `job_finished.disk`, `node_info.runsWhenFull`), hub schema 16, node schema 10.
- An older node reports no sizes: its jobs need 15 GiB for a directory. It still refuses everything below 5 GiB.
- A machine with less than 15 GiB free takes no first job with a repository until somebody says how much it needs. It waits and says so, where it would have started before.
- Free space before and after is that of the whole disk: whatever else wrote there counts.
- What a job writes outside its directory, such as a package store of the user, is in no size. The fifth is for that.

## Alternatives considered

- *Only raising the limit of 5 GiB*: too little for a large repository, too much for a small one, and two jobs still start into the same space.
- *Measuring the directory while the job runs*, to keep only what is still to come: reading 70,000 files over and over slows down what is measured, most of all on a mechanical disk.
- *Stopping a job when the disk runs full*: throws away work that may have needed only a little more.
- *Going on from the earlier directory without being asked*: a leftover then decides a test.
- *Removing older directories to make room*: see [0037](0037-removing-what-jobs-left.md); a full disk is seen, a lost change is not.
