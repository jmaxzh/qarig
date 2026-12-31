import type { JobUsage, JobView, Outcome, SetupView, Verdict } from '../api/types';
import { firstLine, formatBytes, formatClock, formatStarted } from './format';
import { t } from './i18n';

/**
 * What the status column shows (architecture §12): the outcome of a finished job, or
 * where an unfinished one is. `asking` is a running job whose agent waits for an answer,
 * `quiet` one the hub flagged as quiet: it may be stuck. The verdict has its own column.
 */
export type DisplayStatus = 'asking' | 'queued' | 'running' | 'quiet' | 'done' | 'errored' | 'stopped' | 'lost';

/**
 * An outcome for people; `Errored` jobs show theirs in the status tooltip. Outcomes of
 * later hub versions this board does not know are shown as they are.
 */
export const outcomeLabel = (outcome: Outcome): string => t.outcome[outcome] ?? outcome;

export const isUnfinished = (job: JobView): boolean => job.state !== 'finished';

function outcomeStatus(outcome: Outcome | null): DisplayStatus {
  switch (outcome) {
    case 'completed':
      return 'done';
    case 'stopped':
      return 'stopped';
    case 'lost':
      return 'lost';
    default:
      // `agent_error`, `infra_error`, `quota_exhausted`, `timeout`, and outcomes of later
      // hub versions this board does not know.
      return 'errored';
  }
}

export function displayStatus(job: JobView): DisplayStatus {
  switch (job.state) {
    case 'queued':
      return 'queued';
    case 'running':
      if (job.question !== null) return 'asking';
      return job.quietSince === null ? 'running' : 'quiet';
    case 'assigned':
    case 'stopping':
      return 'running';
    case 'finished':
      return outcomeStatus(job.outcome);
    default:
      return 'running';
  }
}

/** The verdict to show: with results changed afterwards, if any were. */
export const shownVerdict = (job: JobView): Verdict | null => job.checks?.verdict ?? job.verdict;

/**
 * Whether a finished job counts as failed for the top bar and for sorting tasks: an
 * outcome other than `completed` and `stopped`, or the verdict `failed` (api.md §5).
 */
export function isFailure(job: JobView): boolean {
  if (job.state !== 'finished') return false;
  if (shownVerdict(job) === 'failed') return true;
  return job.outcome !== null && job.outcome !== 'completed' && job.outcome !== 'stopped';
}

/** Whether the board offers `stop` (the job is placed or running) or `cancel` (still queued). */
export function jobAction(job: JobView): 'stop' | 'cancel' | null {
  switch (job.state) {
    case 'queued':
      return 'cancel';
    case 'assigned':
    case 'running':
      return 'stop';
    default:
      return null;
  }
}

/**
 * How long a quiet job has been silent: the hub flags it after `quietAfterS` without
 * activity, and `quietSince` (hub clock) is when it did.
 */
export function quietForMs(job: JobView, now: number, quietAfterS: number): number {
  if (job.state !== 'running' || job.quietSince === null) return 0;
  return Math.max(0, now - Date.parse(job.quietSince)) + quietAfterS * 1_000;
}

/** Whether the elapsed column shows waiting time rather than run time. */
export const isWaiting = (job: JobView): boolean =>
  job.state === 'queued' || (job.state === 'assigned' && job.startedAt === null);

/**
 * Run time for started jobs, waiting time for queued ones, `null` when unknown.
 * `durationMs` is node time as of the latest update, received at `receivedAt` (board
 * clock); while the job runs the board adds the time since then. Queued jobs count from
 * `queuedAt`, which is hub time and comparable with the board clock.
 */
export function elapsedMs(job: JobView, now: number, receivedAt: number): number | null {
  if (isWaiting(job)) return Math.max(0, now - Date.parse(job.queuedAt));
  if (job.state === 'finished') return job.durationMs;
  if (job.durationMs !== null) return job.durationMs + Math.max(0, now - receivedAt);
  return job.startedAt === null ? null : Math.max(0, now - Date.parse(job.startedAt));
}

/** All tokens of a job (input, cache reads and writes, output), or `null` before any usage. */
export function totalTokens(job: JobView): number | null {
  const t = job.tokens;
  return t === null ? null : t.inputUncached + t.cacheRead + t.cacheWrite + t.output;
}

export interface Activity {
  text: string;
  tone: 'default' | 'muted' | 'danger';
}

/** Where the steps before a job's agent are, for example "Setting up: build (step 2 of 3)". */
export function setupText(setup: SetupView): string {
  const { step, name, steps } = setup;
  if (setup.repairing && name !== null) return t.activity.repairing(name);
  return step === null || name === null ? t.activity.setupStarting : t.activity.setupStep(name, step, steps);
}

/** The title of a job; the hub names the setup of a job, and what repairs it, after it. */
export function jobTitle(job: Pick<JobView, 'title' | 'setupFor' | 'repairFor'>): string {
  if (job.repairFor !== null) return t.activity.repairTitle(job.title.replace(/ \(repair\)$/, ''));
  return job.setupFor === null ? job.title : t.activity.setupTitle(job.title.replace(/ \(setup\)$/, ''));
}

export function waitingText({ waitingFor: wait, setup }: Pick<JobView, 'waitingFor' | 'setup'>): string {
  const text = t.activity;
  if (wait === null) return text.waitingNode;
  switch (wait.reason) {
    case 'resource':
      return text.waitingResource(wait.resource, wait.node, wait.heldBy);
    case 'capacity':
      return text.waitingSlot(wait.node);
    case 'quota':
      return text.waitingQuota(wait.node, wait.resetsAt === null ? null : formatStarted(wait.resetsAt, Date.now()));
    case 'screen_locked':
      return text.screenLocked(wait.node);
    case 'logged_out':
      return text.loggedOut(wait.node);
    case 'disk_low':
      return wait.room === null
        ? text.diskLow(wait.node)
        : text.noRoom(wait.node, formatBytes(wait.room.neededBytes), formatBytes(wait.room.freeBytes));
    case 'room':
      return text.roomKept(wait.node, wait.heldBy);
    case 'draining':
      return text.draining(wait.node);
    case 'setup':
      return setup === null ? text.setupStarting : setupText(setup);
    case 'series':
      return text.waitingSeries(wait.heldBy);
    case 'machine_reserved':
      return text.machineReserved(wait.node, wait.heldBy);
    case 'machine_busy':
      return text.machineBusy(wait.node, wait.heldBy);
    case 'node_offline':
      return text.nodeOffline(wait.node);
    case 'rejected':
      // No trigger is promised: after repeated temporary rejections the hub waits up to
      // 10 minutes whatever the node reports, and `waitingFor` does not say until when
      // (api.md §3.2).
      return text.rejected(wait.node);
    default:
      return text.waiting;
  }
}

/** What `texts` says for `key`; keys it does not have are shown as they are. */
const lookup = (texts: Readonly<Record<string, string>>, key: string): string =>
  Object.hasOwn(texts, key) ? (texts[key] ?? key) : key;

/** Who asked for a stop, for people: the board's own requests are the viewer's. */
export function stopRequester(requestedBy: string): string {
  return lookup(t.requester, requestedBy);
}

/** An event of a job's log for people, such as `turn_started`. */
export const lifecycleText = (event: string): string => lookup(t.lifecycle, event);

/** The single "now doing" line: what an unfinished job is doing, or what came out of a finished one. */
export function currentActivity(job: JobView): Activity {
  const u = job.untrusted;
  switch (job.state) {
    case 'queued':
      return { text: waitingText(job), tone: 'muted' };
    case 'assigned':
      return { text: t.activity.starting(job.node), tone: 'muted' };
    case 'stopping': {
      const who = job.stop === null ? null : stopRequester(job.stop.requestedBy);
      return { text: t.activity.stopping(who), tone: 'muted' };
    }
    case 'running':
      if (job.question !== null) return { text: firstLine(job.question.untrustedText), tone: 'default' };
      if (u.nowDoing === null) return { text: t.activity.starting(null), tone: 'muted' };
      // The latest step's text; for a lifecycle step, the name of its event.
      return { text: lifecycleText(u.nowDoing), tone: 'default' };
    default:
      break;
  }
  const status = displayStatus(job);
  if (status === 'stopped') {
    const who = job.stop === null ? null : stopRequester(job.stop.requestedBy);
    const when = job.finishedAt === null ? null : formatClock(job.finishedAt);
    return { text: t.activity.stopped(who, when), tone: 'muted' };
  }
  if (status === 'lost') {
    // The hub gives a reason when it is not the node being offline.
    if (u.error !== null) return { text: firstLine(u.error), tone: 'muted' };
    const later = job.nodeOutcome === null ? null : outcomeLabel(job.nodeOutcome);
    return { text: t.activity.lost(job.node, later), tone: 'muted' };
  }
  if (status === 'errored' && u.error !== null) return { text: firstLine(u.error), tone: 'danger' };
  if (u.verdictSummary !== null) return { text: firstLine(u.verdictSummary), tone: 'default' };
  if (u.finalMessage !== null && firstLine(u.finalMessage) !== '') {
    return { text: firstLine(u.finalMessage), tone: 'default' };
  }
  if (status === 'errored') {
    return { text: job.outcome === null ? t.activity.errored : (t.outcome[job.outcome] ?? t.activity.errored), tone: 'danger' };
  }
  return { text: t.activity.noConclusion, tone: 'muted' };
}

/** What the job drawer says about a job's token counts. */
export interface UsageNote {
  text: string;
  /** The per-request records do not add up to the totals, or some were lost. */
  mismatch: boolean;
}

/**
 * Where the latest attempt's token counts come from and whether they were reconciled
 * (api.md §3.2, data-model.md §4): per-request records or cumulative totals only, and
 * whether the records add up to the totals. `null` when no usage arrived.
 */
export function usageNote(usage: JobUsage): UsageNote | null {
  let source: string;
  switch (usage.source) {
    case 'per_request':
      source = t.usage.perRequest;
      break;
    case 'totals_only':
      source = t.usage.totalsOnly;
      break;
    default:
      // `none`, and sources of later hub versions this board does not know.
      return null;
  }
  if (usage.reconciled === true) return { text: `${source} · ${t.usage.reconciled}`, mismatch: false };
  if (usage.reconciled === false) return { text: `${source} · ${t.usage.mismatch}`, mismatch: true };
  return { text: `${source} · ${t.usage.notReconciled}`, mismatch: false };
}
