//! How things stand, from the board's events: what runs, what needs a person, and what to say
//! about it once.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use qarig_protocol::Timestamp;
use qarig_protocol::api::{BoardEvent, JobView, NodeView, WaitReason};
use qarig_protocol::domain::JobState;

/// The dispatching agent answers its job's questions itself. The person is told when it has
/// not done so for this long.
const QUESTION_PATIENCE: Duration = Duration::from_secs(3 * 60);

/// What needs a person is said again only after it was gone for this long: a connection that
/// breaks for a moment is not a new event.
const FORGET_AFTER: Duration = Duration::from_secs(60);

/// What the icon shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The hub does not answer.
    Down,
    /// No job runs.
    Idle,
    /// Jobs run.
    Running,
    /// Something waits for a person.
    NeedsYou,
}

/// Why a person is needed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    /// Jobs wait for the machine's screen to be unlocked.
    ScreenLocked { node: Option<String> },
    /// Jobs wait for the agent to be logged in on the machine.
    LoggedOut { node: Option<String> },
    /// Jobs wait for room on the machine's disk.
    DiskLow { node: Option<String> },
    /// This machine, which jobs are dispatched from, runs out of space.
    HereFull,
    /// A job's agent asks something, and nobody answered.
    Question {
        job: u64,
        question: u32,
        text: String,
    },
    /// A machine is offline that jobs wait for or ran on.
    Offline { node: String },
    /// A job's agent has done nothing for long.
    Quiet { job: u64, title: String },
}

impl Reason {
    /// Whether it is worth interrupting for. The rest only changes the icon.
    pub fn interrupts(&self) -> bool {
        !matches!(self, Self::Offline { .. } | Self::Quiet { .. })
    }
}

/// Something that needs a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    /// Why.
    pub reason: Reason,
    /// The first job concerned: what a click opens; 0 when it is not about a job.
    pub job: u64,
    /// How many jobs are.
    pub jobs: u32,
}

/// A machine, for the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    /// Its name.
    pub name: String,
    /// What it does.
    pub doing: Doing,
    /// Whether it takes no new jobs because somebody said so.
    pub paused: bool,
}

/// What a machine does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doing {
    /// It is not connected.
    Offline,
    /// It runs that many jobs.
    Running(u32),
    /// Its screen is locked, and nothing runs.
    Locked,
    /// Nothing.
    Idle,
}

/// Everything the icon and its menu show.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct View {
    /// Whether the hub answers.
    pub up: bool,
    /// Jobs that run.
    pub running: u32,
    /// What needs a person, the interrupting ones first.
    pub needs: Vec<Need>,
    /// The machines, the hub's own last.
    pub machines: Vec<Machine>,
}

impl View {
    /// What the icon shows.
    pub fn status(&self) -> Status {
        if !self.up {
            Status::Down
        } else if !self.needs.is_empty() {
            Status::NeedsYou
        } else if self.running > 0 {
            Status::Running
        } else {
            Status::Idle
        }
    }
}

/// The unfinished jobs and the machines, as the hub's events describe them.
#[derive(Debug, Default)]
pub struct Model {
    jobs: BTreeMap<u64, JobView>,
    nodes: BTreeMap<String, NodeView>,
    here_full: bool,
}

/// How much more than needed has to be free before this machine counts as having room again, so that
/// it is not said anew whenever a file comes or goes.
const SPARE_BYTES: u64 = 2 << 30;

impl Model {
    /// Takes over how much is free on the fullest disk work on this machine fills, and how much
    /// there should be (0: it does not matter).
    pub fn free_here(&mut self, free: Option<u64>, room: u64) {
        self.here_full = match free {
            Some(free) if self.here_full => free < room.saturating_add(SPARE_BYTES),
            Some(free) => free < room,
            None => false,
        } && room > 0;
    }

    /// Takes over what an event says.
    pub fn apply(&mut self, event: BoardEvent) {
        match event {
            BoardEvent::Snapshot { snapshot } => {
                self.jobs.clear();
                self.nodes.clear();
                for job in snapshot.jobs {
                    self.job(job);
                }
                for node in snapshot.nodes {
                    self.nodes.insert(node.name.to_string(), node);
                }
            }
            BoardEvent::Job { job } => self.job(job),
            BoardEvent::Node { node } => {
                self.nodes.insert(node.name.to_string(), node);
            }
            _ => {}
        }
    }

    fn job(&mut self, job: JobView) {
        if job.state == JobState::Finished {
            self.jobs.remove(&job.id.get());
        } else {
            self.jobs.insert(job.id.get(), job);
        }
    }

    /// What to show at `now` (the hub's clock, which is this machine's).
    pub fn view(&self, now: &Timestamp) -> View {
        let mut reasons: BTreeMap<Reason, Vec<u64>> = BTreeMap::new();
        for (id, job) in &self.jobs {
            if let Some(reason) = self.reason(*id, job, now) {
                reasons.entry(reason).or_default().push(*id);
            }
        }
        let mut needs: Vec<Need> = reasons
            .into_iter()
            .map(|(reason, jobs)| Need {
                reason,
                job: jobs[0],
                jobs: u32::try_from(jobs.len()).unwrap_or(u32::MAX),
            })
            .collect();
        if self.here_full {
            needs.push(Need {
                reason: Reason::HereFull,
                job: 0,
                jobs: 0,
            });
        }
        needs.sort_by_key(|need| !need.reason.interrupts());
        let mut nodes: Vec<&NodeView> = self.nodes.values().collect();
        nodes.sort_by_key(|node| node.local);
        let running = |job: &&JobView| matches!(job.state, JobState::Running | JobState::Stopping);
        View {
            up: true,
            running: u32::try_from(self.jobs.values().filter(running).count()).unwrap_or(u32::MAX),
            needs,
            machines: nodes.into_iter().map(machine).collect(),
        }
    }

    fn reason(&self, id: u64, job: &JobView, now: &Timestamp) -> Option<Reason> {
        if let Some(question) = &job.question {
            let waited = now.unix_millis() - question.asked_at.unix_millis();
            let patience = i128::try_from(QUESTION_PATIENCE.as_millis()).unwrap_or(i128::MAX);
            return (waited >= patience).then(|| Reason::Question {
                job: id,
                question: question.question,
                text: question.untrusted_text.clone(),
            });
        }
        let offline = |name: &str| {
            let node = self.nodes.get(name)?;
            (!node.online).then(|| Reason::Offline {
                node: name.to_owned(),
            })
        };
        if job.state != JobState::Queued {
            if let Some(reason) = job.node.as_ref().and_then(|n| offline(n.as_str())) {
                return Some(reason);
            }
            return job.quiet_since.as_ref().map(|_| Reason::Quiet {
                job: id,
                title: job.title.clone(),
            });
        }
        let waiting = job.waiting_for.as_ref()?;
        let node = waiting.node.as_ref().or(job.target_node.as_ref());
        match waiting.reason {
            WaitReason::ScreenLocked => Some(Reason::ScreenLocked {
                node: node.map(ToString::to_string),
            }),
            WaitReason::LoggedOut => Some(Reason::LoggedOut {
                node: node.map(ToString::to_string),
            }),
            WaitReason::DiskLow => Some(Reason::DiskLow {
                node: node.map(ToString::to_string),
            }),
            WaitReason::NodeOffline => node.and_then(|n| offline(n.as_str())),
            _ => None,
        }
    }
}

fn machine(node: &NodeView) -> Machine {
    let doing = if !node.online {
        Doing::Offline
    } else if node.running > 0 {
        Doing::Running(node.running)
    } else if node.resources.iter().any(|resource| resource.locked) {
        Doing::Locked
    } else {
        Doing::Idle
    };
    Machine {
        name: node.name.to_string(),
        doing,
        paused: node.draining,
    }
}

/// Says each thing once.
#[derive(Debug, Default)]
pub struct Said(BTreeMap<Reason, Instant>);

impl Said {
    /// The needs in `view` to tell the person about now.
    pub fn news(&mut self, view: &View, now: Instant) -> Vec<Need> {
        if !view.up {
            // Unknown is not gone.
            for seen in self.0.values_mut() {
                *seen = now;
            }
            return Vec::new();
        }
        let mut news = Vec::new();
        for need in view.needs.iter().filter(|need| need.reason.interrupts()) {
            if self.0.insert(need.reason.clone(), now).is_none() {
                news.push(need.clone());
            }
        }
        self.0
            .retain(|_, seen| now.saturating_duration_since(*seen) < FORGET_AFTER);
        news
    }
}

#[cfg(test)]
mod tests {
    use qarig_protocol::api::BoardEvent;
    use serde_json::{Value, json};

    use super::*;

    fn at(minute: i64) -> Timestamp {
        Timestamp::from_unix_millis(1_800_000_000_000 + minute * 60_000)
            .unwrap_or_else(|e| panic!("{e}"))
    }

    fn event(value: Value) -> BoardEvent {
        serde_json::from_value(value).unwrap_or_else(|e| panic!("{e}"))
    }

    fn job(id: u64, more: Value) -> BoardEvent {
        let mut job = json!({
            "id": id, "task": "t", "title": format!("Job {id}"), "agent": "tester",
            "runtime": "codex", "files": [], "saved": [], "state": "running", "attempts": 1,
            "queuedAt": at(0), "usage": { "source": "none", "reconciled": null },
            "untrusted": { "finalMessageTruncated": false },
        });
        if let (Some(job), Value::Object(more)) = (job.as_object_mut(), more) {
            job.extend(more);
        }
        event(json!({ "type": "job", "job": job }))
    }

    fn node(name: &str, more: Value) -> BoardEvent {
        let mut node = json!({
            "name": name, "online": true, "local": false, "priority": 1, "maxParallel": 2,
            "running": 0, "acceptsNewWork": true, "draining": false, "labels": [],
            "resources": [], "runtimes": [], "rateLimits": [], "quota": [],
        });
        if let (Some(node), Value::Object(more)) = (node.as_object_mut(), more) {
            node.extend(more);
        }
        event(json!({ "type": "node", "node": node }))
    }

    fn model(events: impl IntoIterator<Item = BoardEvent>) -> Model {
        let mut model = Model::default();
        for event in events {
            model.apply(event);
        }
        model
    }

    fn waits(id: u64, reason: &str, node: &str) -> BoardEvent {
        let waiting = json!({ "reason": reason, "node": node });
        job(id, json!({ "state": "queued", "waitingFor": waiting }))
    }

    #[test]
    fn the_icon_follows_the_jobs() {
        let mut model = model([node("mac", json!({}))]);
        assert_eq!(View::default().status(), Status::Down);
        assert_eq!(model.view(&at(0)).status(), Status::Idle);
        model.apply(job(1, json!({})));
        assert_eq!(model.view(&at(0)).status(), Status::Running);
        model.apply(waits(2, "screen_locked", "mac"));
        assert_eq!(model.view(&at(0)).status(), Status::NeedsYou);
        model.apply(job(2, json!({ "state": "finished", "outcome": "stopped" })));
        assert_eq!(model.view(&at(0)).status(), Status::Running);
        model.apply(job(
            1,
            json!({ "state": "finished", "outcome": "completed" }),
        ));
        assert_eq!(model.view(&at(0)).status(), Status::Idle);
    }

    #[test]
    fn jobs_that_wait_for_the_same_are_one_need() {
        let model = model([
            node("mac", json!({})),
            waits(3, "screen_locked", "mac"),
            waits(4, "screen_locked", "mac"),
            waits(5, "resource", "mac"),
        ]);
        let needs = model.view(&at(0)).needs;
        assert_eq!(needs.len(), 1);
        assert_eq!((needs[0].job, needs[0].jobs), (3, 2));
    }

    #[test]
    fn a_question_is_first_left_to_the_dispatching_agent() {
        let question = json!({
            "question": 1, "askedAt": at(0), "expiresAt": at(30), "untrustedText": "Which?",
        });
        let model = model([job(1, json!({ "question": question }))]);
        assert_eq!(model.view(&at(2)).status(), Status::Running);
        let view = model.view(&at(3));
        assert_eq!(view.status(), Status::NeedsYou);
        assert!(view.needs[0].reason.interrupts());
    }

    #[test]
    fn this_machine_running_full_is_said_once_until_there_is_room_again() {
        let gib = |n: u64| Some(n << 30);
        let mut model = model([]);
        let mut said = Vec::new();
        for (free, full) in [
            (gib(16), false),
            (gib(14), true),
            (gib(16), true),
            (gib(18), false),
            (gib(3), true),
            (None, false),
        ] {
            model.free_here(free, 15 << 30);
            let needs = model.view(&at(0)).needs;
            assert_eq!(needs.len(), usize::from(full), "{free:?}");
            said.extend(needs);
        }
        assert!(
            said.iter()
                .all(|need| need.reason == Reason::HereFull && need.reason.interrupts())
        );
        model.free_here(gib(1), 0);
        assert_eq!(model.view(&at(0)).needs, []);
    }

    #[test]
    fn an_offline_machine_counts_only_when_jobs_need_it() {
        let off = json!({ "online": false });
        let mut model = model([node("mac", off.clone()), node("win", off)]);
        assert_eq!(model.view(&at(0)).status(), Status::Idle);
        model.apply(job(1, json!({ "node": "win" })));
        model.apply(waits(2, "node_offline", "win"));
        let view = model.view(&at(0));
        assert_eq!(view.needs.len(), 1);
        assert!(!view.needs[0].reason.interrupts());
        assert_eq!(Said::default().news(&view, Instant::now()), []);
    }

    #[test]
    fn each_thing_is_said_once() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let locked = model([waits(1, "screen_locked", "mac")]).view(&at(0));
        let free = model([]).view(&at(0));
        let mut said = Said::default();
        assert_eq!(said.news(&locked, start).len(), 1);
        assert_eq!(said.news(&locked, after(10)).len(), 0);
        // Another job that waits for the same.
        let more = model([
            waits(1, "screen_locked", "mac"),
            waits(2, "screen_locked", "mac"),
        ]);
        assert_eq!(said.news(&more.view(&at(0)), after(20)).len(), 0);
        // The hub restarts.
        assert_eq!(said.news(&View::default(), after(500)).len(), 0);
        assert_eq!(said.news(&locked, after(510)).len(), 0);
        // Gone for a moment, then for long.
        assert_eq!(said.news(&free, after(520)).len(), 0);
        assert_eq!(said.news(&locked, after(530)).len(), 0);
        assert_eq!(said.news(&free, after(600)).len(), 0);
        assert_eq!(said.news(&locked, after(610)).len(), 1);
    }

    #[test]
    fn the_hubs_own_machine_comes_last() {
        let locked = json!([{ "name": "screen", "state": "busy", "locked": true }]);
        let model = model([
            node("a-hub", json!({ "local": true })),
            node("mac", json!({ "resources": locked })),
            node("win", json!({ "running": 2, "draining": true })),
        ]);
        let machines = model.view(&at(0)).machines;
        let names: Vec<_> = machines.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["mac", "win", "a-hub"]);
        assert_eq!(machines[0].doing, Doing::Locked);
        assert_eq!(
            (machines[1].doing, machines[1].paused),
            (Doing::Running(2), true)
        );
    }
}
