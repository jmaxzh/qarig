//! Devices that stay with a series of commands between two of them (ADR 0042).
//!
//! A lease belongs to an attempt and goes with it, so without a hold somebody else's job could
//! take the screen while the caller reads what the last command printed. A hold belongs to the
//! series: jobs of the series pass, others wait. It goes [`HOLD_MS`] after the last job of the
//! series ended, or when it is released. A job that only waits in the queue does not keep it: it
//! may wait for something else for hours.
//!
//! As long as the hold lasts, the node also keeps open what the commands of the series left
//! running (ADR 0044).

use std::collections::BTreeMap;

use qarig_protocol::api::HoldView;
use qarig_protocol::ids::{JobId, ResourceName};
use qarig_protocol::node::{HubFrame, KeepRunning, LetGo};
use rusqlite::{Connection, params};

use crate::core::{Effects, Fail};
use crate::store::{self, JobCore};
use crate::util::{i64_of, ts, u64_of};

/// How long after the last job of a series its devices stay with it.
const HOLD_MS: i64 = 15 * 60 * 1000;

/// Whether the job `h.job` runs.
const RUNS: &str =
    "EXISTS (SELECT 1 FROM jobs j WHERE j.id = h.job AND j.state NOT IN ('finished', 'queued'))";

/// Who holds a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Holder {
    pub series: u64,
    pub job: u64,
}

/// Every hold: node, device and holder.
pub(crate) fn all(conn: &Connection) -> Result<Vec<(String, String, Holder)>, Fail> {
    let mut stmt = conn.prepare_cached("SELECT node, resource, series, job FROM holds")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            Holder {
                series: u64_of(r.get(2)?),
                job: u64_of(r.get(3)?),
            },
        ))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// A job was given to `node`: its devices stay with its series if it says so, and a hold the
/// series has already goes on.
pub(crate) fn assigned(conn: &Connection, job: &JobCore, node: &str, now: i64) -> Result<(), Fail> {
    if job.hold {
        for resource in &job.requires().resources {
            conn.execute(
                "INSERT INTO holds (node, resource, series, job, expires_at_ms) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (node, resource) DO UPDATE
                    SET series = excluded.series, job = excluded.job, expires_at_ms = excluded.expires_at_ms",
                params![node, resource.as_str(), i64_of(job.series), i64_of(job.id), now + HOLD_MS],
            )?;
        }
    }
    conn.execute(
        "UPDATE holds SET job = ?3, expires_at_ms = ?4 WHERE node = ?1 AND series = ?2",
        params![node, i64_of(job.series), i64_of(job.id), now + HOLD_MS],
    )?;
    Ok(())
}

/// What a command's node is told: what it leaves running stays open while its series has a hold.
pub(crate) fn keep(conn: &Connection, job: &JobCore) -> Result<Option<KeepRunning>, Fail> {
    if !job.is_command() || crate::setup::is(job) {
        return Ok(None);
    }
    let held: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM holds WHERE series = ?1)",
        [i64_of(job.series)],
        |r| r.get(0),
    )?;
    Ok(held.then(|| KeepRunning {
        series: JobId::new(job.series),
        for_s: u32::try_from(HOLD_MS / 1000).unwrap_or(u32::MAX),
    }))
}

/// The latest job of a series ended: the time runs from now. One that was cancelled in the queue
/// never was the latest.
pub(crate) fn job_ended(
    conn: &Connection,
    fx: &mut Effects,
    job: u64,
    now: i64,
) -> Result<(), Fail> {
    let mut stmt =
        conn.prepare_cached("UPDATE holds SET expires_at_ms = ?2 WHERE job = ?1 RETURNING node")?;
    let nodes = stmt.query_map(params![i64_of(job), now + HOLD_MS], |r| r.get(0))?;
    for node in nodes {
        fx.nodes.insert(node?);
    }
    Ok(())
}

/// Lets go of what nobody came back for.
pub(crate) fn expire(conn: &Connection, fx: &mut Effects, now: i64) -> Result<(), Fail> {
    let mut stmt = conn.prepare_cached(&format!(
        "DELETE FROM holds AS h WHERE h.expires_at_ms <= ?1 AND NOT {RUNS} RETURNING node, job, series"
    ))?;
    let gone = stmt.query_map([now], gone)?;
    freed(fx, gone.collect::<Result<_, _>>()?);
    Ok(())
}

/// `POST /api/v1/jobs/{job}/release`: the devices are free for others. A job of the series that runs
/// keeps its own until it ends. Returns whether there was anything to let go.
pub(crate) fn release(conn: &Connection, fx: &mut Effects, job: u64) -> Result<bool, Fail> {
    let series = store::job(conn, job)?
        .ok_or_else(|| Fail::not_found("job", job))?
        .series;
    // What goes on from here does not take them again.
    conn.execute(
        "UPDATE jobs SET hold = 0 WHERE coalesce(series, id) = ?1",
        [i64_of(series)],
    )?;
    let mut stmt =
        conn.prepare("DELETE FROM holds WHERE series = ?1 RETURNING node, job, series")?;
    let gone: Vec<Gone> = stmt
        .query_map([i64_of(series)], gone)?
        .collect::<Result<_, _>>()?;
    let any = !gone.is_empty();
    freed(fx, gone);
    fx.job(job);
    Ok(any)
}

/// A hold that is over.
struct Gone {
    node: String,
    job: u64,
    series: u64,
}

fn gone(r: &rusqlite::Row<'_>) -> rusqlite::Result<Gone> {
    Ok(Gone {
        node: r.get(0)?,
        job: u64_of(r.get(1)?),
        series: u64_of(r.get(2)?),
    })
}

fn freed(fx: &mut Effects, gone: Vec<Gone>) {
    for Gone { node, job, series } in gone {
        // Before whoever gets the device now. A node that is not there ends them by itself.
        fx.send(
            &node,
            HubFrame::LetGo(LetGo {
                series: JobId::new(series),
            }),
        );
        fx.nodes.insert(node);
        fx.job(job);
        fx.kick = true;
    }
}

/// What stays with the series of `job` after it, if it is the latest one of it.
pub(crate) fn view(conn: &Connection, job: u64) -> Result<Option<HoldView>, Fail> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT h.resource, h.expires_at_ms, {RUNS} FROM holds h WHERE h.job = ?1 ORDER BY h.resource"
    ))?;
    let rows: Vec<(String, i64, bool)> = stmt
        .query_map([i64_of(job)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let Some((_, at, runs)) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(HoldView {
        until: (!runs).then(|| ts(*at)),
        resources: rows
            .iter()
            .map(|(resource, ..)| ResourceName::new(resource.clone()))
            .collect(),
    }))
}

/// The devices of `node` that are held: by which job, and until when if it has ended.
pub(crate) fn of_node(
    conn: &Connection,
    node: &str,
) -> Result<BTreeMap<String, (JobId, Option<i64>)>, Fail> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT h.resource, h.job, h.expires_at_ms, {RUNS} FROM holds h WHERE h.node = ?1"
    ))?;
    let rows = stmt.query_map([node], |r| {
        let runs: bool = r.get(3)?;
        let at: i64 = r.get(2)?;
        let until = (!runs).then_some(at);
        Ok((r.get(0)?, (JobId::new(u64_of(r.get(1)?)), until)))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}
