import { afterEach, describe, expect, it } from 'vitest';
import { countsText, versionText } from '../checks';
import { formatAgo, formatClock, formatDuration, formatSpan, formatSpanShort, formatStarted } from '../format';
import { nodeBadges, pauseNotice, runtimeSummary, storageNotice } from '../board';
import { currentActivity, jobTitle, stopRequester, usageNote, waitingText } from '../jobs';
import { finishedJob, makeJob } from '../testing';
import type { JobReport, NodeView, SetupView, WaitingFor } from '../../api/types';
import { detectLang, DICTIONARIES, setLang } from '.';

afterEach(() => setLang('en'));

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;

describe('detectLang', () => {
  it('uses Chinese when it is anywhere among the preferred languages', () => {
    expect(detectLang('', ['zh-CN', 'en-US'])).toBe('zh');
    expect(detectLang('', ['en-US', 'zh-Hans-CN'])).toBe('zh');
    expect(detectLang('', ['zh'])).toBe('zh');
  });

  it('uses English otherwise', () => {
    expect(detectLang('', ['en-US'])).toBe('en');
    expect(detectLang('', ['fr-FR', 'de'])).toBe('en');
    expect(detectLang('', [])).toBe('en');
  });

  it('puts ?lang= first, and ignores values it does not know', () => {
    expect(detectLang('?lang=en', ['zh-CN'])).toBe('en');
    expect(detectLang('?job=7&lang=zh', ['en-US'])).toBe('zh');
    expect(detectLang('?lang=fr', ['zh-CN'])).toBe('zh');
    expect(detectLang('?lang=fr', ['en-US'])).toBe('en');
  });
});

/** Every text of a dictionary by its path; functions are listed as such. */
function texts(value: unknown, path = ''): [string, unknown][] {
  if (typeof value !== 'object' || value === null) return [[path, value]];
  return Object.entries(value).flatMap(([key, inner]) => texts(inner, path === '' ? key : `${path}.${key}`));
}

describe('dictionaries', () => {
  const en = new Map(texts(DICTIONARIES.en));
  const zh = new Map(texts(DICTIONARIES.zh));

  it('have the same texts', () => {
    expect([...zh.keys()].sort()).toEqual([...en.keys()].sort());
    for (const [path, text] of zh) expect(typeof text, path).toBe(typeof en.get(path));
  });

  it('leave no text in English', () => {
    const same = [...zh].filter(([, text]) => typeof text === 'string' && !/\p{Script=Han}/u.test(text)).map(([path]) => path);
    expect(same.sort()).toEqual(['drawer.agent', 'table.agent', 'table.tokens', 'taskHeader.dispatcher.api']);
  });

  it('put a space between Chinese and Latin letters or digits', () => {
    const tight = /\p{Script=Han}[A-Za-z0-9]|[A-Za-z0-9]\p{Script=Han}/u;
    for (const [path, text] of zh) if (typeof text === 'string') expect(text, path).not.toMatch(tight);
  });
});

describe('times', () => {
  it('are unchanged in English', () => {
    expect([42_000, 27 * MINUTE + 14_000, HOUR + 5 * MINUTE].map(formatDuration)).toEqual(['42s', '27m 14s', '1h 05m']);
    expect([45_000, 14 * MINUTE, 2 * HOUR, 80 * MINUTE].map(formatSpan)).toEqual(['45s', '14m', '2h', '1h 20m']);
    expect([45_000, 14 * MINUTE, 2 * HOUR, 80 * MINUTE].map(formatSpanShort)).toEqual(['45s', '14m', '2h', '1h 20m']);
    expect([500, 5_000].map(formatAgo)).toEqual(['just now', '5s ago']);
  });

  it('are written out in Chinese', () => {
    setLang('zh');
    expect([42_000, 27 * MINUTE + 14_000, HOUR + 5 * MINUTE].map(formatDuration)).toEqual(['42 秒', '27 分 14 秒', '1 小时 05 分']);
    expect([45_000, 14 * MINUTE, 2 * HOUR, 80 * MINUTE].map(formatSpan)).toEqual(['45 秒', '14 分钟', '2 小时', '1 小时 20 分钟']);
    expect([45_000, 14 * MINUTE, 2 * HOUR, 80 * MINUTE].map(formatSpanShort)).toEqual(['45 秒', '14 分', '2 小时', '1 小时']);
    expect([500, 14 * MINUTE].map(formatAgo)).toEqual(['刚刚', '14 分钟前']);
  });

  it('have a 24-hour clock and a date in the language', () => {
    const at = new Date(2026, 11, 20, 0, 5);
    const later = new Date(2026, 11, 21, 12, 0).getTime();
    expect(formatStarted(at.toISOString(), later)).toBe('Dec 20 00:05');
    setLang('zh');
    expect(formatStarted(at.toISOString(), later)).toBe('12 月 20 日 00:05');
    expect(formatStarted(at.toISOString(), at.getTime())).toBe('00:05');
    expect(formatClock(new Date(2026, 11, 20, 15, 42).toISOString())).toBe('15:42');
  });
});

describe('sentences in Chinese', () => {
  const wait = (over: Partial<WaitingFor>) =>
    waitingText({
      waitingFor: { reason: 'resource', resource: null, node: 'mac-mini', heldBy: null, resetsAt: null, room: null, ...over },
      setup: null,
    });

  it('say why a job waits', () => {
    setLang('zh');
    expect(waitingText({ waitingFor: null, setup: null })).toBe('等机器空出来');
    expect(wait({ resource: 'phone', heldBy: 7 })).toBe('等 mac-mini 上的 phone · #7 在用');
    expect(wait({ resource: 'phone', node: null })).toBe('等 phone');
    expect(wait({ node: null })).toBe('等设备');
    expect(wait({ resource: '手机', node: '测试机' })).toBe('等测试机上的手机');
    expect(wait({ reason: 'capacity' })).toBe('等 mac-mini 空出位置');
    expect(wait({ reason: 'quota' })).toBe('等 mac-mini 上的 Agent 额度');
    expect(wait({ reason: 'quota', node: null })).toBe('等 Agent 额度');
    expect(wait({ reason: 'screen_locked' })).toBe('mac-mini 的屏幕锁着 · 有人解锁后就会开始');
    expect(wait({ reason: 'disk_low' })).toBe('mac-mini 的磁盘快满了 · 腾出空间后就会开始');
    const room = { neededBytes: 9e9, freeBytes: 7.1e9, keptBytes: 0 };
    expect(wait({ reason: 'disk_low', room })).toBe(
      'mac-mini 只剩 7.1 GB，这个任务的目录要 9.0 GB · 腾出空间后就会开始',
    );
    expect(wait({ reason: 'room', heldBy: 7, room })).toBe('mac-mini 的空间留给了 #7 · 它结束后就会开始');
    expect(wait({ reason: 'logged_out' })).toBe('mac-mini 上的 Agent 没登录 · 有人在那里登录后就会开始');
    expect(wait({ reason: 'draining' })).toBe('mac-mini 暂停派新任务 · 恢复后就会开始');
    expect(wait({ reason: 'node_offline' })).toBe('等 mac-mini 上线');
    expect(wait({ reason: 'rejected' })).toBe('mac-mini 没有接这个任务 · 稍后会再试');
    expect(wait({ reason: 'machine_reserved', heldBy: 7 })).toBe('mac-mini 留给 #7 单独用 · 它结束后就会开始');
    expect(wait({ reason: 'machine_busy', heldBy: 7 })).toBe('要单独用 mac-mini · 等上面的任务结束（#7 等）');
    expect(wait({ reason: 'setup' })).toBe('等准备步骤开始');
  });

  it('say how far the steps before the agent are', () => {
    const setup: SetupView = {
      job: 7, state: 'running', outcome: null, verdict: null, step: 2, steps: 3, name: 'build', stepSince: null, repairs: [], repairing: false,
    };
    const waitingFor: WaitingFor = { reason: 'setup', resource: null, node: 'mac-mini', heldBy: 7, resetsAt: null, room: null };
    expect(waitingText({ waitingFor, setup })).toBe('Setting up: build (step 2 of 3)');
    expect(jobTitle({ title: 'Try it (setup)', setupFor: 8, repairFor: null })).toBe('Try it (setup)');
    setLang('zh');
    expect(waitingText({ waitingFor, setup })).toBe('正在准备：build（第 2 步，共 3 步）');
    expect(jobTitle({ title: 'Try it (setup)', setupFor: 8, repairFor: null })).toBe('Try it（准备）');
    expect(jobTitle({ title: 'Try it (setup)', setupFor: null, repairFor: null })).toBe('Try it (setup)');
    expect(waitingText({ waitingFor, setup: { ...setup, repairing: true } })).toBe('“build”没成功，Agent 正在修环境');
    expect(jobTitle({ title: 'Try it (repair)', setupFor: null, repairFor: 8 })).toBe('Try it（修环境）');
  });

  it('say what a job does and how it ended', () => {
    setLang('zh');
    const at = new Date(2026, 11, 21, 15, 42).toISOString();
    const untrusted = { nowDoing: null, verdictSummary: null, error: null, finalMessage: null, finalMessageTruncated: false };
    const stop = (requestedBy: string) => ({ requestedAt: at, requestedBy, reason: null });
    const text = (job: Parameters<typeof currentActivity>[0]) => currentActivity(job).text;
    expect(text(makeJob({ id: 1, state: 'assigned' }))).toBe('正在 local 上启动');
    expect(text(makeJob({ id: 1, state: 'stopping', stop: stop('board') }))).toBe('正在停止 · 你要求的');
    expect(text(finishedJob(1, at, { outcome: 'stopped', stop: stop('board') }))).toBe('你在 15:42 停止了任务');
    expect(text(finishedJob(1, at, { outcome: 'stopped', stop: stop('codex') }))).toBe('codex 在 15:42 停止了任务');
    expect(text(finishedJob(1, at, { outcome: 'lost', nodeOutcome: 'completed' }))).toBe('和 local 失去联系 · 机器后来报告：完成');
    // What the agent wrote stays; the names of a job's events are the board's to word.
    expect(text(makeJob({ id: 1, untrusted: { ...untrusted, nowDoing: 'cargo test' } }))).toBe('cargo test');
    expect(text(makeJob({ id: 1, untrusted: { ...untrusted, nowDoing: 'turn_started' } }))).toBe('Agent 开始处理');
    expect(stopRequester('toString')).toBe('toString');
  });

  it('describe checks, versions and usage', () => {
    setLang('zh');
    const counts = { total: 5, reported: 3, passed: 1, partly: 0, failed: 1, failedBefore: 1, blocked: 0, notTested: 0, verdict: null, revision: 1 };
    const report = { state: 'running', counts } as JobReport;
    expect(countsText(report)).toBe('已测 3/5 · 通过 1 · 没通过 1 · 旧版也没通过 1 · 还剩 2');
    const local = { base: 'aaaaaaaaaa', branch: null, unpushedCommits: 1, changedFiles: ['a'], changedCount: 1 };
    expect(versionText('bbbbbbbbbb', local)).toBe('aaaaaaa + 1 个改动的文件');
    expect(usageNote({ source: 'per_request', reconciled: false })?.text).toBe('按每次请求统计 · 和总数对不上');
  });

  it('describe machines', () => {
    setLang('zh');
    const node = { online: false, tunnel: null, pausedReason: null, draining: true, quota: [] } as unknown as NodeView;
    expect(nodeBadges(node, 0).map((badge) => badge.text)).toEqual(['离线', '暂停派新任务']);
    const codex = { runtime: 'codex' as const, installed: true, version: '0.180.0', loggedIn: true, billingMode: 'api' as const, models: [], automaticModel: null };
    expect(runtimeSummary(codex)).toBe('Codex 0.180.0 · 按 API 计费');
    expect(DICTIONARIES.zh.nodes.quotaWindow('Codex', 300)).toBe('Codex 5 小时额度');
    expect(DICTIONARIES.zh.nodes.quotaWindow('Codex', 10_080)).toBe('Codex 每周额度');
  });

  it('name the machines a notice is about', () => {
    setLang('zh');
    expect(pauseNotice({ nodes: ['node-a'], since: '' })).toBe('暂停派新任务：正在和 node-a 核对记录');
    expect(pauseNotice({ nodes: ['a', 'b', 'c', 'd', 'e'], since: '' })).toBe('暂停派新任务：正在和 a、b、c 等 5 台机器核对记录');
    const gib = 1024 ** 3;
    expect(
      storageNotice([
        { kind: 'disk_low', node: null, bytes: gib / 2, limit: gib },
        { kind: 'node_limit', node: 'a', bytes: gib, limit: gib },
      ]),
    ).toBe('文件没保存：调度端磁盘只剩 0.5 GiB；a 的文件已达到上限');
  });
});
