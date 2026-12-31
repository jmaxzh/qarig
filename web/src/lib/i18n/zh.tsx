import type { Messages } from './en';

// Style: plain words, one space between Chinese and Latin letters or digits. Terms:
// task 任务组, job 任务, node 机器, hub 调度端, check 检查项, verdict and result 结论.

const CJK_END = /[\p{Script=Han}，。：；、（）“”]$/u;
const CJK_START = /^[\p{Script=Han}，。：；、（）“”]/u;
/** A name with Chinese text after it: a space between them, unless the name ends in Chinese. */
const before = (name: string): string => (CJK_END.test(name) ? name : `${name} `);
/** A name with Chinese text before it. */
const after = (name: string): string => (CJK_START.test(name) ? name : ` ${name}`);
/** A name within Chinese text. */
const within = (name: string): string => after(before(name));

export const zh: Messages = {
  time: {
    seconds: (s) => `${s} 秒`,
    minutes: (m) => `${m} 分钟`,
    minutesShort: (m) => `${m} 分`,
    hours: (h) => `${h} 小时`,
    hoursMinutes: (h, m) => `${h} 小时 ${m} 分钟`,
    // The minutes would not fit; the tooltip and the drawer have them.
    hoursMinutesShort: (h) => `${h} 小时`,
    minutesSeconds: (m, seconds) => `${m} 分 ${seconds} 秒`,
    hoursMinutesPadded: (h, minutes) => `${h} 小时 ${minutes} 分`,
    justNow: '刚刚',
    ago: (span) => `${span}前`,
    day: (date) => `${date.getMonth() + 1} 月 ${date.getDate()} 日`,
  },

  app: {
    tasks: '任务组',
    summary: (tasks, jobs, active) => `${tasks} 个任务组 · ${jobs} 个任务 · ${active} 个未结束`,
    empty: '最近 3 天没有任务组。Agent 派出任务后，会马上出现在这里。',
    loading: '加载中…',
    notSignedIn:
      '还没登录。请打开一次性登录链接：qarig up 启动时会打印一个，运行 qarig board 可以再拿一个。打开后看板会自动连上。',
    noneListed: '这些任务都不在当前列表里',
    noSessionTasks: (session) => `会话${within(session)}没有派过任务`,
    taskNotFound: (task) => `没找到任务组${after(task)}`,
    jobNotFound: (job) => `没找到任务 #${job}`,
    cancelled: (job) => `已取消 #${job}`,
    stopping: (job) => `正在停止 #${job}`,
    alreadyFinished: (job) => `#${job} 之前就结束了`,
    alreadyStarted: (job) => `#${job} 已经开始运行，不能取消，请改用“停止”`,
    actionFailed: (action, job, error) => `${action === 'stop' ? '停止' : '取消'} #${job} 失败：${error}`,
    unreachable: (message) => `连不上调度端（${message}）`,
  },

  topBar: {
    demo: '演示数据',
    live: '已连接',
    connecting: '连接中',
    reconnecting: '重新连接中',
    notSignedIn: '没登录',
    updated: (ago) => `${ago}更新`,
    pausedDetail:
      '调度端发现自己丢了一部分记录，例如刚从备份恢复。和这些机器核对完之前，它不会给任何机器派新任务；离线超过 lost_after_s 的机器就不再等。',
    storageDetail:
      '调度端没有空间保存原始输出、会话记录和遥测数据。任务照常运行，这些文件会在各台机器上保留两周。请清理调度端的磁盘，或调小 keep_files_days，之后调度端会重新取回这些文件。',
    counts: '任务数量',
    count: (value, label) => (
      <>
        {label}
        {value}
      </>
    ),
    clickToShow: (hint) => `${hint} · 点击定位`,
    running: '在跑',
    runningHint: '正在运行，并且不断有新步骤',
    stuck: '卡住',
    stuckHint: (span) => `没动静，可能卡住了：还在跑，但超过 ${span}没有新步骤`,
    queued: '排队',
    queuedHint: '在等机器，或等别的任务用完屏幕、手机等设备',
    failedToday: '今天失败',
    failedTodayHint: '最近 24 小时内出错、丢失，或结论是没通过',
    switchTheme: (to) => (to === 'dark' ? '切换到深色模式' : '切换到浅色模式'),
    switchThemeHint: (to, followsSystem) =>
      `${to === 'dark' ? '切换到深色模式' : '切换到浅色模式'}${followsSystem ? '（现在跟随系统）' : ''}`,
    paused: (names, more) =>
      `暂停派新任务：正在和${within(names.join('、'))}${more > 0 ? `等 ${names.length + more} 台机器` : ''}核对记录`,
    storage: (freeGib, nodes) => {
      const reasons = [
        ...(freeGib === null ? [] : [`调度端磁盘只剩 ${freeGib} GiB`]),
        ...(nodes.length === 0 ? [] : [`${before(nodes.join('、'))}的文件已达到上限`]),
      ];
      return `文件没保存：${reasons.join('；')}`;
    },
  },

  counted: (n, label) => `${label} ${n}`,

  status: {
    queued: '排队',
    running: '在跑',
    asking: '提问',
    quiet: '没动静',
    done: '完成',
    errored: '出错',
    stopped: '已停止',
    lost: '丢失',
  },
  quietFor: (span) => `没动静 ${span}`,
  statusHint: {
    quiet: (span) => `可能卡住了：还在跑，但 ${span}没有新步骤`,
    lost: '所在的机器离线了，不知道任务最后怎样',
    lostReported: (outcome) => `所在的机器离线了；它后来报告的结果是：${outcome}`,
    starting: '正在机器上启动',
    stopping: '正在停止',
  },
  outcome: {
    completed: '完成',
    agent_error: 'Agent 出错',
    infra_error: '运行环境出错',
    quota_exhausted: '额度用完',
    timeout: '超时',
    stopped: '已停止',
    lost: '丢失',
  },

  verdict: { passed: '通过', failed: '没通过', blocked: '受阻' },
  verdictTitle: { passed: '通过', failed: '没通过', blocked: '受阻' },
  noVerdict: '没有结论',
  noVerdictHint: '没有结论：任务没有正常完成',
  result: {
    tested: (reported, total) => `已测 ${reported}/${total}`,
    passed: (passed, total) => `通过 ${passed}/${total}`,
  },

  taskHeader: {
    failed: '没通过',
    errored: '出错',
    lost: '丢失',
    quiet: '没动静',
    blocked: '受阻',
    running: '在跑',
    queued: '排队',
    dispatcher: {
      'claude-code': 'Claude Code 会话',
      codex: 'Codex 会话',
      cli: '命令行',
      other: 'MCP 客户端',
      api: 'API',
    },
    started: (time) => `${time} 开始`,
    allRounds: '各轮结果',
    finished: (finished, total) => `${total} 个任务，已结束 ${finished} 个`,
  },

  earlier: {
    heading: '更早',
    summary: (tasks) => `${tasks} 个任务组 · 3 天没有动静`,
    none: '3 天没有动静的任务组',
    more: '加载更多',
    show: '显示更早的任务组',
  },

  table: {
    jobs: '任务',
    status: '状态',
    job: '任务',
    agent: 'Agent',
    node: '机器',
    result: '结论',
    elapsed: '用时',
    tokens: 'Token',
    activity: '进展',
    actions: '操作',
    waitingFor: (duration) => `已等 ${duration}`,
    tokensHint: (n) => `${n} Token（输入、缓存和输出）`,
  },

  action: {
    stop: {
      title: '停止这个任务？',
      content: (job) => `#${job} 会被中断，它启动的进程也会结束。停止后不能恢复。`,
      ok: '停止任务',
      keep: '不停止',
      label: '停止',
      aria: (job) => `停止任务 #${job}`,
    },
    cancel: {
      title: '取消这个排队的任务？',
      content: (job) => `#${job} 不会运行，直接记为已停止。`,
      ok: '取消任务',
      keep: '不取消',
      label: '取消',
      aria: (job) => `取消任务 #${job}`,
    },
  },

  activity: {
    waitingNode: '等机器空出来',
    waitingResource: (resource, node, heldBy) =>
      `等${node === null ? '' : `${within(node)}上的`}${resource === null ? '设备' : after(resource)}${heldBy === null ? '' : ` · #${heldBy} 在用`}`,
    waitingSlot: (node) => (node === null ? '等机器空出位置' : `等${within(node)}空出位置`),
    waitingQuota: (node, resets) =>
      `等${node === null ? '' : `${within(node)}上的`} Agent 额度${resets === null ? '' : ` · ${resets} 重置`}`,
    screenLocked: (node) => `${node === null ? '机器' : before(node)}的屏幕锁着 · 有人解锁后就会开始`,
    loggedOut: (node) => `${node === null ? '机器' : before(node)}上的 Agent 没登录 · 有人在那里登录后就会开始`,
    diskLow: (node) => `${node === null ? '机器' : before(node)}的磁盘快满了 · 腾出空间后就会开始`,
    noRoom: (node, needed, free) =>
      `${node === null ? '机器' : before(node)}只剩 ${free}，这个任务的目录要 ${needed} · 腾出空间后就会开始`,
    roomKept: (node, heldBy) =>
      `${node === null ? '机器' : before(node)}的空间留给了${heldBy === null ? '别的任务' : ` #${heldBy}`} · 它结束后就会开始`,
    draining: (node) => `${node === null ? '机器' : before(node)}暂停派新任务 · 恢复后就会开始`,
    nodeOffline: (node) => (node === null ? '等机器上线' : `等${within(node)}上线`),
    rejected: (node) => `${node === null ? '机器' : before(node)}没有接这个任务 · 稍后会再试`,
    waitingSeries: (heldBy) => (heldBy === null ? '等目录空出来' : `等 #${heldBy} 结束 · 它在用同一个目录`),
    machineReserved: (node, heldBy) =>
      `${node === null ? '机器' : before(node)}留给${heldBy === null ? '另一个任务' : ` #${heldBy} `}单独用 · 它结束后就会开始`,
    machineBusy: (node, heldBy) =>
      `要单独用${node === null ? '一台机器' : after(node)} · 等上面的任务结束${heldBy === null ? '' : `（#${heldBy} 等）`}`,
    waiting: '等待中',
    setupStarting: '等准备步骤开始',
    setupStep: (name, step, steps) => `正在准备：${name}（第 ${step} 步，共 ${steps} 步）`,
    setupTitle: (title) => `${title}（准备）`,
    repairing: (step) => `“${step}”没成功，Agent 正在修环境`,
    repairTitle: (title) => `${title}（修环境）`,
    starting: (node) => (node === null ? '正在启动' : `正在${within(node)}上启动`),
    stopping: (who) => (who === null ? '正在停止' : `正在停止 · ${before(who)}要求的`),
    stopped: (who, time) => `${before(who ?? '调度端')}${time === null ? '' : `在 ${time} `}停止了任务`,
    lost: (node, reported) =>
      `和${node === null ? '机器' : within(node)}失去联系${reported === null ? '' : ` · 机器后来报告：${reported}`}`,
    errored: '出错',
    noConclusion: '没有给出结论',
  },
  requester: { board: '你', timeout: '超时限制', cli: '命令行', other: '其他程序' },
  lifecycle: {
    session_started: 'Agent 会话已启动',
    turn_started: 'Agent 开始处理',
    turn_completed: 'Agent 处理完一轮',
    interrupt_sent: '已通知 Agent 中断',
    approval_granted: '已同意 Agent 的权限请求',
    approval_denied: '已拒绝 Agent 的权限请求',
    process_tree_killed: '已强制结束进程',
    process_exited: 'Agent 进程已退出',
    question_asked: 'Agent 提了一个问题',
    message_received: 'Agent 收到一条消息',
  },

  runtime: {
    command: '命令',
    notLoggedIn: '没登录',
    api: '按 API 计费',
    subscription: '订阅',
  },
  nodes: {
    heading: '机器',
    summary: (online, total) => `在线 ${online}/${total}`,
    online: (ago) => (ago === null ? '在线 · 还没有收到过心跳' : `在线 · 上次心跳：${ago}`),
    offline: (ago) => (ago === null ? '离线 · 从没连上过' : `离线 · 上次在线：${ago}`),
    disk: (free, reserved, used) =>
      `剩 ${free}${reserved === null ? '' : `（${reserved} 留给在跑的任务）`} · 任务目录占 ${used}`,
    running: (running, max) => (
      <>
        在跑 {running}/{max}
      </>
    ),
    idle: '空闲',
    unknownSystem: '未知系统',
    thisMachine: '本机 · 最后才用',
    priority: (n) => `优先级 ${n}`,
    resourceLocked: '锁着，需要有人解锁',
    resourceState: { free: '空闲', held: '占用中', busy: '有人在用', missing: '没找到', unknown: '状态未知' },
    heldBy: (job, until) => (until === null ? <>{job} 在用</> : <>留给 {job} 的下一条命令，到 {until}</>),
    quotaWindow: (runtime, minutes) => {
      if (minutes === null) return `${before(runtime)}额度`;
      if (minutes === 1_440) return `${before(runtime)}每日额度`;
      if (minutes === 10_080) return `${before(runtime)}每周额度`;
      return minutes % 60 === 0 ? `${runtime} ${minutes / 60} 小时额度` : `${runtime} ${minutes} 分钟额度`;
    },
    quotaUsed: (name, percent) => `${name}已用 ${percent}%`,
    resets: (time) => `${time} 重置`,
    badge: {
      offline: '离线',
      tunnelDown: '隧道断开',
      tunnelConnecting: '隧道连接中',
      tunnelUp: '隧道正常',
      tunnelUpDetail: '这台机器能连上，但机器上的 qarig 程序没有连过来。',
      reconciling: '核对记录中',
      paused: '已暂停',
      draining: '暂停派新任务',
      drainingDetail: '恢复之前不接新任务。',
      quotaUsedUp: '额度用完',
      quotaUsedUpDetail: (runtime, resets) => `${runtime}${resets === null ? '' : ` · ${resets} 重置`}`,
      onCredits: '在用付费点数',
      onCreditsDetail: (runtime, resets) => `${runtime}：额度用完${resets === null ? '' : ` · ${resets} 重置`}`,
    },
  },

  checks: {
    heading: '检查项',
    which: '显示哪些检查项',
    all: '全部',
    open: '未通过',
    allPassed: '全部通过。',
    loadFailed: (error) => `检查项加载失败：${error}`,
    added: '新增',
    notReported: '没有上报',
    notReportedYet: '还没上报',
    untested: (what) => `没测到：${what}`,
    detailsMissing: '调度端没有这一项的详细内容。',
    changed: (from, to, by, reason) => (
      <>
        {before(by)}把结论{from === null ? '' : `从“${from}”`}改为<b>“{to}”</b>：{reason}
      </>
    ),
    baseline: { passed: '旧版正常', failed: '旧版也没通过', not_compared: '没和旧版对比' },
    file: { pending: '正在传回', gone: '文件已不在' },
    state: {
      passed: '通过',
      partly: '部分通过',
      failed: '没通过',
      failed_before: '旧版也没通过',
      blocked: '受阻',
      not_tested: '没测',
      none: '没有结果',
    },
    tested: (reported, total) => `已测 ${reported}/${total}`,
    toGo: '还剩',
    changedFiles: (base, n) => `${base} + ${n} 个改动的文件`,
  },
  rounds: {
    summary: (checks, jobs) => `${checks} 个检查项 · ${jobs} 个任务`,
    check: '检查项',
    older: '旧版本',
    notInRound: '这轮没有',
    changed: '改过',
  },

  drawer: {
    task: '任务组',
    agent: 'Agent',
    node: '机器',
    onlyOn: (node) => `只能在${within(node)}上跑`,
    holds: (resources) => `正在用${after(resources.join('、'))}`,
    attempt: (n) => `第 ${n} 次尝试`,
    directory: '目录',
    code: '代码',
    notPushed: (version) => <>未推送：{version}</>,
    unpushedCommits: (n) => `${n} 个提交未推送`,
    disk: '磁盘',
    diskChange: (amount, less, free) => `比开始前${less ? '少' : '多'}了 ${amount} · 剩 ${free}`,
    diskDirectory: (bytes) => `任务目录里 ${bytes}`,
    changedFiles: (n) => `任务改了 ${n} 个文件`,
    files: '文件',
    continues: '接着做',
    newSession: '开了新会话',
    sameSession: 'Agent 记得那次的内容',
    setup: '准备',
    setupFor: '为它准备',
    repairs: '修环境',
    repairFor: '为它修环境',
    setupPassed: (steps) => `${steps} 步都已完成`,
    setupFailed: (name, step, steps) => `停在“${name}”（第 ${step} 步，共 ${steps} 步）`,
    setupEnded: '还没开始就结束了',
    timing: '时间',
    queuedAt: (time) => `${time} 排队`,
    waiting: (duration) => `已等 ${duration}`,
    startedAt: (time) => `${time} 开始`,
    running: (duration) => `已跑 ${duration}`,
    endedAt: (time) => `${time} 结束`,
    ran: (duration) => `共跑 ${duration}`,
    stop: '停止',
    stopRequested: (who, time) => `${before(who)}在 ${time} 要求停止`,

    questionTitle: (time, left) => `${time} 提问 · ${left}内没有回答，任务就会结束`,
    tried: (what) => `已经试过：${what}`,
    answerWith: (command) => <>已通知在等这个任务的一方。你也可以回答：{command}</>,
    quietTitle: (span) => `可能卡住了：${span}没有新步骤`,
    quiet: (since, last) => (
      <>
        {since === null ? '' : `${since} 之后没有动静。`}
        {last !== null && last.call !== null && <>最后一步：{last.call}。</>}
        {last !== null && last.output !== null && <>最后的输出：{last.output}。</>}
        如果它在等的东西不会来了，就停止这个任务。
      </>
    ),
    queued: (waiting) => `${waiting}。有机器能接时会自动开始。`,
    queuedSetup: (waiting) => `${waiting}。都做完后会自动启动 Agent。`,
    lastRejected: (node, reason, detail, time) =>
      `上次在 ${time} 被${within(node)}拒绝（${reason}${detail === null ? '' : `：${detail}`}）。`,
    lost: (node) => `${node === null ? '所在的机器' : before(node)}一直离线，调度端把任务记为丢失。不知道它最后怎样。`,
    lostReported: (node, outcome) =>
      `${node === null ? '所在的机器' : before(node)}一直离线，调度端把任务记为丢失。机器后来报告的结果是：${outcome}。`,
    noError: '没有报告错误信息。',

    finalReport: '最终报告',
    latestMessage: '最新消息',
    result: '结论',
    reportLater: '任务结束后显示最终报告',
    shortened: '内容太长，这里只显示一部分，全文在日志里。',
    stoppedEarly: '任务停止时，Agent 还没写报告。',
    notStarted: '还没有报告：任务还没开始。',
    noReport: 'Agent 没有写报告。',
    noMessage: '还没有报告：Agent 还没发过消息。',

    usage: '用量',
    log: '日志',
    steps: (n) => `${n} 步`,
    jumpToLatest: '跳到最新',
    stepsFailed: (error) => `日志加载失败：${error}`,
  },

  usage: {
    input: '输入',
    cacheRead: '读缓存',
    cacheWrite: '写缓存',
    output: '输出',
    reasoning: '推理',
    model: '模型',
    defaultModel: '默认',
    tokens: (n) => `${n} Token`,
    perRequest: '按每次请求统计',
    totalsOnly: '只有总数',
    reconciled: '已核对，和总数一致',
    mismatch: '和总数对不上',
    notReconciled: '没有核对',
  },

  log: {
    outputContinues: '还在输出',
    collapse: '收起输出',
    showAll: (lines) => `显示全部 ${lines} 行`,
    exit: (code) => `退出码 ${code}`,
    running: '在跑',
    done: '完成',
    failed: '失败',
    change: { added: '新增', modified: '修改', deleted: '删除', renamed: '改名' },
    toolResult: '工具结果',
    more: '展开',
    less: '收起',
    usage: (input, cached, output) => `目前用量：输入 ${input}（其中缓存 ${cached}）· 输出 ${output}`,
    cut: '（内容被截短）',
    image: (alt) => (alt === null ? '[图片]' : `[图片：${alt}]`),
  },
};
