//! Whether somebody still needs what jobs left: the hub, which knows the jobs that wait, and the
//! files that are still to be sent back.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use qarig_platform::paths;
use qarig_protocol::ids::{AttemptNo, JobId, LeaseEpoch};
use qarig_protocol::node::limits::MAX_ASKED_ATTEMPTS;
use qarig_protocol::node::{RemovalVerdict, UsedBy};

use super::{Stays, keep};
use crate::context::Context;
use crate::db::DbError;
use crate::hubline::NoAnswer;
use crate::report;

/// An attempt that used a directory, as its launch record says.
#[derive(Debug, Clone)]
pub(super) struct Use {
    pub by: UsedBy,
    /// Whether it belongs to an earlier registration of the node: the hub of now never knew it.
    foreign: bool,
    working_dir: Option<PathBuf>,
}

impl Use {
    pub fn is_foreign(&self) -> bool {
        self.foreign
    }
}

/// The attempts whose agent or command may have started, oldest first.
pub(super) fn all_uses(ctx: &Context) -> Result<Vec<Use>, DbError> {
    ctx.store.with_conn(|conn| {
        conn.prepare(
            "SELECT job, attempt, lease_epoch, job_key, foreign_attempt, working_dir FROM launches
              WHERE accepted_at_ms IS NOT NULL ORDER BY lease_epoch",
        )?
        .query_map([], |row| {
            let number = |i: i64| u64::try_from(i).unwrap_or_default();
            Ok(Use {
                by: UsedBy {
                    job: JobId::new(number(row.get(0)?)),
                    attempt: AttemptNo::new(row.get(1)?),
                    lease_epoch: LeaseEpoch::new(number(row.get(2)?)),
                    job_key: row
                        .get::<_, Option<String>>(3)?
                        .and_then(|key| key.parse().ok()),
                },
                foreign: row.get(4)?,
                working_dir: row.get::<_, Option<String>>(5)?.map(PathBuf::from),
            })
        })?
        .collect()
    })
}

/// The attempts that worked in one of `dirs`, or are among `members`.
pub(super) fn uses_of(
    ctx: &Context,
    dirs: &[&Path],
    members: &[LeaseEpoch],
) -> Result<Vec<Use>, DbError> {
    let mut uses = all_uses(ctx)?;
    uses.retain(|used| {
        members.contains(&used.by.lease_epoch)
            || used
                .working_dir
                .as_ref()
                .is_some_and(|used| dirs.iter().any(|dir| paths::is_within(used, dir)))
    });
    Ok(uses)
}

/// What to do when the hub cannot vouch for a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Doubt {
    /// It stays; also when the hub is too old to be asked.
    Keeps,
    /// It stays, unless the hub is too old to be asked: then it goes as it did before.
    KeepsIfAsked,
    /// It goes when the hub does not know a job. It still has to answer.
    Goes,
}

/// Asks the hub whether `dirs`, which `uses` used, may go `age` after the last of them ended: by the
/// hub's clock too, since that of the node may have been wrong when it noted the end.
pub(super) async fn check_hub(
    ctx: &Context,
    dirs: &[&Path],
    uses: &[Use],
    age: i64,
    doubt: Doubt,
) -> Result<(), Stays> {
    let foreign = uses.iter().find(|used| used.foreign);
    let known: Vec<UsedBy> = uses
        .iter()
        .filter(|used| !used.foreign)
        .map(|used| used.by.clone())
        .collect();
    if known.len() > MAX_ASKED_ATTEMPTS {
        return Err(keep(format!(
            "{} jobs used it, more than the hub can be asked about at once",
            known.len()
        )));
    }
    let answer = match ctx.hub.ask_removal(known).await {
        Ok(answer) => answer,
        Err(NoAnswer::Older) if doubt != Doubt::Keeps => return Ok(()),
        Err(NoAnswer::Older) => {
            return Err(keep(
                "the hub is of an earlier version, which cannot say whether a job still needs it",
            ));
        }
        Err(NoAnswer::Away) => {
            return Err(keep(
                "the hub could not be asked whether a job still needs it",
            ));
        }
    };
    let job = answer
        .job
        .map_or_else(|| "a job".to_owned(), |job| format!("job {}", job.get()));
    match answer.verdict {
        RemovalVerdict::Free => {}
        RemovalVerdict::Needed => {
            return Err(keep(format!("{job} has not finished and goes on from it")));
        }
        RemovalVerdict::Unknown if doubt == Doubt::Goes => {}
        RemovalVerdict::Unknown => {
            return Err(keep(format!(
                "the hub has no record of {job}, which used it, so nobody can say who needs it"
            )));
        }
        _ => {
            return Err(keep("the hub cannot say yet whether a job still needs it"));
        }
    }
    let ended = answer.ended_ms_ago;
    if ended.is_some_and(|ago| i64::try_from(ago).is_ok_and(|ago| ago < age)) {
        return Err(Stays::InTime);
    }
    let own = dirs
        .iter()
        .map(|dir| paths::resolve(dir))
        .collect::<Result<Vec<_>, _>>()?;
    for named in &answer.directories {
        // One on another machine is none of these, and looking would connect to it.
        if report::names_another_machine(Path::new(named)) {
            continue;
        }
        let resolved = match paths::resolve(Path::new(named)) {
            Ok(resolved) => resolved,
            // No path of this system, or one with `..`, or on a drive that is not there: no job
            // starts there on this node.
            Err(e) if matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::NotFound) => continue,
            Err(e) => return Err(e.into()),
        };
        if own.iter().any(|own| paths::overlaps(&resolved, own)) {
            return Err(keep(format!(
                "a job that has not finished is to work in `{named}`"
            )));
        }
    }
    if let Some(foreign) = foreign.filter(|_| doubt != Doubt::Goes) {
        return Err(keep(format!(
            "job {} of an earlier registration of this node used it, so nobody can say who needs it",
            foreign.by.job.get()
        )));
    }
    Ok(())
}

/// Whether everything `uses` were to send back has arrived, or was never there.
pub(super) fn check_sent_back(ctx: &Context, uses: &[Use]) -> Result<(), Stays> {
    for used in uses {
        let epoch = crate::store::epoch_i64(used.by.lease_epoch);
        let (undone, missed, on_the_way): (bool, bool, bool) = ctx.store.with_conn(|conn| {
            conn.query_row(
                // One that never started made nothing.
                "SELECT EXISTS (SELECT 1 FROM saves s JOIN launches l ON l.lease_epoch = s.lease_epoch
                                 WHERE s.lease_epoch = ?1 AND s.done = 0
                                   AND coalesce(l.process_end, '') <> 'not_started'),
                        EXISTS (SELECT 1 FROM saves WHERE lease_epoch = ?1 AND missed = 1),
                        EXISTS (SELECT 1 FROM evidence
                                 WHERE lease_epoch = ?1 AND saved = 1 AND uploaded = 0)",
                [epoch],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
        })?;
        let job = used.by.job.get();
        if undone || on_the_way {
            return Err(keep(format!(
                "the hub has not got the files job {job} was to send back"
            )));
        }
        if missed {
            return Err(keep(format!(
                "a file job {job} was to send back may be there without having been sent"
            )));
        }
    }
    Ok(())
}
