import type { ReactNode } from 'react';
import type { Baseline, CheckStatus, EvidenceView, FileChangeKind, NodeView, Outcome, Verdict } from '../../api/types';

const plural = (n: number, one: string, many: string): string => (n === 1 ? one : many);

/**
 * The board's own texts. What comes from the hub (titles, names, what agents wrote,
 * commands, error messages) is shown as it is. Texts with variables are functions, so that
 * each language orders its sentences as it needs. `zh.tsx` has the same shape; the type
 * check fails when a text is missing there.
 */
export const en = {
  time: {
    seconds: (s: number) => `${s}s`,
    minutes: (m: number) => `${m}m`,
    /** Minutes where space is tight, such as in a status tag. */
    minutesShort: (m: number) => `${m}m`,
    hours: (h: number) => `${h}h`,
    hoursMinutes: (h: number, m: number) => `${h}h ${m}m`,
    /** Hours and minutes where space is tight. */
    hoursMinutesShort: (h: number, m: number) => `${h}h ${m}m`,
    /** `seconds` has two digits. */
    minutesSeconds: (m: number, seconds: string) => `${m}m ${seconds}s`,
    /** `minutes` has two digits. */
    hoursMinutesPadded: (h: number, minutes: string) => `${h}h ${minutes}m`,
    justNow: 'just now',
    ago: (span: string) => `${span} ago`,
    day: (date: Date) => date.toLocaleDateString('en-US', { month: 'short', day: 'numeric' }),
  },

  app: {
    tasks: 'Tasks',
    summary: (tasks: number, jobs: number, active: number) => `${tasks} tasks · ${jobs} jobs · ${active} active`,
    empty: 'No tasks in the last 3 days. Jobs appear here as soon as an orchestrator dispatches them.',
    loading: 'Loading…',
    notSignedIn:
      'Not signed in. Open a one-time login link: qarig up prints one, and qarig board prints a new one. The board then connects by itself.',
    noneListed: 'None of these jobs is listed on the board',
    noSessionTasks: (session: string) => `No tasks for session ${session}`,
    taskNotFound: (task: string) => `Task ${task} was not found`,
    jobNotFound: (job: number) => `Job #${job} was not found`,
    cancelled: (job: number) => `Cancelled #${job}`,
    stopping: (job: number) => `Stopping #${job}`,
    alreadyFinished: (job: number) => `#${job} had already finished`,
    alreadyStarted: (job: number) => `#${job} has already started; stop it instead`,
    actionFailed: (action: 'stop' | 'cancel', job: number, error: string) => `Could not ${action} #${job}: ${error}`,
    /** The hub could not be reached; `message` is the browser's. */
    unreachable: (message: string) => message,
  },

  topBar: {
    demo: 'Demo data',
    live: 'Live',
    connecting: 'Connecting',
    reconnecting: 'Reconnecting',
    notSignedIn: 'Not signed in',
    updated: (ago: string) => `updated ${ago}`,
    pausedDetail:
      'The hub found that it lost state, for example after a restore from a backup. It assigns no new work to any node until it has reconciled with these nodes, or until they stay offline longer than lost_after_s.',
    storageDetail:
      "The hub has no room for raw output, transcripts and telemetry. Jobs run on, and the nodes keep these files for two weeks. Free space on the hub's disk, or lower keep_files_days; the hub then asks for the files again.",
    counts: 'Job counts',
    /** A number and its label, in reading order. */
    count: (value: ReactNode, label: ReactNode): ReactNode => (
      <>
        {value}
        {label}
      </>
    ),
    clickToShow: (hint: string) => `${hint} · click to show`,
    running: 'running',
    runningHint: 'Running and reporting steps',
    stuck: 'stuck',
    stuckHint: (span: string) => `Quiet, may be stuck: running, but no new step for over ${span}`,
    queued: 'queued',
    queuedHint: 'Waiting for a node or a locked resource',
    failedToday: 'failed today',
    failedTodayHint: 'Finished in the last 24 hours with an error, lost, or with the verdict failed',
    switchTheme: (to: 'light' | 'dark') => `Switch to ${to} mode`,
    switchThemeHint: (to: 'light' | 'dark', followsSystem: boolean) =>
      `Switch to ${to} mode${followsSystem ? ' (now following the system)' : ''}`,
    /** `more` counts the nodes left out of `names`. */
    paused: (names: readonly string[], more: number) =>
      `New work paused: reconciling with ${names.join(', ')}${more > 0 ? ` and ${more} more` : ''}`,
    /** `freeGib` is set when the hub's disk is full; `nodes` are the nodes over their limit. */
    storage: (freeGib: string | null, nodes: readonly string[]) => {
      const reasons = [
        ...(freeGib === null ? [] : [`${freeGib} GiB free on the hub`]),
        ...(nodes.length === 0 ? [] : [`limit reached for ${nodes.join(', ')}`]),
      ];
      return `Files not saved: ${reasons.join('; ')}`;
    },
  },

  /** A number with what it counts, for example `2 failed`. */
  counted: (n: number, label: string) => `${n} ${label}`,

  /** The status column. */
  status: {
    queued: 'Queued',
    running: 'Running',
    asking: 'Question',
    quiet: 'Quiet',
    done: 'Done',
    errored: 'Errored',
    stopped: 'Stopped',
    lost: 'Lost',
  },
  quietFor: (span: string) => `Quiet ${span}`,
  statusHint: {
    quiet: (span: string) => `May be stuck: still running, but no new step for ${span}`,
    lost: 'Its node went offline; how the job ended is unknown',
    lostReported: (outcome: string) => `Its node went offline; it later reported ${outcome.toLowerCase()}`,
    starting: 'Starting on its node',
    stopping: 'Stopping',
  },
  outcome: {
    completed: 'Completed',
    agent_error: 'Agent error',
    infra_error: 'Infrastructure error',
    quota_exhausted: 'Quota exhausted',
    timeout: 'Timed out',
    stopped: 'Stopped',
    lost: 'Lost',
  } satisfies Record<Outcome, string>,

  /** The verdict in the result column. */
  verdict: { passed: 'passed', failed: 'failed', blocked: 'blocked' } satisfies Record<Verdict, string>,
  /** The verdict on its own, after a job's title. */
  verdictTitle: { passed: 'Passed', failed: 'Failed', blocked: 'Blocked' } satisfies Record<Verdict, string>,
  noVerdict: 'No verdict',
  noVerdictHint: 'No verdict: the job did not complete',
  result: {
    tested: (reported: number, total: number) => `${reported}/${total} tested`,
    passed: (passed: number, total: number) => `${passed}/${total} passed`,
  },

  taskHeader: {
    failed: 'failed',
    errored: 'errored',
    lost: 'lost',
    quiet: 'quiet',
    blocked: 'blocked',
    running: 'running',
    queued: 'queued',
    dispatcher: {
      'claude-code': 'Claude Code session',
      codex: 'Codex thread',
      cli: 'Command line',
      other: 'MCP client',
      api: 'API',
    },
    started: (time: string) => `started ${time}`,
    allRounds: 'All rounds',
    finished: (finished: number, total: number) => `${finished} of ${total} jobs finished`,
  },

  earlier: {
    heading: 'Earlier',
    summary: (tasks: number) => `${tasks} tasks · no activity for 3 days`,
    none: 'Tasks with no activity for 3 days',
    more: 'Load more',
    show: 'Show earlier tasks',
  },

  table: {
    jobs: 'Jobs',
    status: 'Status',
    job: 'Job',
    agent: 'Agent',
    node: 'Node',
    result: 'Result',
    elapsed: 'Elapsed',
    tokens: 'Tokens',
    activity: 'Now doing',
    actions: 'Actions',
    waitingFor: (duration: string) => `Waiting for ${duration}`,
    tokensHint: (n: string) => `${n} tokens (input, cache and output)`,
  },

  action: {
    stop: {
      title: 'Stop this job?',
      content: (job: number) => `#${job} is interrupted and its processes are ended. This cannot be undone.`,
      ok: 'Stop job',
      keep: 'Keep',
      label: 'Stop',
      aria: (job: number) => `Stop job #${job}`,
    },
    cancel: {
      title: 'Cancel this queued job?',
      content: (job: number) => `#${job} finishes as stopped without running.`,
      ok: 'Cancel job',
      keep: 'Keep',
      label: 'Cancel',
      aria: (job: number) => `Cancel job #${job}`,
    },
  },

  /** What an unfinished job does, or what came out of a finished one. */
  activity: {
    waitingNode: 'Waiting for a free node',
    waitingResource: (resource: string | null, node: string | null, heldBy: number | null) =>
      `Waiting for ${resource ?? 'a resource'}${node === null ? '' : ` on ${node}`}${heldBy === null ? '' : ` · held by #${heldBy}`}`,
    waitingSlot: (node: string | null) => `Waiting for a free slot${node === null ? '' : ` on ${node}`}`,
    waitingQuota: (node: string | null, resets: string | null) =>
      `Waiting for agent quota${node === null ? '' : ` on ${node}`}${resets === null ? '' : ` · resets ${resets}`}`,
    screenLocked: (node: string | null) =>
      `The screen of ${node ?? 'the machine'} is locked · starts once somebody unlocks it`,
    loggedOut: (node: string | null) =>
      `The agent is not logged in on ${node ?? 'the machine'} · starts once somebody logs in there`,
    diskLow: (node: string | null) =>
      `The disk of ${node ?? 'the machine'} is nearly full · starts once there is room`,
    noRoom: (node: string | null, needed: string, free: string) =>
      `${node ?? 'The machine'} has ${free} free, its directory needs ${needed} · starts once there is room`,
    roomKept: (node: string | null, heldBy: number | null) =>
      `The room on ${node ?? 'the machine'} is kept for ${heldBy === null ? 'another job' : `#${heldBy}`} · starts once that ended`,
    draining: (node: string | null) => `Waiting for ${node ?? 'a node'} to be resumed · it is draining`,
    nodeOffline: (node: string | null) =>
      node === null ? 'Waiting for a node to come online' : `Waiting for ${node} to come online`,
    rejected: (node: string | null) => `Rejected${node === null ? '' : ` by ${node}`} · will be offered again later`,
    waitingSeries: (heldBy: number | null) =>
      heldBy === null ? 'Waiting for its directory' : `Waiting for #${heldBy}, which works in the same directory`,
    machineReserved: (node: string | null, heldBy: number | null) =>
      `${node ?? 'The machine'} is kept for ${heldBy === null ? 'another job' : `#${heldBy}`} alone · starts once that ended`,
    machineBusy: (node: string | null, heldBy: number | null) =>
      `Needs ${node ?? 'a machine'} to itself · waiting for the jobs there${heldBy === null ? '' : `, such as #${heldBy}`}`,
    waiting: 'Waiting',
    setupStarting: 'Waiting for its setup',
    setupStep: (name: string, step: number, steps: number) => `Setting up: ${name} (step ${step} of ${steps})`,
    setupTitle: (title: string) => `${title} (setup)`,
    repairing: (step: string) => `An agent repairs what kept “${step}” from passing`,
    repairTitle: (title: string) => `${title} (repair)`,
    starting: (node: string | null) => (node === null ? 'Starting' : `Starting on ${node}`),
    stopping: (who: string | null) => `Stopping${who === null ? '' : ` · requested by ${who}`}`,
    stopped: (who: string | null, time: string | null) =>
      `Stopped by ${who ?? 'the hub'}${time === null ? '' : ` at ${time}`}`,
    lost: (node: string | null, reported: string | null) =>
      `Lost contact with ${node ?? 'the node'}${reported === null ? '' : ` · node later reported ${reported}`}`,
    errored: 'Errored',
    noConclusion: 'No conclusion reported',
  },
  /** Who asked for a stop. The board's own requests are the viewer's; others not listed are shown as they are. */
  requester: { board: 'you', timeout: 'timeout', cli: 'cli', other: 'other' },
  /** Events the node writes into a job's log, where they have no text of their own. */
  lifecycle: {
    session_started: 'session_started',
    turn_started: 'turn_started',
    turn_completed: 'turn_completed',
    interrupt_sent: 'interrupt_sent',
    approval_granted: 'approval_granted',
    approval_denied: 'approval_denied',
    process_tree_killed: 'process_tree_killed',
    process_exited: 'process_exited',
    question_asked: 'question_asked',
    message_received: 'message_received',
  },

  runtime: {
    command: 'Command',
    notLoggedIn: 'not logged in',
    api: 'API billing',
    subscription: 'subscription',
  },
  nodes: {
    heading: 'Nodes',
    summary: (online: number, total: number) => `${online}/${total} online`,
    /** `ago` is `null` when the node was never heard from. */
    online: (ago: string | null) => `Online · heartbeat ${ago ?? 'never'}`,
    offline: (ago: string | null) => `Offline · last seen ${ago ?? 'never'}`,
    /** `reserved` is `null` when nothing is kept for jobs that run. */
    disk: (free: string, reserved: string | null, used: string) =>
      `${free} free${reserved === null ? '' : ` (${reserved} kept for running jobs)`} · jobs left ${used}`,
    running: (running: ReactNode, max: number): ReactNode => (
      <>
        {running}/{max} running
      </>
    ),
    idle: 'idle',
    unknownSystem: 'Unknown system',
    thisMachine: 'this machine · used last',
    priority: (n: number) => `priority ${n}`,
    resourceLocked: 'locked, somebody has to unlock it',
    resourceState: {
      free: 'free',
      held: 'held',
      busy: 'busy',
      missing: 'missing',
      unknown: 'unknown',
    } satisfies Record<NodeView['resources'][number]['state'], string>,
    /** `until`: the job has ended, and the device stays for the commands that go on from it. */
    heldBy: (job: ReactNode, until: string | null): ReactNode => (
      <>
        held by {job}
        {until === null ? '' : ` for its next command, until ${until}`}
      </>
    ),
    /** A quota of a runtime's account: `300` minutes → `Codex 5h window`. */
    quotaWindow: (runtime: string, minutes: number | null) => {
      if (minutes === null) return `${runtime} quota`;
      if (minutes === 1_440) return `${runtime} daily window`;
      if (minutes === 10_080) return `${runtime} weekly window`;
      return minutes % 60 === 0 ? `${runtime} ${minutes / 60}h window` : `${runtime} ${minutes}m window`;
    },
    quotaUsed: (name: string, percent: number) => `${name} ${percent}% used`,
    resets: (time: string) => `resets ${time}`,
    badge: {
      offline: 'offline',
      tunnelDown: 'tunnel down',
      tunnelConnecting: 'tunnel connecting',
      tunnelUp: 'tunnel up',
      tunnelUpDetail: 'The machine is reachable, but its node program is not connected.',
      reconciling: 'reconciling',
      paused: 'paused',
      draining: 'draining',
      drainingDetail: 'Takes no new jobs until it is resumed.',
      quotaUsedUp: 'quota used up',
      quotaUsedUpDetail: (runtime: string, resets: string | null) =>
        `${runtime}${resets === null ? '' : ` · resets ${resets}`}`,
      onCredits: 'on credits',
      onCreditsDetail: (runtime: string, resets: string | null) =>
        `${runtime}: quota used up${resets === null ? '' : ` · resets ${resets}`}`,
    },
  },

  checks: {
    heading: 'Checks',
    which: 'Which checks',
    all: 'All',
    open: 'Not passed',
    allPassed: 'Every check passed.',
    loadFailed: (error: string) => `Could not load the checks: ${error}`,
    added: 'added',
    notReported: 'not reported',
    notReportedYet: 'not reported yet',
    /** What the agent did not try, in its words. */
    untested: (what: string) => `Not tried: ${what}`,
    detailsMissing: 'The hub does not have the details of this result.',
    /** A result somebody changed; `from` is `null` when the agent reported none. */
    changed: (from: string | null, to: string, by: string, reason: string): ReactNode => (
      <>
        Changed{from === null ? '' : ` from ${from}`} to <b>{to}</b> by {by}: {reason}
      </>
    ),
    baseline: {
      passed: 'Works in the old version',
      failed: 'Fails in the old version too',
      not_compared: 'Not compared with the old version',
    } satisfies Record<Baseline, string>,
    file: {
      pending: 'on its way',
      gone: 'no longer there',
    } satisfies Record<Exclude<EvidenceView['state'], 'available'>, string>,
    /** Where one check stands. */
    state: {
      passed: 'passed',
      partly: 'passed in part',
      failed: 'failed',
      failed_before: 'failed before too',
      blocked: 'blocked',
      not_tested: 'not tested',
      none: 'no result',
    } satisfies Record<CheckStatus | 'failed_before' | 'partly' | 'none', string>,
    tested: (reported: number, total: number) => `${reported} of ${total} tested`,
    toGo: 'to go',
    changedFiles: (base: string, n: number) => `${base} + ${n} changed ${plural(n, 'file', 'files')}`,
  },
  rounds: {
    summary: (checks: number, jobs: number) => `${checks} checks · ${jobs} jobs`,
    check: 'Check',
    older: 'older',
    notInRound: 'not in this round',
    changed: 'changed',
  },

  drawer: {
    task: 'Task',
    agent: 'Agent',
    node: 'Node',
    onlyOn: (node: string) => `only on ${node}`,
    holds: (resources: readonly string[]) => `holds ${resources.join(', ')}`,
    attempt: (n: number) => `attempt ${n}`,
    directory: 'Directory',
    code: 'Code',
    notPushed: (version: ReactNode): ReactNode => <>Not pushed: {version}</>,
    unpushedCommits: (n: number) => `${n} unpushed ${plural(n, 'commit', 'commits')}`,
    disk: 'Disk',
    diskChange: (amount: string, less: boolean, free: string) => `${amount} ${less ? 'less' : 'more'} free than before · ${free} left`,
    diskDirectory: (bytes: string) => `${bytes} in its directory`,
    changedFiles: (n: number) => `the job changed ${n} ${plural(n, 'file', 'files')}`,
    files: 'Files',
    continues: 'Continues',
    newSession: 'in a new session',
    sameSession: 'its agent remembers it',
    setup: 'Setup',
    setupFor: 'Setup for',
    repairs: 'Repairs',
    repairFor: 'Repairs the environment for',
    setupPassed: (steps: number) => `${steps} ${plural(steps, 'step', 'steps')} passed`,
    setupFailed: (name: string, step: number, steps: number) => `ended at ${name} (step ${step} of ${steps})`,
    setupEnded: 'ended before the first step',
    timing: 'Timing',
    queuedAt: (time: string) => `Queued ${time}`,
    waiting: (duration: string) => `waiting ${duration}`,
    startedAt: (time: string) => `started ${time}`,
    running: (duration: string) => `running ${duration}`,
    endedAt: (time: string) => `ended ${time}`,
    ran: (duration: string) => `ran ${duration}`,
    stop: 'Stop',
    stopRequested: (who: string, time: string) => `Requested by ${who} at ${time}`,

    questionTitle: (time: string, left: string) => `Question at ${time} · without an answer the job ends in ${left}`,
    tried: (what: string) => `Tried: ${what}`,
    answerWith: (command: ReactNode): ReactNode => (
      <>Whoever waits for the job was told. You can answer too: {command}</>
    ),
    quietTitle: (span: string) => `May be stuck: no new step for ${span}`,
    /** `since` is a time; `last` is set when the last step is a tool call. Unknown parts are `null`. */
    quiet: (since: string | null, last: { call: ReactNode; output: ReactNode } | null): ReactNode => (
      <>
        {since === null ? '' : `Silent since ${since}. `}
        {last !== null && (
          <>
            {last.call !== null && <>Last step: {last.call}</>}
            {last.output !== null && <>, last output {last.output}</>}
            {'. '}
          </>
        )}
        Stop the job if it is waiting on something that will not come.
      </>
    ),
    queued: (waiting: string) => `${waiting}. Starts automatically when a node can take it.`,
    queuedSetup: (waiting: string) => `${waiting}. The agent starts when all steps have passed.`,
    lastRejected: (node: string, reason: string, detail: string | null, time: string) =>
      ` Last rejected by ${node} (${reason}${detail === null ? '' : `: ${detail}`}) at ${time}.`,
    lost: (node: string | null) =>
      `${node ?? 'Its node'} stayed offline, so the hub ended the job as lost. How it really ended is unknown.`,
    lostReported: (node: string | null, outcome: string) =>
      `${node ?? 'Its node'} stayed offline, so the hub ended the job as lost. The node later reported: ${outcome}.`,
    noError: 'No error message was reported.',

    finalReport: 'Final report',
    latestMessage: 'Latest message',
    result: 'Result',
    reportLater: 'the final report appears when the job finishes',
    shortened: 'Shortened; the full text is in the log.',
    stoppedEarly: 'Stopped before the agent wrote a report.',
    notStarted: 'No report yet: the job has not started.',
    noReport: 'The agent did not write a report.',
    noMessage: 'No report yet: the agent has not posted a message.',

    usage: 'Usage',
    log: 'Log',
    steps: (n: number) => `${n} steps`,
    jumpToLatest: 'Jump to latest',
    stepsFailed: (error: string) => `Could not load the steps: ${error}`,
  },

  usage: {
    input: 'Input',
    cacheRead: 'Cache read',
    cacheWrite: 'Cache write',
    output: 'Output',
    reasoning: 'Reasoning',
    model: 'Model',
    defaultModel: 'default',
    tokens: (n: string) => `${n} tokens`,
    perRequest: 'Per request',
    totalsOnly: 'Totals only',
    reconciled: 'reconciled',
    mismatch: 'does not reconcile',
    notReconciled: 'not reconciled',
  },

  log: {
    outputContinues: 'output continues',
    collapse: 'Collapse output',
    showAll: (lines: number) => `Show all ${lines} lines`,
    exit: (code: number) => `exit ${code}`,
    running: 'running',
    done: 'done',
    failed: 'failed',
    change: {
      added: 'Added',
      modified: 'Modified',
      deleted: 'Deleted',
      renamed: 'Renamed',
    } satisfies Record<FileChangeKind, string>,
    toolResult: 'Tool result',
    more: 'more',
    less: 'less',
    usage: (input: string, cached: string, output: string) =>
      `Usage so far: ${input} input (${cached} cached) · ${output} output`,
    cut: '(cut)',
    /** An image an agent linked; the board does not load it. */
    image: (alt: string | null) => (alt === null ? '[image]' : `[image: ${alt}]`),
  },
};

export type Messages = typeof en;
