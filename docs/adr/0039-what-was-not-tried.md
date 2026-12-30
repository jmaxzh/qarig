# 0039. What was not tried: a check that passed in part is not passed

- Status: Accepted
- Date: 2026-12-30
- Amends: [0027](0027-checks-and-evidence.md) (what a result says, and the verdict that follows)

## Context

The verdict follows from the results, so a check nobody reported cannot pass. A check that was tried only in part could: in a real run an
agent had to show how a client behaves when shared services refuse it, tried one service, wrote "the others were not tried" into its
observation and reported `passed`. The job passed. Only somebody who read every observation could see it.

## Decision

- **A result says what was left out**, in a field of its own: `untested`, what the check asks for and the agent did not try. `passed` without
  the field is refused, so an agent cannot forget it; an empty text says that it tried all of it.
- **`passed` with something left out does not count as passed.** It is counted and shown apart ("passed in part"), keeps the verdict at
  `blocked` at best, and is among the unfinished checks when the job is continued.
- **Whoever dispatched the job decides whether it is enough**, by changing the result with a reason, as before.
- It is a mark on `passed` and not a further status: what was tried did hold, older hubs and boards can read the result, and the constraint on
  stored results stays as it is.

## Consequences

- Protocol 1.12 (`check_result.untested`, `job_finished.checks[].partly`), hub schema 12 (`check_results.untested`).
- It is the agent's word. One that does not notice what it left out still reports `passed`; looking at the evidence stays with whoever dispatched.
- Agents may name trifles and leave more checks open than need be. That costs a look, the other way costs a wrong verdict.
- A hub before 1.12 shows the check as passed, with the verdict `blocked` from the node.

## Alternatives considered

- *Looking for words such as "not tried" in the observation*: every language and agent says it differently.
- *A second agent that reads every report*: it costs as much as reading it oneself, and has less to go by.
- *Only telling the agent to report such a check as `not_tested`*: it loses what did hold, and nothing makes the agent do it.
