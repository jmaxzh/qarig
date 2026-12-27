import { Tag, Tooltip } from '@douyinfe/semi-ui-19';
import type { JobView } from '../api/types';
import { displayStatus, outcomeLabel, quietForMs } from '../lib/jobs';
import { formatSpan, formatSpanShort } from '../lib/format';
import { t } from '../lib/i18n';
import { STATUS_META } from './statusMeta';
import styles from './StatusTag.module.css';

interface StatusTagProps {
  job: JobView;
  now: number;
  quietAfterS: number;
}

function hint(job: JobView, now: number, quietAfterS: number): string | null {
  switch (displayStatus(job)) {
    case 'quiet':
      return t.statusHint.quiet(formatSpan(quietForMs(job, now, quietAfterS)));
    case 'errored':
      return job.outcome === null ? null : outcomeLabel(job.outcome);
    case 'lost':
      return job.nodeOutcome === null
        ? t.statusHint.lost
        : t.statusHint.lostReported(outcomeLabel(job.nodeOutcome));
    case 'running':
      if (job.state === 'assigned') return t.statusHint.starting;
      if (job.state === 'stopping') return t.statusHint.stopping;
      return null;
    default:
      return null;
  }
}

/** The status column: where a job is, or how it ended (its outcome). */
export function StatusTag({ job, now, quietAfterS }: StatusTagProps) {
  const status = displayStatus(job);
  const meta = STATUS_META[status];
  const label = status === 'quiet' ? t.quietFor(formatSpanShort(quietForMs(job, now, quietAfterS))) : t.status[status];
  const tag = (
    <Tag className={styles.tag} color={meta.color} type="light" prefixIcon={meta.icon}>
      {label}
    </Tag>
  );
  const text = hint(job, now, quietAfterS);
  if (text === null) return tag;
  return (
    <Tooltip content={text} position="topLeft">
      {tag}
    </Tooltip>
  );
}
