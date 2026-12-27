import type { ReactNode } from 'react';
import { Badge, Button, Tooltip } from '@douyinfe/semi-ui-19';
import { IconMoonStroked, IconSunStroked } from '@douyinfe/semi-icons';
import type { ConnectionStatus } from '../api/client';
import type { BoardCounts, HubPause, StorageWarning } from '../api/types';
import { activeRunning, pauseNotice, storageNotice, type CountKind } from '../lib/board';
import { formatAgo, formatSpan } from '../lib/format';
import { t } from '../lib/i18n';
import type { ThemeMode } from '../hooks/useThemeMode';
import { STATUS_META } from './statusMeta';
import styles from './TopBar.module.css';

interface TopBarProps {
  counts: BoardCounts;
  quietAfterS: number;
  status: ConnectionStatus;
  /** Time since the last update, `null` before the first. */
  syncedAgoMs: number | null;
  /** Set while the hub assigns no new work to any node. */
  hubPaused: HubPause | null;
  /** Why the hub refuses files that nodes upload; empty while it takes them. */
  storageWarnings: readonly StorageWarning[];
  mock: boolean;
  theme: ThemeMode;
  followsSystem: boolean;
  onToggleTheme: () => void;
  onJump: (kind: CountKind) => void;
}

interface CountProps {
  kind: CountKind;
  icon: ReactNode;
  ink: string;
  value: number;
  label: string;
  hint: string;
  /** Emphasise when non-zero: these need a look. */
  alert?: 'warning' | 'danger';
  onJump: (kind: CountKind) => void;
}

function Count({ kind, icon, ink, value, label, hint, alert, onJump }: CountProps) {
  const active = value > 0;
  return (
    <Tooltip content={active ? t.topBar.clickToShow(hint) : hint} position="bottom">
      <button
        type="button"
        className={styles.count}
        data-alert={active && alert ? alert : undefined}
        data-zero={active ? undefined : true}
        aria-label={t.counted(value, label)}
        aria-disabled={!active}
        onClick={() => {
          if (active) onJump(kind);
        }}
      >
        <span className={styles.countIcon} style={{ color: active ? ink : undefined }} aria-hidden>
          {icon}
        </span>
        {t.topBar.count(<span className={styles.countValue}>{value}</span>, <span>{label}</span>)}
      </button>
    </Tooltip>
  );
}

function connectionText(status: ConnectionStatus, mock: boolean): { text: string; ok: boolean } {
  if (mock) return { text: t.topBar.demo, ok: true };
  switch (status) {
    case 'live':
      return { text: t.topBar.live, ok: true };
    case 'connecting':
      return { text: t.topBar.connecting, ok: false };
    case 'reconnecting':
      return { text: t.topBar.reconnecting, ok: false };
    case 'unauthorized':
      return { text: t.topBar.notSignedIn, ok: false };
  }
}

export function TopBar({
  counts,
  quietAfterS,
  status,
  syncedAgoMs,
  hubPaused,
  storageWarnings,
  mock,
  theme,
  followsSystem,
  onToggleTheme,
  onJump,
}: TopBarProps) {
  const connection = connectionText(status, mock);
  const live = connection.ok && status === 'live';
  const next = theme === 'dark' ? 'light' : 'dark';
  const paused = pauseNotice(hubPaused);
  const storage = storageNotice(storageWarnings);
  return (
    <header className={styles.bar}>
      <div className={styles.brand}>
        <span className={styles.name}>qarig</span>
        <span className={styles.live} aria-live="polite">
          <Badge dot type={live ? 'success' : 'warning'} className={styles.liveDot} />
          <span className={styles.liveText}>
            {connection.text}
            {syncedAgoMs !== null && <span className={styles.liveAge}> · {t.topBar.updated(formatAgo(syncedAgoMs))}</span>}
          </span>
        </span>
        {paused !== null && (
          <Tooltip
            content={t.topBar.pausedDetail}
            position="bottom"
          >
            <span className={styles.paused} role="status">
              {paused}
            </span>
          </Tooltip>
        )}
        {storage !== null && (
          <Tooltip
            content={t.topBar.storageDetail}
            position="bottom"
          >
            <span className={styles.paused} role="status">
              {storage}
            </span>
          </Tooltip>
        )}
      </div>
      <nav className={styles.counts} aria-label={t.topBar.counts}>
        <Count
          kind="running"
          icon={STATUS_META.running.icon}
          ink={STATUS_META.running.ink}
          value={activeRunning(counts)}
          label={t.topBar.running}
          hint={t.topBar.runningHint}
          onJump={onJump}
        />
        <Count
          kind="quiet"
          icon={STATUS_META.quiet.icon}
          ink={STATUS_META.quiet.ink}
          value={counts.quiet}
          label={t.topBar.stuck}
          alert="warning"
          hint={t.topBar.stuckHint(formatSpan(quietAfterS * 1_000))}
          onJump={onJump}
        />
        <Count
          kind="queued"
          icon={STATUS_META.queued.icon}
          ink={STATUS_META.queued.ink}
          value={counts.queued}
          label={t.topBar.queued}
          hint={t.topBar.queuedHint}
          onJump={onJump}
        />
        <Count
          kind="failedToday"
          icon={STATUS_META.errored.icon}
          ink={STATUS_META.errored.ink}
          value={counts.failedToday}
          label={t.topBar.failedToday}
          alert="danger"
          hint={t.topBar.failedTodayHint}
          onJump={onJump}
        />
      </nav>
      <Tooltip content={t.topBar.switchThemeHint(next, followsSystem)} position="bottomRight">
        <Button
          className={styles.themeToggle}
          theme="borderless"
          type="tertiary"
          icon={theme === 'dark' ? <IconSunStroked /> : <IconMoonStroked />}
          aria-label={t.topBar.switchTheme(next)}
          onClick={onToggleTheme}
        />
      </Tooltip>
    </header>
  );
}
