import type { Verdict } from '../api/types';
import { t } from '../lib/i18n';
import { VERDICT_META } from './statusMeta';
import styles from './VerdictLabel.module.css';

/** The verdict column: the agent's own report, independent of the outcome. */
export function VerdictLabel({ verdict }: { verdict: Verdict | null }) {
  if (verdict === null) {
    return (
      <span className={styles.none} aria-label={t.noVerdict}>
        —
      </span>
    );
  }
  const meta = VERDICT_META[verdict];
  return (
    <span className={styles.verdict}>
      <span className={styles.icon} style={{ color: meta.ink }} aria-hidden>
        {meta.icon}
      </span>
      {t.verdict[verdict]}
    </span>
  );
}
