import { Badge, Progress, Tag, Tooltip } from '@douyinfe/semi-ui-19';
import { IconLock, IconUnlock } from '@douyinfe/semi-icons';
import type { JobId, JobView, NodeView, RateLimitSnapshot } from '../api/types';
import { nodeBadges, runtimeLabel, runtimeSummary } from '../lib/board';
import { displayStatus } from '../lib/jobs';
import { formatAgo, formatBytes, formatClock } from '../lib/format';
import { t } from '../lib/i18n';
import { jobHref } from '../lib/url';
import { NodeLabel } from './NodeLabel';
import styles from './NodesPanel.module.css';

interface NodesPanelProps {
  nodes: readonly NodeView[];
  jobs: Iterable<JobView>;
  now: number;
  onOpenJob: (id: JobId) => void;
}

function quotaColor(percent: number): string {
  if (percent >= 90) return 'var(--semi-color-danger)';
  if (percent >= 75) return 'var(--semi-color-warning)';
  return 'var(--semi-color-primary)';
}

function Quota({ limit }: { limit: RateLimitSnapshot }) {
  if (limit.usedPercent === null) return null;
  const percent = Math.round(limit.usedPercent);
  const name = t.nodes.quotaWindow(runtimeLabel(limit.runtime), limit.windowMinutes);
  return (
    <div className={styles.quota}>
      <div className={styles.quotaText}>
        <span className={styles.quotaName}>{name}</span>
        <span className={styles.quotaValue}>
          <strong>{percent}%</strong>
          {limit.resetsAt !== null && <> · {t.nodes.resets(formatClock(limit.resetsAt))}</>}
        </span>
      </div>
      <Progress
        percent={percent}
        stroke={quotaColor(percent)}
        size="small"
        aria-label={t.nodes.quotaUsed(name, percent)}
        className={styles.quotaBar}
      />
    </div>
  );
}

function NodeItem({
  node,
  quiet,
  now,
  onOpenJob,
}: {
  node: NodeView;
  quiet: number;
  now: number;
  onOpenJob: (id: JobId) => void;
}) {
  const seen = node.lastSeenAt === null ? null : formatAgo(now - Date.parse(node.lastSeenAt));

  return (
    <li className={styles.node}>
      <div className={styles.head}>
        <Tooltip content={node.online ? t.nodes.online(seen) : t.nodes.offline(seen)}>
          <Badge dot type={node.online ? 'success' : 'tertiary'} className={styles.dot} />
        </Tooltip>
        <NodeLabel name={node.name} />
        {nodeBadges(node, now).map(({ text, color, detail }) => {
          const tag = (
            <Tag key={text} size="small" color={color} type="light">
              {text}
            </Tag>
          );
          return detail === null ? (
            tag
          ) : (
            <Tooltip key={text} content={detail}>
              {tag}
            </Tooltip>
          );
        })}
        <span className={styles.load}>
          {quiet > 0 && <span className={styles.quiet}>{t.counted(quiet, t.taskHeader.quiet)} · </span>}
          {node.running > 0 ? (
            <span>{t.nodes.running(<strong>{node.running}</strong>, node.maxParallel)}</span>
          ) : (
            <span className={styles.idle}>{t.nodes.idle}</span>
          )}
        </span>
      </div>
      <div className={styles.meta}>
        {node.os ?? node.platform ?? t.nodes.unknownSystem}
        {` · ${node.local ? t.nodes.thisMachine : t.nodes.priority(node.priority)}`}
      </div>
      {node.storage !== null && node.storage.freeBytes !== null && (
        <div className={node.storage.low ? `${styles.meta} ${styles.loggedOut}` : styles.meta} title={node.storage.root}>
          {t.nodes.disk(
            formatBytes(node.storage.freeBytes),
            node.storage.reservedBytes === 0 ? null : formatBytes(node.storage.reservedBytes),
            formatBytes(node.storage.usedBytes),
          )}
        </div>
      )}
      {node.runtimes.some((runtime) => runtime.installed) && (
        <div className={styles.resources}>
          {node.runtimes
            .filter((runtime) => runtime.installed)
            .map((runtime) => (
              <span
                key={runtime.runtime}
                className={runtime.loggedIn === false ? styles.loggedOut : styles.resource}
              >
                {runtimeSummary(runtime)}
              </span>
            ))}
        </div>
      )}
      {node.resources.length > 0 && (
        <div className={styles.resources}>
          {node.resources.map((resource) =>
            resource.heldBy === null ? (
              <span key={resource.name} className={styles.resource}>
                <IconUnlock className={styles.resourceIcon} />
                {resource.name} ·{' '}
                {resource.locked ? t.nodes.resourceLocked : (t.nodes.resourceState[resource.state] ?? resource.state)}
              </span>
            ) : (
              <span key={resource.name} className={`${styles.resource} ${styles.held}`}>
                <IconLock className={styles.resourceIcon} />
                <span>
                  {resource.name} ·{' '}
                  {t.nodes.heldBy(
                    <a
                      href={jobHref(resource.heldBy)}
                      onClick={(event) => {
                        event.preventDefault();
                        if (resource.heldBy !== null) onOpenJob(resource.heldBy);
                      }}
                    >
                      #{resource.heldBy}
                    </a>,
                    resource.heldUntil === null ? null : formatClock(resource.heldUntil),
                  )}
                </span>
              </span>
            ),
          )}
        </div>
      )}
      {node.rateLimits.map((limit) => (
        <Quota key={`${limit.runtime}-${limit.limitId}`} limit={limit} />
      ))}
    </li>
  );
}

export function NodesPanel({ nodes, jobs, now, onOpenJob }: NodesPanelProps) {
  const online = nodes.filter((node) => node.online).length;
  const quietByNode = new Map<string, number>();
  for (const job of jobs) {
    if (job.node !== null && displayStatus(job) === 'quiet') {
      quietByNode.set(job.node, (quietByNode.get(job.node) ?? 0) + 1);
    }
  }
  return (
    <section className={styles.panel} aria-labelledby="nodes-heading">
      <header className={styles.panelHeader}>
        <h2 id="nodes-heading" className={styles.heading}>
          {t.nodes.heading}
        </h2>
        <span className={styles.summary}>{t.nodes.summary(online, nodes.length)}</span>
      </header>
      <ul className={styles.list}>
        {nodes.map((node) => (
          <NodeItem
            key={node.name}
            node={node}
            quiet={quietByNode.get(node.name) ?? 0}
            now={now}
            onOpenJob={onOpenJob}
          />
        ))}
      </ul>
    </section>
  );
}
