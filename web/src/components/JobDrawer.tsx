import { useCallback, useEffect, useMemo, useRef, type ReactNode } from 'react';
import { Banner, Button, Descriptions, SideSheet, Spin, Typography } from '@douyinfe/semi-ui-19';
import { IconArrowDown } from '@douyinfe/semi-icons';
import type { BoardApi } from '../api/client';
import type { JobView, NodeView, SetupView, StepView, TaskView } from '../api/types';
import { useLoaded } from '../hooks/useReport';
import { jobHref } from '../lib/url';
import type { JobSteps } from '../hooks/useJobSteps';
import { t } from '../lib/i18n';
import {
  displayStatus,
  elapsedMs,
  isWaiting,
  jobTitle,
  outcomeLabel,
  quietForMs,
  setupText,
  stopRequester,
  waitingText,
} from '../lib/jobs';
import { versionText } from '../lib/checks';
import { buildLog, latestMessage } from '../lib/steps';
import { formatBytes, formatClock, formatClockSeconds, formatDuration, formatSpan } from '../lib/format';
import { ChecksCard } from './ChecksCard';
import { JobActionButton, type JobAction } from './JobActionButton';
import { Markdown } from './Markdown';
import { NodeLabel } from './NodeLabel';
import { StatusTag } from './StatusTag';
import { StepLog } from './StepLog';
import { UsageSummary } from './UsageSummary';
import { ResultLabel } from './ResultLabel';
import styles from './JobDrawer.module.css';

export interface JobDrawerProps {
  api: BoardApi;
  visible: boolean;
  /** The job to show. Stays set while the drawer animates closed. */
  job: JobView | null;
  task: TaskView | null;
  nodes: ReadonlyMap<string, NodeView>;
  now: number;
  quietAfterS: number;
  receivedAt: number;
  steps: JobSteps;
  fullWidth: boolean;
  onClose: () => void;
  onAction: (job: JobView, action: JobAction) => void;
}

function timing(job: JobView, now: number, receivedAt: number): string {
  const elapsed = elapsedMs(job, now, receivedAt);
  const span = elapsed === null ? '' : formatDuration(elapsed);
  const text = t.drawer;
  const parts = [text.queuedAt(formatClockSeconds(job.queuedAt))];
  if (isWaiting(job)) return [...parts, text.waiting(span)].join(' · ');
  if (job.startedAt !== null) parts.push(text.startedAt(formatClockSeconds(job.startedAt)));
  if (job.state !== 'finished') {
    if (span !== '') parts.push(text.running(span));
    return parts.join(' · ');
  }
  if (job.finishedAt !== null) parts.push(text.endedAt(formatClockSeconds(job.finishedAt)));
  if (span !== '') parts.push(text.ran(span));
  return parts.join(' · ');
}

function lastOutputLine(output: string): string {
  const lines = output.trimEnd().split('\n');
  return lines[lines.length - 1] ?? '';
}

function QuietDetail({ job, steps }: { job: JobView; steps: readonly StepView[] }) {
  const since = job.lastActivityAt === null ? null : formatClock(job.lastActivityAt);
  const last = steps[steps.length - 1]?.untrusted;
  if (last?.kind !== 'tool_result' && last?.kind !== 'tool_call') return t.drawer.quiet(since, null);
  const call = [...steps].reverse().find((step) => step.untrusted.kind === 'tool_call')?.untrusted;
  const output = last.kind === 'tool_result' ? lastOutputLine(last.output) : '';
  return t.drawer.quiet(since, {
    call: call?.kind === 'tool_call' ? <code className={styles.inlineCode}>{call.title}</code> : null,
    output: output === '' ? null : <code className={styles.inlineCode}>{output}</code>,
  });
}

function StateBanner({ job, now, quietAfterS, steps }: { job: JobView; now: number; quietAfterS: number; steps: readonly StepView[] }) {
  const status = displayStatus(job);
  const banner = (type: 'warning' | 'info' | 'danger', description: ReactNode, title?: ReactNode) => (
    <Banner
      className={styles.banner}
      type={type}
      fullMode={false}
      closeIcon={null}
      title={title}
      description={description}
    />
  );
  switch (status) {
    case 'asking': {
      const question = job.question;
      if (question === null) return null;
      const command = `qarig answer ${job.id} --question ${question.question} "..."`;
      const left = Math.max(0, Date.parse(question.expiresAt) - now);
      // Both texts are the agent's: plain text only.
      return banner(
        'warning',
        <>
          <p className={styles.question}>{question.untrustedText}</p>
          {question.untrustedTried !== null && <p className={styles.tried}>{t.drawer.tried(question.untrustedTried)}</p>}
          {t.drawer.answerWith(
            <Typography.Text copyable={{ content: command }} size="small">
              <code className={styles.inlineCode}>{command}</code>
            </Typography.Text>,
          )}
        </>,
        t.drawer.questionTitle(formatClock(question.askedAt), formatSpan(left)),
      );
    }
    case 'quiet':
      return banner(
        'warning',
        <QuietDetail job={job} steps={steps} />,
        t.drawer.quietTitle(formatSpan(quietForMs(job, now, quietAfterS))),
      );
    case 'queued': {
      const rejection = job.lastRejection;
      const rejected =
        rejection === null
          ? ''
          : t.drawer.lastRejected(rejection.node, rejection.reason, rejection.detail, formatClock(rejection.at));
      const waiting = waitingText(job);
      const text = job.waitingFor?.reason === 'setup' ? t.drawer.queuedSetup(waiting) : t.drawer.queued(waiting);
      return banner('info', `${text}${rejected}`);
    }
    case 'lost':
      // The hub gives a reason when it is not the node being offline: a restore, a
      // forgotten node.
      if (job.untrusted.error !== null) return banner('warning', job.untrusted.error, outcomeLabel('lost'));
      return banner(
        'warning',
        job.nodeOutcome === null
          ? t.drawer.lost(job.node)
          : t.drawer.lostReported(job.node, outcomeLabel(job.nodeOutcome)),
      );
    case 'errored': {
      const label = job.outcome === null ? t.status.errored : outcomeLabel(job.outcome);
      // Agent error text is untrusted: plain text only.
      return banner('danger', job.untrusted.error ?? t.drawer.noError, label);
    }
    default:
      return null;
  }
}

/** How the steps before the agent went, or where they are and for how long. */
function setupState(setup: SetupView, now: number): string {
  if (setup.repairing) return setupText(setup);
  if (setup.state === 'finished') {
    if (setup.verdict === 'passed') return t.drawer.setupPassed(setup.steps);
    if (setup.step === null || setup.name === null) return t.drawer.setupEnded;
    return t.drawer.setupFailed(setup.name, setup.step, setup.steps);
  }
  const since = setup.stepSince === null ? null : formatSpan(Math.max(0, now - Date.parse(setup.stepSince)));
  return since === null ? setupText(setup) : `${setupText(setup)} · ${since}`;
}

function ConclusionCard({ job, steps }: { job: JobView; steps: readonly StepView[] }) {
  const finished = job.state === 'finished';
  const live = latestMessage(steps);
  const markdown = finished ? (job.untrusted.finalMessage ?? live?.markdown ?? null) : (live?.markdown ?? job.untrusted.finalMessage);
  if (markdown !== null && markdown !== undefined) {
    return (
      <section className={styles.card} aria-labelledby="conclusion-heading">
        <header className={styles.cardHeader}>
          <h3 id="conclusion-heading" className={styles.sectionTitle}>
            {finished ? t.drawer.finalReport : t.drawer.latestMessage}
          </h3>
          <span className={styles.cardMeta}>
            {finished ? (
              <>
                {t.drawer.result} <ResultLabel job={job} />
              </>
            ) : (
              <>
                {live === null ? '' : `${formatClockSeconds(live.step.nodeTime)} · `}
                {t.drawer.reportLater}
              </>
            )}
          </span>
        </header>
        <Markdown source={markdown} />
        {finished && job.untrusted.finalMessageTruncated && (
          <Typography.Text type="tertiary" size="small">
            {t.drawer.shortened}
          </Typography.Text>
        )}
      </section>
    );
  }
  const status = displayStatus(job);
  return (
    <section className={`${styles.card} ${styles.emptyCard}`}>
      <Typography.Text type="tertiary">
        {status === 'stopped'
          ? t.drawer.stoppedEarly
          : status === 'queued'
            ? t.drawer.notStarted
            : finished
              ? t.drawer.noReport
              : t.drawer.noMessage}
      </Typography.Text>
    </section>
  );
}

type DrawerHeaderProps = Pick<JobDrawerProps, 'task' | 'nodes' | 'now' | 'quietAfterS' | 'receivedAt' | 'onAction'> & {
  job: JobView;
};

function DrawerHeader({ job, task, nodes, now, quietAfterS, receivedAt, onAction }: DrawerHeaderProps) {
  const node = job.node === null ? undefined : nodes.get(job.node);
  const disk: string[] = [];
  if (job.disk !== null) {
    const { freeBefore, freeAfter, directoryBytes } = job.disk;
    if (freeBefore !== null && freeAfter !== null)
      disk.push(
        t.drawer.diskChange(formatBytes(Math.abs(freeBefore - freeAfter)), freeAfter <= freeBefore, formatBytes(freeAfter)),
      );
    if (directoryBytes !== null) disk.push(t.drawer.diskDirectory(formatBytes(directoryBytes)));
  }
  const held = node?.resources.filter((r) => r.heldBy === job.id).map((r) => r.name) ?? [];
  const agent = [job.runtime, job.model].filter(Boolean).join(' · ');

  const facts: { key: string; value: ReactNode }[] = [
    { key: t.drawer.task, value: task?.title ?? job.task },
    {
      key: t.drawer.agent,
      value: (
        <span>
          {job.agent} <span className={styles.subtle}>· {agent}</span>
        </span>
      ),
    },
    {
      key: t.drawer.node,
      value: (
        <span className={styles.nodeValue}>
          <NodeLabel name={job.node} />
          {job.targetNode !== null && job.targetNode !== job.node && (
            <span className={styles.subtle}>· {t.drawer.onlyOn(job.targetNode)}</span>
          )}
          {held.length > 0 && <span className={styles.subtle}>· {t.drawer.holds(held)}</span>}
          {job.attempts > 1 && <span className={styles.subtle}>· {t.drawer.attempt(job.attempts)}</span>}
        </span>
      ),
    },
    ...(job.workingDirectory === null
      ? []
      : [
          {
            key: t.drawer.directory,
            value: (
              <span>
                <code className={styles.inlineCode}>{job.workingDirectory}</code>
                {job.commit !== null && <span className={styles.subtle}> · {job.commit.slice(0, 10)}</span>}
              </span>
            ),
          },
        ]),
    ...(disk.length === 0 ? [] : [{ key: t.drawer.disk, value: <span>{disk.join(' · ')}</span> }]),
    ...(job.local === null
      ? []
      : [
          {
            key: t.drawer.code,
            value: (
              <span title={job.local.changedFiles.join('\n') || undefined}>
                {t.drawer.notPushed(
                  <code className={styles.inlineCode}>{versionText(job.local.base, job.local)}</code>,
                )}
                <span className={styles.subtle}>
                  {job.local.branch !== null && ` · ${job.local.branch}`}
                  {job.local.unpushedCommits > 0 && ` · ${t.drawer.unpushedCommits(job.local.unpushedCommits)}`}
                </span>
                {job.codeChanges !== null && job.codeChanges.count > 0 && (
                  <span title={job.codeChanges.files.map((file) => file.path).join('\n')}>
                    {` · ${t.drawer.changedFiles(job.codeChanges.count)}`}
                  </span>
                )}
              </span>
            ),
          },
        ]),
    ...(job.files.length === 0
      ? []
      : [{ key: t.drawer.files, value: <span>{job.files.map((file) => file.name).join(', ')}</span> }]),
    ...(job.continues === null
      ? []
      : [
          {
            key: t.drawer.continues,
            value: (
              <span>
                <a className={styles.link} href={jobHref(job.continues.job)}>#{job.continues.job}</a>
                <span className={styles.subtle}>
                  {` · ${job.continues.newSession ? t.drawer.newSession : t.drawer.sameSession}`}
                </span>
              </span>
            ),
          },
        ]),
    ...(job.setup === null
      ? []
      : [
          {
            key: t.drawer.setup,
            value: (
              <span>
                <a className={styles.link} href={jobHref(job.setup.job)}>#{job.setup.job}</a>
                <span className={styles.subtle}> · {setupState(job.setup, now)}</span>
              </span>
            ),
          },
        ]),
    ...(job.setup === null || job.setup.repairs.length === 0
      ? []
      : [
          {
            key: t.drawer.repairs,
            value: job.setup.repairs.map((repair, index) => (
              <span key={repair}>
                {index > 0 && ', '}
                <a className={styles.link} href={jobHref(repair)}>#{repair}</a>
              </span>
            )),
          },
        ]),
    ...(job.repairFor === null
      ? []
      : [
          {
            key: t.drawer.repairFor,
            value: <a className={styles.link} href={jobHref(job.repairFor)}>#{job.repairFor}</a>,
          },
        ]),
    ...(job.setupFor === null
      ? []
      : [
          {
            key: t.drawer.setupFor,
            value: <a className={styles.link} href={jobHref(job.setupFor)}>#{job.setupFor}</a>,
          },
        ]),
    { key: t.drawer.timing, value: <span className={styles.numeric}>{timing(job, now, receivedAt)}</span> },
  ];
  if (job.stop !== null) {
    facts.push({
      key: t.drawer.stop,
      value: (
        <span>
          {t.drawer.stopRequested(stopRequester(job.stop.requestedBy), formatClockSeconds(job.stop.requestedAt))}
          {job.stop.reason !== null && <span className={styles.subtle}> · {job.stop.reason}</span>}
        </span>
      ),
    });
  }

  return (
    <div className={styles.header}>
      <div className={styles.titleRow}>
        <StatusTag job={job} now={now} quietAfterS={quietAfterS} />
        <h2 className={styles.title}>{jobTitle(job)}</h2>
        <span className={styles.jobId}>#{job.id}</span>
        <span className={styles.headerAction}>
          <JobActionButton job={job} onAction={onAction} withLabel />
        </span>
      </div>
      <Descriptions className={styles.facts} align="left" size="small" data={facts} />
    </div>
  );
}

export default function JobDrawer({
  api,
  visible,
  job,
  task,
  nodes,
  now,
  quietAfterS,
  receivedAt,
  steps,
  fullWidth,
  onClose,
  onAction,
}: JobDrawerProps) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const checks = job?.checks ?? null;
  const report = useLoaded(
    job === null ? null : String(job.id),
    !visible || job === null || checks === null ? null : `${job.id} ${job.state} ${checks.revision}`,
    () => api.getJobReport(job?.id ?? 0),
  );
  const items = useMemo(() => buildLog(steps.steps), [steps.steps]);

  useEffect(() => {
    scrollRef.current?.scrollTo({ top: 0 });
  }, [job?.id]);

  const jumpToLatest = useCallback(() => {
    const el = scrollRef.current;
    if (el) el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
  }, []);

  return (
    <SideSheet
      className={styles.sheet}
      visible={visible && job !== null}
      onCancel={onClose}
      width={fullWidth ? '100%' : 720}
      closeOnEsc
      bodyStyle={{ padding: 0, overflow: 'hidden', display: 'flex', flexDirection: 'column' }}
      title={
        job === null ? null : (
          <DrawerHeader
            job={job}
            task={task}
            nodes={nodes}
            now={now}
            quietAfterS={quietAfterS}
            receivedAt={receivedAt}
            onAction={onAction}
          />
        )
      }
    >
      {job !== null && (
        <div ref={scrollRef} className={styles.scroll}>
          <StateBanner job={job} now={now} quietAfterS={quietAfterS} steps={steps.steps} />
          {checks !== null && <ChecksCard key={job.id} report={report.value} error={report.error} fileUrl={api.fileUrl} />}
          <ConclusionCard job={job} steps={steps.steps} />
          {job.tokens !== null && (
            <section className={styles.section} aria-labelledby="usage-heading">
              <h3 id="usage-heading" className={styles.sectionTitle}>
                {t.drawer.usage}
              </h3>
              <UsageSummary tokens={job.tokens} model={job.model} usage={job.usage} />
            </section>
          )}
          <section className={styles.logSection} aria-labelledby="log-heading">
            <header className={styles.logHeader}>
              <h3 id="log-heading" className={styles.sectionTitle}>
                {t.drawer.log} <span className={styles.count}>{t.drawer.steps(items.length)}</span>
                {job.attempts > 1 && <span className={styles.count}> · {t.drawer.attempt(job.attempts)}</span>}
              </h3>
              <Button size="small" theme="borderless" icon={<IconArrowDown />} onClick={jumpToLatest}>
                {t.drawer.jumpToLatest}
              </Button>
            </header>
            {steps.error !== null && (
              <Banner className={styles.banner} type="danger" fullMode={false} closeIcon={null} description={t.drawer.stepsFailed(steps.error)} />
            )}
            {steps.loading && steps.steps.length === 0 ? <Spin /> : <StepLog items={items} />}
          </section>
        </div>
      )}
    </SideSheet>
  );
}
