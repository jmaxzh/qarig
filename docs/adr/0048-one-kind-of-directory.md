# 0048. One kind of directory for code: a repository of its own, also for a branch

- Status: Accepted
- Date: 2027-01-01
- Amends: [0025](0025-m2-multiple-machines.md) (what the directory of a job is), [0041](0041-heavy-work-elsewhere.md) (which jobs get a repository
  of their own), [0046](0046-a-directory-made-again.md) and [0047](0047-what-keeps-a-disk-full.md) (when the hub hears of changes)

## Context

Jobs worked in two kinds of directories. Code that was sent along got a repository of its own ([0041](0041-heavy-work-elsewhere.md)); a branch, tag or commit got a git worktree of
the repository of the machine's owner. Whether a directory is still ours, what was changed in it, how that is kept and how it goes was therefore written twice, and
0047 added to one kind what the other had.

0041 had found worktrees to be the wrong place: they share branches, stashes and settings with the owner's repository. It left them for `ref` without a reason of their own.

## Decision

- **Every directory with a version of the code gets a repository of its own.** With a `ref` it is on that commit and on no branch, as before. It knows the tags, the remote's default
  branch and the remote's branches that are on that commit; others can be fetched.
- **The rules of 0041 hold for it**: nothing can be pushed from it, and nothing is replaced or removed that was not kept first. Going on with another `ref` no longer refuses because
  a file was changed: what git does not ignore is kept, then replaced, and the agent is told. Installed packages and other ignored files stay.
- **The hub hears after every job what it changed**, not only when the directory goes.
- **What a worktree had and such a directory had not is there now:**
  - The filters of the owner's repository write the files, Git LFS and git-crypt too. The node runs a filter that is a script of the repository from the owner's checkout, not as a job left it. A changed
    file of Git LFS cannot be packed: it keeps the directory. The node shares the owner's store of LFS files; a job's repository only looks there, since `git lfs prune` in it would remove what it does not know.
  - What is kept builds on commits the remote has, not on one only that machine's checkout has.
  - Changes that git put aside for a rebase or merge that is not over (`--autostash`) are kept. Until now they were lost, with code that was sent along.
  - A submodule nobody fetched does not keep a directory; one with content does.
  - Every copy is unpacked again and compared before the original goes.
  - A job that goes on without another version reports the commit that is checked out, not the first one.
- **Looking at another version is no change**: commits the remote has, by its branches as the job fetched them or by the tags of the owner's repository, are not packed, and a directory that has one checked out as it is counts as unchanged.
- **Changes keep a directory a person names** when the hub does not know its jobs, also with code that was sent along: nobody would find the copy.
- **Worktrees that are there go as before**, under the rules of 0025 and 0047. One gets a repository of its own when other code comes. The code for them can go once no node has any.

## Consequences

- No new version of the protocol or of a database. A program from before this decision goes on with such a directory as with code that was sent along.
- More git runs before and after a job: a repository is made, and looked at after each job.
- A sparse checkout of the owner is not taken over: every file is there.
- Files a job left that git does not ignore are not there after another `ref`; `qarig changes` has them.
- An agent with few permissions cannot have git look for changed files when it reports; the commit is still in its results.

## Alternatives considered

- *Keeping both and sharing more code*: the checks differ because the owner's repository is involved, which is what makes worktrees hard.
- *Turning the worktrees that are there into such directories at once*: one with changes cannot be turned without touching somebody's work, and all of them go within weeks.
- *Going on to refuse another `ref` when files were changed*: a review would need a new directory, with everything installed again, for changes that are kept anyway.
