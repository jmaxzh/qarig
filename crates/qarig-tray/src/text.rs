//! What the tray says, in Chinese and English.

use serde::{Deserialize, Serialize};

use crate::state::{Doing, Machine, Need, Reason, View};

/// The language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    /// Chinese.
    Zh,
    /// English.
    En,
}

/// The longest text of an agent in a menu or notification, in characters.
const MAX_AGENT_TEXT: usize = 120;

impl Lang {
    /// Chinese for whoever lists it among their languages, in whatever place: many run
    /// Windows in English and read Chinese.
    pub fn of_user<S: AsRef<str>>(languages: impl IntoIterator<Item = S>) -> Self {
        let chinese = |tag: S| {
            let tag = tag.as_ref().to_ascii_lowercase();
            tag == "zh" || tag.starts_with("zh-")
        };
        if languages.into_iter().any(chinese) {
            Self::Zh
        } else {
            Self::En
        }
    }

    /// `zh` or `en`, as the board's `?lang=` takes it.
    pub fn code(self) -> &'static str {
        match self {
            Self::Zh => "zh",
            Self::En => "en",
        }
    }

    fn pick(self, zh: &str, en: &str) -> String {
        match self {
            Self::Zh => zh,
            Self::En => en,
        }
        .to_owned()
    }

    /// The text at the icon.
    pub fn tooltip(self, view: &View) -> String {
        let needs = view.needs.len();
        let text = match (self, view.up, view.running, needs) {
            (Self::Zh, false, ..) => "没有运行".to_owned(),
            (Self::En, false, ..) => "not running".to_owned(),
            (Self::Zh, true, 0, 0) => "没有任务在跑".to_owned(),
            (Self::En, true, 0, 0) => "no jobs running".to_owned(),
            (Self::Zh, true, 0, n) => format!("{n} 件事需要你"),
            (Self::En, true, 0, n) => format!("{n} need you"),
            (Self::Zh, true, r, 0) => format!("{r} 个任务在跑"),
            (Self::En, true, r, 0) => format!("{r} running"),
            (Self::Zh, true, r, n) => format!("{r} 个任务在跑，{n} 件事需要你"),
            (Self::En, true, r, n) => format!("{r} running, {n} need you"),
        };
        format!("qarig · {text}")
    }

    /// What needs a person: a title and what happens next. The menu shows both in one line.
    pub fn need(self, need: &Need) -> (String, String) {
        let machine = |node: &Option<String>| {
            node.clone()
                .unwrap_or_else(|| self.pick("测试机", "The machine"))
        };
        let jobs = need.jobs;
        let waiting = match self {
            Self::Zh => format!("{jobs} 个任务在等"),
            Self::En if jobs == 1 => "1 job waits".to_owned(),
            Self::En => format!("{jobs} jobs wait"),
        };
        match &need.reason {
            Reason::ScreenLocked { node } => match self {
                Self::Zh => (
                    format!("{} 锁着屏", machine(node)),
                    format!("{waiting}，解锁后自动开始"),
                ),
                Self::En => (
                    format!("{} is locked", machine(node)),
                    format!("{waiting} and will start once it is unlocked"),
                ),
            },
            Reason::LoggedOut { node } => match self {
                Self::Zh => (
                    format!("{} 上的 agent 没登录", machine(node)),
                    format!("{waiting}，登录后自动开始"),
                ),
                Self::En => (
                    format!("The agent on {} is not logged in", machine(node)),
                    format!("{waiting} and will start after the login"),
                ),
            },
            Reason::DiskLow { node } => match self {
                Self::Zh => (
                    format!("{} 的磁盘快满了", machine(node)),
                    format!("{waiting}，腾出空间后自动开始"),
                ),
                Self::En => (
                    format!("The disk of {} is nearly full", machine(node)),
                    format!("{waiting} and will start once there is room"),
                ),
            },
            Reason::HereFull => match self {
                Self::Zh => (
                    "这台电脑的空间快用完了".to_owned(),
                    "安装依赖、构建和大量测试，放到有空间的机器上跑：qarig run --local".to_owned(),
                ),
                Self::En => (
                    "This machine runs out of space".to_owned(),
                    "Install, build and test on a machine with room: qarig run --local".to_owned(),
                ),
            },
            Reason::Question { job, text, .. } => (
                match self {
                    Self::Zh => format!("任务 #{job} 需要你回答"),
                    Self::En => format!("Job #{job} needs an answer"),
                },
                short(text),
            ),
            Reason::Offline { node } => match self {
                Self::Zh => (format!("{node} 离线"), waiting),
                Self::En => (format!("{node} is offline"), waiting),
            },
            Reason::Quiet { job, title } => (
                match self {
                    Self::Zh => format!("任务 #{job} 很久没动静"),
                    Self::En => format!("Job #{job} has been quiet for long"),
                },
                short(title),
            ),
        }
    }

    /// A machine's line in the menu.
    pub fn machine(self, machine: &Machine) -> String {
        let mut doing = match (self, machine.doing) {
            (Self::Zh, Doing::Offline) => "离线".to_owned(),
            (Self::En, Doing::Offline) => "offline".to_owned(),
            (Self::Zh, Doing::Running(n)) => format!("在跑 {n} 个"),
            (Self::En, Doing::Running(n)) => format!("{n} running"),
            (Self::Zh, Doing::Locked) => "锁着屏".to_owned(),
            (Self::En, Doing::Locked) => "locked".to_owned(),
            (Self::Zh, Doing::Idle) => "空闲".to_owned(),
            (Self::En, Doing::Idle) => "idle".to_owned(),
        };
        if machine.paused {
            doing.push_str(&self.pick("，已暂停派新任务", ", takes no new jobs"));
        }
        format!("{} · {doing}", machine.name)
    }

    /// Opens the board.
    pub fn open(self) -> String {
        self.pick("打开看板", "Open the board")
    }

    /// The machines' menu.
    pub fn machines(self, online: usize) -> String {
        match self {
            Self::Zh => format!("机器（{online} 台在线）"),
            Self::En => format!("Machines ({online} online)"),
        }
    }

    /// Gives a machine no new jobs.
    pub fn pause(self) -> String {
        self.pick(
            "暂停派新任务（在跑的不受影响）",
            "Give it no new jobs (running ones go on)",
        )
    }

    /// Gives it jobs again.
    pub fn resume(self) -> String {
        self.pick("恢复派新任务", "Give it new jobs again")
    }

    /// Starts the hub.
    pub fn start(self) -> String {
        self.pick("启动 qarig", "Start qarig")
    }

    /// The languages' menu, in both, for whoever reads only one.
    pub fn language() -> &'static str {
        "语言 / Language"
    }

    /// Ends the tray.
    pub fn quit(self) -> String {
        self.pick("退出托盘（任务照常跑）", "Quit the tray (jobs go on)")
    }

    /// Something asked for in the menu did not work.
    pub fn failed(self) -> String {
        self.pick("没有成功", "That did not work")
    }
}

/// The start of an agent's text, in one line.
fn short(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= MAX_AGENT_TEXT {
        return line;
    }
    let start: String = line.chars().take(MAX_AGENT_TEXT).collect();
    format!("{start}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whoever_reads_chinese_gets_it() {
        assert_eq!(Lang::of_user(["en-US", "zh-Hans-CN"]), Lang::Zh);
        assert_eq!(Lang::of_user(["zh"]), Lang::Zh);
        assert_eq!(Lang::of_user(["en-US", "de"]), Lang::En);
        assert_eq!(Lang::of_user(Vec::<String>::new()), Lang::En);
    }

    #[test]
    fn needs_say_what_happens_next() {
        let need = Need {
            reason: Reason::ScreenLocked {
                node: Some("mac-mini".to_owned()),
            },
            job: 7,
            jobs: 1,
        };
        let (title, text) = Lang::Zh.need(&need);
        assert_eq!(
            (title.as_str(), text.as_str()),
            ("mac-mini 锁着屏", "1 个任务在等，解锁后自动开始")
        );
        let (title, text) = Lang::En.need(&need);
        assert_eq!(title, "mac-mini is locked");
        assert_eq!(text, "1 job waits and will start once it is unlocked");
    }

    #[test]
    fn an_agents_text_is_one_short_line() {
        assert_eq!(short("Which\n account?"), "Which account?");
        assert_eq!(short(&"长".repeat(500)).chars().count(), MAX_AGENT_TEXT + 1);
    }
}
