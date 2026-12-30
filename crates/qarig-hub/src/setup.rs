//! The setup of a job (ADR 0035): steps that run in its directory, without an agent, before its
//! agent starts. They are a job of their own, of the runtime `command`; the job they are for
//! names it (`jobs.setup_job`) and stays queued until it has ended:
//!
//! - every step passed: the job is bound to the setup's node and starts in its directory;
//! - a step failed: an agent repairs the environment and the steps go on ([`crate::repair`]);
//! - anything else: the job ends without starting ([`ended`]).

use qarig_protocol::api::{SetupRequest, SetupView};
use qarig_protocol::domain::{
    JobState, MAX_SETUP_STEPS, Outcome, Permissions, RuntimeId, SetupPlan, SetupStep, Verdict,
    WorkspaceSpec,
};
use qarig_protocol::ids::JobId;
use qarig_protocol::steps::{PlanEntryStatus, StepPayload};
use rusqlite::{Connection, OptionalExtension, params};

use crate::core::{Effects, Fail};
use crate::sched::path_within;
use crate::store::{self, Ending, JobCore};
use crate::util::{enum_str, i64_of, parse_enum, ts, u32_of, u64_of};

/// The steps a setup's job was made with, if `job` is one.
pub(crate) fn plan(job: &JobCore) -> Option<SetupPlan> {
    if job.runtime != RuntimeId::Command.to_string() {
        return None;
    }
    serde_json::from_str(&job.prompt).ok()
}

/// Whether `job` is a setup.
pub(crate) fn is(job: &JobCore) -> bool {
    plan(job).is_some()
}

/// Whether steps name the places of their job, which older nodes do not know.
pub(crate) fn names_places(steps: &[SetupStep]) -> bool {
    steps.iter().flat_map(|step| &step.command).any(|part| {
        ["{files}", "{out}", "{out:"]
            .iter()
            .any(|place| part.contains(place))
    })
}

/// [`names_places`] of the setup with this id.
pub(crate) fn needs_places(conn: &Connection, setup: u64) -> Result<bool, Fail> {
    let setup = store::job(conn, setup)?;
    Ok(setup
        .as_ref()
        .and_then(plan)
        .is_some_and(|plan| names_places(&plan.steps)))
}

/// The jobs that wait for the setup `job`.
pub(crate) fn waiting_on(conn: &Connection, job: u64) -> Result<Vec<u64>, Fail> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM jobs WHERE setup_job = ?1 AND state = 'queued' AND repair_of IS NULL ORDER BY id",
    )?;
    let rows = stmt.query_map([i64_of(job)], |r| r.get::<_, i64>(0))?;
    Ok(rows.map(|id| id.map(u64_of)).collect::<Result<_, _>>()?)
}

/// The steps a request asks for, checked; `None` when it names none (a continued job then keeps
/// its own).
pub(crate) fn asked(
    conn: &Connection,
    request: &SetupRequest,
) -> Result<Option<Vec<SetupStep>>, Fail> {
    let refuse = |why: String| Fail::invalid(Some("setup"), why);
    if request.timeout_s == Some(0) {
        return Err(refuse("the timeout of a setup must be at least 1".into()));
    }
    let steps = match request.of {
        Some(_) if !request.steps.is_empty() => {
            return Err(refuse("give either `steps` or `of`".into()));
        }
        None if request.steps.is_empty() => return Ok(None),
        None => request.steps.clone(),
        Some(of) => {
            let named = store::job(conn, of.get())?.ok_or_else(|| Fail::not_found("job", of))?;
            let own = plan(&named);
            let its = match named.setup {
                Some(id) if own.is_none() => store::job(conn, id)?.as_ref().and_then(plan),
                _ => own,
            };
            its.ok_or_else(|| refuse(format!("job {of} had no setup")))?
                .steps
        }
    };
    if steps.len() > MAX_SETUP_STEPS {
        return Err(refuse(format!(
            "a setup has at most {MAX_SETUP_STEPS} steps"
        )));
    }
    match steps.iter().find_map(SetupStep::problem) {
        Some(problem) => Err(refuse(problem)),
        None => Ok(Some(steps)),
    }
}

/// Whether an agent with `permissions` is started to repair what keeps a step from passing.
pub(crate) fn repairs(request: &SetupRequest, permissions: Permissions) -> Result<bool, Fail> {
    let could = permissions == Permissions::FullAccess;
    if request.repair == Some(true) && !could {
        return Err(Fail::invalid(
            Some("setup"),
            "only an agent with `full-access` can repair the environment: leave `repair` out",
        ));
    }
    Ok(request.repair.unwrap_or(could))
}

/// What an earlier job's setup came to.
#[derive(Debug, Clone)]
pub(crate) struct Earlier {
    pub job: u64,
    pub steps: Vec<SetupStep>,
    pub timeout_s: Option<u64>,
    /// Whether every step passed.
    pub passed: bool,
    /// The steps that did, from the first on.
    pub done: usize,
    /// The attempt that ran, and its node, if it ever started.
    pub ran: Option<(u32, String)>,
}

impl Earlier {
    /// How many of `steps` need not run again in the same directory with the same version: those
    /// that are the same as the ones that passed, up to the first difference. The last one always
    /// runs.
    pub(crate) fn still_done(&self, steps: &[SetupStep]) -> usize {
        let same = self.steps[..self.done.min(self.steps.len())]
            .iter()
            .zip(steps)
            .take_while(|(before, now)| before == now)
            .count();
        same.min(steps.len().saturating_sub(1))
    }
}

/// The setup of `job`, or the one that made the directory ready it went on in.
pub(crate) fn earlier(conn: &Connection, job: &JobCore) -> Result<Option<Earlier>, Fail> {
    let mut found = job.setup;
    let mut from = job.continues.as_ref().map(|c| (job.id, c.job));
    // A job only goes on from one with a smaller number, so this ends.
    while let (None, Some((_, before))) = (found, from.filter(|(id, before)| before < id)) {
        let Some(before) = store::job(conn, before)? else {
            break;
        };
        found = before.setup;
        from = before.continues.as_ref().map(|c| (before.id, c.job));
    }
    let Some(id) = found else {
        return Ok(None);
    };
    let found = store::job(conn, id)?.ok_or_else(|| Fail::not_found("job", id))?;
    let plan = plan(&found)
        .ok_or_else(|| Fail::Other(format!("the steps of setup {id} cannot be read")))?;
    let passed: bool = conn.query_row(
        "SELECT outcome IS 'completed' AND verdict IS 'passed' FROM jobs WHERE id = ?1",
        [i64_of(id)],
        |r| r.get(0),
    )?;
    let ran: Option<(u32, String)> = conn
        .query_row(
            "SELECT attempt, node FROM attempts
              WHERE job = ?1 AND attempt = ?2 AND node_started_at_ms IS NOT NULL",
            params![i64_of(id), found.attempts],
            |r| Ok((u32_of(r.get(0)?), r.get(1)?)),
        )
        .optional()?;
    let done = match progress(conn, id, found.attempts)? {
        _ if passed => plan.steps.len(),
        Some(progress) => progress.done,
        None => plan.done as usize,
    };
    Ok(Some(Earlier {
        job: id,
        steps: plan.steps,
        timeout_s: found.timeout_s,
        passed,
        done,
        ran,
    }))
}

/// What became of a directory since an attempt ended in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Since {
    /// It is as the attempt left it.
    AsLeft,
    /// Somebody ran a command there. They know what they did, but what has passed before may
    /// not hold any more.
    Used,
    /// Another job has it now: its setup ran there, or its agent worked there.
    Taken(u64),
}

/// What became of the directory of `attempt` of `job` since. Agents count only if `agents`: a
/// directory of the machine's owner is shared, and an agent leaves what was built as it is.
pub(crate) fn since(
    conn: &Connection,
    job: u64,
    attempt: u32,
    agents: bool,
) -> Result<Since, Fail> {
    let place: Option<(String, i64, Option<String>)> = conn
        .query_row(
            "SELECT node, lease_epoch, working_directory FROM attempts WHERE job = ?1 AND attempt = ?2",
            params![i64_of(job), attempt],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((node, epoch, Some(dir))) = place else {
        return Ok(Since::AsLeft);
    };
    let mut stmt = conn.prepare_cached(
        // An agent that repairs the environment for the setup counts like somebody's command.
        "SELECT j.id, a.working_directory, j.runtime = 'command' OR j.repair_of IS NOT NULL,
                EXISTS (SELECT 1 FROM jobs f WHERE f.setup_job = j.id),
                (SELECT max(coalesce(f.repair_of, f.id)) FROM jobs f WHERE f.setup_job = j.id)
           FROM attempts a JOIN jobs j ON j.id = a.job
          WHERE a.node = ?1 AND a.lease_epoch > ?2 AND a.node_started_at_ms IS NOT NULL
            AND a.working_directory IS NOT NULL
          ORDER BY a.lease_epoch",
    )?;
    let rows = stmt.query_map(params![node, epoch], |r| {
        Ok((
            u64_of(r.get(0)?),
            r.get::<_, String>(1)?,
            r.get::<_, bool>(2)?,
            r.get::<_, bool>(3)?,
            r.get::<_, Option<i64>>(4)?.map(u64_of),
        ))
    })?;
    let mut found = Since::AsLeft;
    for row in rows {
        let (id, used, command, setup, setup_for) = row?;
        // Without regard to case: at worst steps run once more than they had to.
        if !path_within(&used, &dir, true) && !path_within(&dir, &used, true) {
            continue;
        }
        if setup {
            found = Since::Taken(setup_for.unwrap_or(id));
        } else if command {
            if found == Since::AsLeft {
                found = Since::Used;
            }
        } else if agents {
            found = Since::Taken(id);
        }
    }
    Ok(found)
}

/// Whether agents that worked in a job's directory since count, for [`since`].
pub(crate) fn own_directory(job: &JobCore) -> bool {
    matches!(job.workspace(), Some(WorkspaceSpec::GitWorktree { .. }))
}

/// Looks, right before `job` is given to a node, at the directory it is to start in: a job at the
/// one its setup made ready, a setup at the one it goes on in. Returns why it cannot start there,
/// if it cannot. A setup that would have left out steps runs them all when somebody was there.
pub(crate) fn check_place(conn: &Connection, job: &JobCore) -> Result<Option<String>, Fail> {
    let agents = own_directory(job);
    if let Some(setup) = job.setup {
        let attempts = store::job(conn, setup)?.map_or(0, |setup| setup.attempts);
        return Ok(match since(conn, setup, attempts, agents)? {
            Since::Taken(other) => Some(format!(
                "job {other} has worked in the directory since the setup of this one (job {setup}) \
                 ran there: continue this job{}",
                if agents {
                    " with the version to test"
                } else {
                    ", and its steps run again"
                }
            )),
            _ => None,
        });
    }
    let (Some(mut plan), Some(from)) = (plan(job), &job.continues) else {
        return Ok(None);
    };
    if from.git_ref.is_some() || crate::files::local(conn, job.id)?.is_some() {
        // It checks out its version and runs every step.
        return Ok(None);
    }
    match since(conn, from.job, from.attempt, agents)? {
        Since::AsLeft => Ok(None),
        Since::Taken(other) if agents => Ok(Some(format!(
            "job {other} has worked in the directory since job {} did: say which version to test",
            from.job
        ))),
        Since::Used | Since::Taken(_) => {
            if plan.done > 0 {
                plan.done = 0;
                conn.execute(
                    "UPDATE jobs SET prompt = ?2 WHERE id = ?1",
                    params![i64_of(job.id), serde_json::to_string(&plan)?],
                )?;
            }
            Ok(None)
        }
    }
}

/// Where a setup is, as its node said last.
pub(crate) struct Progress {
    /// How many steps passed, from the first on.
    pub done: usize,
    /// The step that runs, from 0.
    at: Option<usize>,
    since_ms: i64,
}

pub(crate) fn progress(
    conn: &Connection,
    job: u64,
    attempt: u32,
) -> Result<Option<Progress>, Fail> {
    let latest: Option<(String, i64)> = conn
        .query_row(
            "SELECT payload_json, received_at_ms FROM steps
              WHERE job = ?1 AND attempt = ?2 AND kind = 'plan' ORDER BY seq DESC LIMIT 1",
            params![i64_of(job), attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((payload, since_ms)) = latest else {
        return Ok(None);
    };
    let Ok(StepPayload::Plan { entries }) = serde_json::from_str(&payload) else {
        return Ok(None);
    };
    Ok(Some(Progress {
        done: entries
            .iter()
            .take_while(|entry| entry.status == PlanEntryStatus::Completed)
            .count(),
        at: entries
            .iter()
            .position(|entry| entry.status == PlanEntryStatus::InProgress),
        since_ms,
    }))
}

/// The view of a job's setup.
pub(crate) fn view(conn: &Connection, setup: u64) -> Result<Option<SetupView>, Fail> {
    let Some(job) = store::job(conn, setup)? else {
        return Ok(None);
    };
    let Some(plan) = plan(&job) else {
        return Ok(None);
    };
    let (outcome, verdict): (Option<String>, Option<String>) = conn.query_row(
        "SELECT outcome, verdict FROM jobs WHERE id = ?1",
        [i64_of(setup)],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let progress = progress(conn, setup, job.attempts)?;
    let at = progress
        .as_ref()
        .map(|p| p.at.unwrap_or(p.done.saturating_sub(1)));
    Ok(Some(SetupView {
        job: JobId::new(setup),
        state: job.state,
        outcome: outcome.and_then(|s| parse_enum(&s)),
        verdict: verdict.and_then(|s| parse_enum(&s)),
        step: at.and_then(|at| u32::try_from(at + 1).ok()),
        steps: u32::try_from(plan.steps.len()).unwrap_or(u32::MAX),
        name: at
            .and_then(|at| plan.steps.get(at))
            .map(|step| step.name.clone()),
        step_since: progress.map(|p| ts(p.since_ms)),
        repairs: Vec::new(),
        repairing: false,
    }))
}

/// What the agent is told of the steps that passed before it started.
pub(crate) fn told(steps: &[SetupStep]) -> String {
    let mut text = String::from(
        "\n\n---\nThese steps ran in your working directory before you started, and all of them \
         passed. Do not run them again unless you change what they depend on:\n\n",
    );
    for step in steps {
        let place = match &step.dir {
            Some(dir) => format!(" (in `{dir}`)"),
            None => String::new(),
        };
        text.push_str(&format!(
            "- {}: `{}`{place}\n",
            step.name,
            step.command.join(" ")
        ));
    }
    text
}

/// [`told`] of the setup with this id.
pub(crate) fn told_of(conn: &Connection, setup: u64) -> Result<String, Fail> {
    Ok(store::job(conn, setup)?
        .as_ref()
        .and_then(plan)
        .map(|plan| told(&plan.steps))
        .unwrap_or_default())
}

/// Lets the jobs that wait for the setup `job`, which has just ended, start or ends them too.
pub(crate) fn ended(
    conn: &Connection,
    fx: &mut Effects,
    job: u64,
    outcome: Outcome,
    ending: &Ending,
    now: i64,
) -> Result<(), Fail> {
    // One that somebody stopped in the moment its last step passed is stopped all the same.
    let stopped: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM stop_requests WHERE job = ?1 AND reason_code = 'requested')",
        [i64_of(job)],
        |r| r.get(0),
    )?;
    let outcome = if stopped { Outcome::Stopped } else { outcome };
    if crate::repair::ended(conn, fx, job, outcome, ending, now)? {
        return Ok(());
    }
    for waiting in waiting_on(conn, job)? {
        if crate::repair::start(conn, fx, waiting, job, outcome, ending, now)? {
            continue;
        }
        let (outcome, ending) = match (outcome, ending.verdict) {
            (Outcome::Completed, Some(Verdict::Passed)) => {
                // Its directory is there and nowhere else.
                conn.execute(
                    "UPDATE jobs SET target_node =
                            (SELECT a.node FROM jobs s JOIN attempts a ON a.job = s.id AND a.attempt = s.attempts
                              WHERE s.id = ?2)
                      WHERE id = ?1",
                    params![i64_of(waiting), i64_of(job)],
                )?;
                fx.job(waiting);
                continue;
            }
            (Outcome::Completed, Some(_)) => {
                let how = ending.verdict_summary.as_deref().unwrap_or("a step failed");
                (
                    Outcome::Completed,
                    Ending {
                        verdict: Some(Verdict::Blocked),
                        verdict_summary: Some(format!(
                            "The agent was not started: its setup (job {job}) failed: {how}{}",
                            crate::repair::tried(conn, waiting)?
                        )),
                        error: None,
                    },
                )
            }
            (Outcome::Stopped, _) => (Outcome::Stopped, Ending::default()),
            (other, _) => {
                let why = match &ending.error {
                    Some(error) => format!(": {error}"),
                    None => String::new(),
                };
                (
                    Outcome::InfraError,
                    Ending {
                        error: Some(format!(
                            "the agent was not started: its setup (job {job}) ended as {}{why}",
                            enum_str(&other)
                        )),
                        ..Ending::default()
                    },
                )
            }
        };
        store::finish_job(conn, fx, waiting, outcome, &ending, now)?;
    }
    Ok(())
}

/// The setup of `job` that has not ended, or the agent that repairs what kept it from passing:
/// neither is of use once `job` is stopped.
pub(crate) fn unfinished(conn: &Connection, job: &JobCore) -> Result<Option<u64>, Fail> {
    if let Some(repair) = crate::repair::unfinished(conn, job.id)? {
        return Ok(Some(repair));
    }
    let Some(id) = job.setup else {
        return Ok(None);
    };
    Ok(store::job(conn, id)?
        .filter(|setup| setup.state != JobState::Finished)
        .map(|setup| setup.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(names: &[&str]) -> Vec<SetupStep> {
        names
            .iter()
            .map(|name| SetupStep {
                name: (*name).to_owned(),
                command: vec![(*name).to_owned()],
                dir: None,
            })
            .collect()
    }

    fn earlier(names: &[&str], done: usize) -> Earlier {
        Earlier {
            job: 1,
            steps: steps(names),
            timeout_s: None,
            passed: false,
            done,
            ran: None,
        }
    }

    #[test]
    fn a_setup_goes_on_at_the_first_step_that_has_not_passed_or_is_another() {
        let before = earlier(&["install", "build", "seed"], 2);
        assert_eq!(before.still_done(&steps(&["install", "build", "seed"])), 2);
        assert_eq!(
            before.still_done(&steps(&["install", "build 2", "seed"])),
            1
        );
        assert_eq!(before.still_done(&steps(&["other", "build", "seed"])), 0);
        // What was asked for runs at least in part.
        assert_eq!(before.still_done(&steps(&["install"])), 0);
        assert_eq!(before.still_done(&steps(&["install", "build"])), 1);
        assert_eq!(earlier(&["install"], 0).still_done(&steps(&["install"])), 0);
    }

    #[test]
    fn steps_that_name_places_need_a_node_that_knows_them() {
        let with = |part: &str| {
            let mut steps = steps(&["install", "unpack"]);
            steps[1].command.push(part.to_owned());
            names_places(&steps)
        };
        assert!(with("{files}/a.zip") && with("x={out}") && with("{out:12}/a"));
        assert!(!with("files") && !with("{ out }"));
    }

    #[test]
    fn the_agent_is_told_what_ran() {
        let mut list = steps(&["install"]);
        list[0].command = vec!["pnpm".into(), "install".into()];
        list[0].dir = Some("web".into());
        assert!(told(&list).ends_with("- install: `pnpm install` (in `web`)\n"));
    }
}
