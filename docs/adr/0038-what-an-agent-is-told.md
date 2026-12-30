# 0038. What an agent is told: work goes through qarig, and the machine picks its shell

- Status: Accepted
- Date: 2026-12-30
- Amends: [0031](0031-models-and-fewer-calls.md) (what the dispatching model is told), [0033](0033-commands-without-an-agent.md) (no shell reads a command)

## Context

A look at a week of real use found three things that cost people time, none of them particular to one installation:

- **Two sessions used one machine at once.** One had a job with the screen, the other worked over SSH, where qarig cannot see it. Its
  measurements had to be thrown away. The MCP server's instructions said how to dispatch, not that work should go through
  qarig; who uses the command line was told nothing at all.
- **Commands named a shell that was not there.** Our own examples said `pwsh`. A Windows without PowerShell 7 has none, and the one from the
  Store could not be started by a node. In Git Bash, `/bin/zsh` became a path of the caller's machine before qarig saw it.
- **A job that waited for the screen got it up to 15 s after it was free**, with the next heartbeat.

## Decision

- **The rule is part of the product.** The MCP server's instructions say first that work on the machines goes through qarig, and why.
  `qarig skill` prints the same with the principles of the command line as an [Agent Skill](https://agentskills.io);
  `--install claude` or `--install codex` writes it where that client looks for the user's skills. It holds a few principles with
  their reasons and the shape of the commands; the options are in `--help`.
- **`qarig up --install` keeps an installed copy at its own version.** It writes only over a file that still has the line qarig put
  there; that line says to delete it before changing anything. It never installs a skill nobody asked for.
- **`--shell`, `shell` in `run_command` and `RunRequest`**: the command is then one string for the shell the machine's system always has,
  Windows PowerShell 5.1 or `sh`. The hub turns it into a program and arguments when it takes the request, so nodes of every version run it
  and the protocol stays as it is. On Windows it adds a line that passes on the exit code, which `powershell -Command` would turn into 1, and does not
  take a program that succeeded for a failed one because it wrote to a redirected stderr.
- **When a job ended and its processes are gone, the hub forgets at once that it held a resource.** The node still looks for itself before it
  takes the next job. While processes linger, or when the hub gave the job up as lost, it waits for the node's word as before.

## Consequences

- **It is advice.** An agent can still use SSH, and qarig does not notice. A session that read an older text may go on by it.
- Without `--shell` nothing changes: arguments reach the program as they were given.
- A script has to suit the machine's shell. The two differ (`&&`, quoting, `$?`), and qarig does not translate.
- An older hub refuses `shell` (`invalid_request`).

## Alternatives considered

- *Looking for foreign programs on the machine before a job starts*: which ones count as use differs for every user, and a list is never complete.
- *Letting the caller's side pick the shell*: the CLI would have to ask for the node's system first; the hub knows it.
- *Preferring `pwsh` where it is installed*: the same script would then run in another language on the next machine.
- *Installing the skill with the hub*: writing into another program's configuration is for the user to ask for.
