import type { CheckStatus, CheckView, JobReport, LocalChanges, TaskReport } from '../api/types';
import { t } from './i18n';

/** Where a check stands: a changed result before the agent's own; `null` without one. */
export const statusOf = (check: CheckView): CheckStatus | null => check.review?.status ?? check.status;

/** Failed, but the old version fails too: listed, not held against the change. Only the agent's own result says so. */
export const failedBefore = (check: CheckView): boolean =>
  check.review === null && check.status === 'failed' && check.baseline === 'failed';

export type CheckState = CheckStatus | 'failed_before' | 'partly' | 'none';

export function stateOf(check: CheckView): CheckState {
  if (failedBefore(check)) return 'failed_before';
  // Not all of it was tried. Whoever changed the result looked at that as well.
  if (check.review === null && check.status === 'passed' && check.partly) return 'partly';
  return statusOf(check) ?? 'none';
}

/** The counts of a report in words: only those that are not zero. */
export function countsText(report: JobReport): string {
  const c = report.counts;
  const finished = report.state === 'finished';
  const parts: [number, string][] = [
    [c.passed, t.checks.state.passed],
    [c.partly, t.checks.state.partly],
    [c.failed, t.checks.state.failed],
    [c.failedBefore, t.checks.state.failed_before],
    [c.blocked, t.checks.state.blocked],
    [c.notTested, t.checks.state.not_tested],
    [finished ? 0 : c.total - c.reported, t.checks.toGo],
  ];
  const text = parts.filter(([n]) => n > 0).map(([n, what]) => t.counted(n, what));
  return [...(finished ? [] : [t.checks.tested(c.reported, c.total)]), ...text].join(' · ');
}

export interface RoundRow {
  id: string;
  title: string;
  /** The check in each job of the report, in their order; `null` where the job did not have it. */
  cells: (CheckView | null)[];
}

/**
 * Every check of a task and how it did in each job. Two checks are the same when id and title are
 * the same: ids are often given out anew in every round.
 */
export function roundRows(report: TaskReport): RoundRow[] {
  const rows = new Map<string, RoundRow>();
  report.jobs.forEach((job, column) => {
    for (const check of job.checks) {
      const key = JSON.stringify([check.id, check.title]);
      const row = rows.get(key) ?? { id: check.id, title: check.title, cells: report.jobs.map(() => null) };
      row.cells[column] = check;
      rows.set(key, row);
    }
  });
  return [...rows.values()];
}

export const shortCommit = (commit: string): string => commit.slice(0, 7);

/**
 * The version a job tested, for people: the commit, or the one that was checked out on the
 * dispatching machine and how many files were changed there. The commit made of those changes is
 * in no repository anybody knows.
 */
export function versionText(commit: string | null, local: LocalChanges | null): string | null {
  if (local === null || local.changedCount === 0) return commit === null ? null : shortCommit(commit);
  return t.checks.changedFiles(shortCommit(local.base), local.changedCount);
}
