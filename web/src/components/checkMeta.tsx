import type { ReactNode } from 'react';
import { IconAlertTriangle, IconClear, IconClock, IconMinusCircleStroked, IconTickCircle } from '@douyinfe/semi-icons';
import type { CheckState } from '../lib/checks';

/** How a check's state looks; `t.checks.state` names it. */
export interface CheckMeta {
  icon: ReactNode;
  /** CSS colour of the icon. */
  ink: string;
}

export const CHECK_META: Record<CheckState, CheckMeta> = {
  passed: { icon: <IconTickCircle />, ink: 'var(--semi-color-success)' },
  partly: { icon: <IconAlertTriangle />, ink: 'var(--semi-color-warning)' },
  failed: { icon: <IconClear />, ink: 'var(--semi-color-danger)' },
  failed_before: { icon: <IconClear />, ink: 'var(--semi-color-text-3)' },
  blocked: { icon: <IconAlertTriangle />, ink: 'var(--semi-color-warning)' },
  not_tested: { icon: <IconMinusCircleStroked />, ink: 'var(--semi-color-text-3)' },
  none: { icon: <IconClock />, ink: 'var(--semi-color-text-3)' },
};
