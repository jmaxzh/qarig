import { Button } from '@douyinfe/semi-ui-19';
import { IconGridView } from '@douyinfe/semi-icons';
import type { Dispatcher, JobView, TaskCounts, TaskId, TaskView } from '../api/types';
import { formatStarted } from '../lib/format';
import { t } from '../lib/i18n';
import { JobSegments } from './JobSegments';
import { STATUS_META, VERDICT_META, type StateMeta } from './statusMeta';
import styles from './TaskSectionHeader.module.css';

interface CallOut {
  key: Exclude<keyof typeof t.taskHeader, 'dispatcher' | 'started' | 'allRounds' | 'finished'>;
  meta: StateMeta;
  count: (counts: TaskCounts) => number;
}

const ERROR_OUTCOMES = ['agent_error', 'infra_error', 'quota_exhausted', 'timeout'] as const;

/** Counts worth calling out in a task header, in order of urgency. They cover all of the task's jobs. */
const CALL_OUTS: CallOut[] = [
  { key: 'failed', meta: VERDICT_META.failed, count: (c) => c.byVerdict.failed ?? 0 },
  {
    key: 'errored',
    meta: STATUS_META.errored,
    count: (c) => ERROR_OUTCOMES.reduce((sum, outcome) => sum + (c.byOutcome[outcome] ?? 0), 0),
  },
  { key: 'lost', meta: STATUS_META.lost, count: (c) => c.byOutcome.lost ?? 0 },
  { key: 'quiet', meta: STATUS_META.quiet, count: (c) => c.quiet },
  { key: 'blocked', meta: VERDICT_META.blocked, count: (c) => c.byVerdict.blocked ?? 0 },
  { key: 'running', meta: STATUS_META.running, count: (c) => Math.max(0, c.active - c.quiet) },
  { key: 'queued', meta: STATUS_META.queued, count: (c) => c.queued },
];

/** Who created a task, for people. */
function dispatcherLabel(dispatcher: Dispatcher | null): string {
  const labels = t.taskHeader.dispatcher;
  return dispatcher === null ? labels.api : (labels[dispatcher.kind] ?? labels.api);
}

interface TaskSectionHeaderProps {
  task: TaskView;
  /** The jobs the table lists for this task. */
  jobs: readonly JobView[];
  now: number;
  highlighted: boolean;
  /** Shows every check of the task in every round. */
  onShowRounds: (id: TaskId) => void;
}

export function TaskSectionHeader({ task, jobs, now, highlighted, onShowRounds }: TaskSectionHeaderProps) {
  const callOuts = CALL_OUTS.map((callOut) => ({ ...callOut, value: callOut.count(task.counts) })).filter(
    (callOut) => callOut.value > 0,
  );
  const title = task.title ?? task.id;
  return (
    <div className={styles.header} data-task-id={task.id} data-highlighted={highlighted || undefined}>
      <div className={styles.main}>
        <span className={styles.title} title={title}>
          {title}
        </span>
        <span className={styles.meta}>
          {dispatcherLabel(task.dispatcher)} · {t.taskHeader.started(formatStarted(task.createdAt, now))}
        </span>
      </div>
      <div className={styles.side}>
        {callOuts.length > 0 && (
          <span className={styles.counts}>
            {callOuts.map((callOut) => (
              <span key={callOut.key} className={styles.count}>
                <span className={styles.countIcon} style={{ color: callOut.meta.ink }} aria-hidden>
                  {callOut.meta.icon}
                </span>
                {t.counted(callOut.value, t.taskHeader[callOut.key])}
              </span>
            ))}
          </span>
        )}
        {jobs.some((job) => job.checks !== null) && (
          <Button
            size="small"
            theme="borderless"
            icon={<IconGridView />}
            onClick={(event) => {
              // The header around it opens and closes the group.
              event.stopPropagation();
              onShowRounds(task.id);
            }}
          >
            {t.taskHeader.allRounds}
          </Button>
        )}
        <JobSegments jobs={jobs} counts={task.counts} />
      </div>
    </div>
  );
}
