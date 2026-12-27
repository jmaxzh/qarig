import { Descriptions, Typography } from '@douyinfe/semi-ui-19';
import type { JobUsage, TokenCounts } from '../api/types';
import { formatExactNumber, formatTokens } from '../lib/format';
import { t } from '../lib/i18n';
import { usageNote } from '../lib/jobs';
import styles from './UsageSummary.module.css';

function Tokens({ value }: { value: number }) {
  return <span title={t.usage.tokens(formatExactNumber(value))}>{formatTokens(value)}</span>;
}

/**
 * A job's token use over all attempts (api.md §3.2), and a line saying where the latest
 * attempt's counts come from and whether they were reconciled.
 */
export function UsageSummary({ tokens, model, usage }: { tokens: TokenCounts; model: string | null; usage: JobUsage }) {
  const data = [
    { key: t.usage.input, value: <Tokens value={tokens.inputUncached} /> },
    { key: t.usage.cacheRead, value: <Tokens value={tokens.cacheRead} /> },
    { key: t.usage.cacheWrite, value: <Tokens value={tokens.cacheWrite} /> },
    { key: t.usage.output, value: <Tokens value={tokens.output} /> },
    { key: t.usage.reasoning, value: tokens.reasoning === null ? '—' : <Tokens value={tokens.reasoning} /> },
    { key: t.usage.model, value: model ?? t.usage.defaultModel },
  ];
  const note = usageNote(usage);
  return (
    <>
      <Descriptions className={styles.usage} row size="small" data={data} />
      {note !== null && (
        <Typography.Text className={styles.note} type={note.mismatch ? 'warning' : 'tertiary'} size="small">
          {note.text}
        </Typography.Text>
      )}
    </>
  );
}
