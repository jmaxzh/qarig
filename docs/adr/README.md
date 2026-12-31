# Architecture Decision Records

We record significant decisions as short ADRs: context, decision, consequences and the alternatives we rejected.
A decision is changed by adding a new ADR that supersedes the old one, never by rewriting history.

| ADR | Title | Status |
|---|---|---|
| [0001](0001-record-architecture-decisions.md) | Record architecture decisions | Accepted |
| [0002](0002-rust-backend-react-board.md) | Rust for hub, node, CLI and MCP; React for the board | Accepted |
| [0003](0003-own-node-program.md) | Our own node program; no cc-connect adapter or gateway in v0.1 | Accepted |
| [0004](0004-native-protocols-plus-acp.md) | Native protocols for Codex and Claude Code, ACP for other agents | Accepted |
| [0005](0005-fork-vibe-kanban-executors.md) | Fork vibe-kanban's executors as the runtime layer | Superseded by 0012 |
| [0006](0006-vendor-paperclip-delivery.md) | Adapt Paperclip's durable transport for hub ⇄ node delivery | Superseded by 0013 |
| [0007](0007-launch-users-claude-cli.md) | Launch the user's own `claude` CLI instead of the Agent SDK | Accepted |
| [0008](0008-data-capture-and-storage.md) | Data capture: four sources, raw archive, SQLite, Parquet via arrow | Amended by 0016 |
| [0009](0009-semi-design-board.md) | Semi Design for the board | Accepted |
| [0010](0010-toml-configuration.md) | TOML configuration with JSON Schema | Accepted |
| [0011](0011-mit-license-and-releases.md) | MIT license; publish only real releases | Accepted |
| [0012](0012-write-runtimes-directly.md) | Write the runtimes directly; vibe-kanban and Orca as references | Amended by 0018 |
| [0013](0013-sqlite-outbox-and-reconciliation.md) | SQLite outbox for node events; state reconciliation for hub commands | Amended by 0019 |
| [0014](0014-security-boundary.md) | Security boundary: separate ports, API tokens, mutual auth, node policy | Amended by 0019, 0025 |
| [0015](0015-execution-semantics.md) | Execution semantics: at most once per attempt; the node owns execution facts | Amended by 0019, 0027, 0028 |
| [0016](0016-data-model.md) | Data model for analysis: request-grain usage, raw archive, experiments | Amended by 0023 |
| [0017](0017-adapter-points.md) | Adapter points: the node protocol and ACP | Accepted |
| [0018](0018-claude-code-without-real-cli.md) | Cover the Claude Code runtime without running the `claude` CLI | Amended by 0023 |
| [0019](0019-m1a-interface-review.md) | Interface review before M1a: restores, idempotent starts, bounded events, same-user trust | Amended by 0022, 0025 |
| [0020](0020-m1a-integration-contract.md) | M1a integration contract: entry points, data directory layout, secrets file, testkit | Amended by 0021, 0025 |
| [0021](0021-m1a-integration-findings.md) | M1a integration findings: stale epochs, skills, raw output collection, stopping `up` | Accepted |
| [0022](0022-m1a-review-decisions.md) | M1a review decisions: rejection backoff, Windows session 0, killing the hub; adoption and hub checks in M1b | Amended by 0024 |
| [0023](0023-m1b-claude-code-telemetry-and-usage.md) | M1b: Claude Code runtime, telemetry receiver and usage of record | Accepted |
| [0024](0024-m1b-hub-hardening.md) | M1b hub hardening: adoption preconditions, pausing every node, a proof for API clients | Amended by 0025 |
| [0025](0025-m2-multiple-machines.md) | M2: several machines — installing nodes, tunnels, repositories, quotas, restores, cleaning up | Amended by 0029, 0032, 0037, 0048 |
| [0026](0026-qarig-real-device-acceptance.md) | The project is called qarig and is made for acceptance on real machines | Accepted |
| [0027](0027-checks-and-evidence.md) | Checks: results one by one, evidence on the hub, a verdict that follows from them | Amended by 0031, 0036, 0039, 0042 |
| [0028](0028-questions-messages-and-continuing.md) | Questions, messages and continuing: an acceptance run is a conversation | Accepted |
| [0029](0029-local-code-and-files.md) | Code that is not pushed, and files: what is tested is always a commit | Amended by 0036, 0037 |
| [0030](0030-review-findings.md) | Review findings: what a tested commit may run, and what a full disk or a sleeping hub may cost | Accepted |
| [0031](0031-models-and-fewer-calls.md) | The newest suitable model, chosen when a job starts; fewer calls around a job | Amended by 0038 |
| [0032](0032-waiting-for-a-person.md) | What only a person can do: the job waits, says so once and starts by itself | Accepted |
| [0033](0033-commands-without-an-agent.md) | Commands without an agent: a job that is only a program | Amended by 0035, 0036, 0038, 0042 |
| [0034](0034-tray.md) | A tray program: the board one click away, and what needs a person said once | Accepted |
| [0035](0035-setup-before-the-agent.md) | A setup before the agent: a job can wait for another one | Amended by 0040 |
| [0036](0036-a-directory-for-a-series-of-jobs.md) | A directory for a series of jobs, files in and out of it, and evidence for a year | Amended by 0037, 0042, 0046 |
| [0037](0037-removing-what-jobs-left.md) | Removing what jobs left: by age, and only with the hub's word | Amended by 0045, 0046, 0047 |
| [0038](0038-what-an-agent-is-told.md) | What an agent is told: work goes through qarig, and the machine picks its shell | Amended by 0047 |
| [0039](0039-what-was-not-tried.md) | What was not tried: a check that passed in part is not passed | Amended by 0042 |
| [0040](0040-repairing-the-environment.md) | Repairing the environment: a failed setup step is looked into before anybody is asked | Accepted |
| [0041](0041-heavy-work-elsewhere.md) | Heavy work elsewhere: a command on the code as it is here, round after round | Amended by 0045, 0047, 0048 |
| [0042](0042-checks-of-commands.md) | Checks of commands: the caller says what it found, and the screen stays meanwhile | Accepted |
| [0043](0043-sharing-a-machine.md) | Sharing a machine: a session ends only its own jobs, and a job can have a machine to itself | Accepted |
| [0044](0044-programs-stay-with-the-screen.md) | What a command opens stays open as long as the screen is kept | Accepted |
| [0045](0045-room-for-a-directory.md) | Room for a directory: kept from before a job starts until its series is over | Amended by 0046 |
| [0046](0046-a-directory-made-again.md) | A directory made again: going on after what a job left is gone | Amended by 0047, 0048 |
| [0047](0047-what-keeps-a-disk-full.md) | What keeps a disk full: changes in a worktree, old backups, and nobody told of qarig | Amended by 0048 |
| [0048](0048-one-kind-of-directory.md) | One kind of directory for code: a repository of its own, also for a branch | Accepted |
