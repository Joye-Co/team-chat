//! The live look (status and emotion) a member's character shows.
//!
//! [`status_of`] and [`look_of`] are the rules; [`StatusTracker`] collects
//! their inputs from the provider's snapshots and change batches and publishes
//! the result in the [`StatusBoard`] global, which avatars read while they
//! render.
//!
//! The rule for a bot, across all its topics and runs, first match wins
//! (needs input > error > working > idle):
//! 1. offline: the bot is not present (not online, or deactivated);
//! 2. needs-input: a topic it owns waits on a person (`waiting_answer`,
//!    `waiting_review`), one of its runs waits (`waiting`), or it posted an
//!    ask or draft card (`warning` tone with buttons) that nobody answered
//!    yet, in a topic that is not done;
//! 3. error: a topic it owns is `blocked`, one of its runs is `blocked`, or
//!    its newest run in a topic that is not done failed;
//! 4. working: one of its runs is active, or it is writing a streaming
//!    message;
//! 5. success: for [`SUCCESS_FOR`] after its streaming reply ends or a topic
//!    it owns becomes `done`;
//! 6. idle.
//!
//! The face follows the status ([`Emotion::of_status`]), told apart where the
//! tracker knows more:
//! - working: think while its runs are only created (it reads the task),
//!   focus once one runs or it writes;
//! - needs input: shy when a topic it owns waits for a review of its work,
//!   curious when it asks;
//! - success: celebrate when a topic it owns becomes done, happy when a reply
//!   ends;
//! - error: aggrieved when it is stuck in two or more places, puzzled in one;
//! - idle calm, offline sleepy.
//!
//! Runs are read at start for the topics that are not done and again on
//! each `Change::Runs`. A person with a character shows idle or offline.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{App, AppContext as _, Context, Entity, Global, Subscription};

use super::{CharacterStatus, Emotion, Look};
use crate::{
    app::{ChangeHub, Changes},
    data::{
        Change, ChatProvider, GroupId, Member, MemberId, Millis, RunStatus, TopicId, TopicStatus,
    },
};

/// How long a bot shows success after a run or a topic ends.
pub const SUCCESS_FOR: Duration = Duration::from_secs(8);
/// At start, topics active this recently are checked for streaming replies.
const RECENT_MS: Millis = 60 * 60 * 1000;
/// Messages read at the end of a topic to find streaming replies.
const TAIL: usize = 4;
/// Messages read at the end of a topic to find unanswered ask and draft cards.
const ASK_TAIL: usize = 30;

/// What is known about one member, the inputs of [`status_of`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signals {
    pub bot: bool,
    pub present: bool,
    /// Writing a streaming message, or one of its runs is active.
    pub streaming: bool,
    pub waits_on_person: bool,
    pub blocked: bool,
    pub recent_success: bool,
    /// Its active runs are all only created: it has not started writing.
    pub starting: bool,
    /// A topic it owns waits for a review.
    pub waits_on_review: bool,
    /// Its recent success is a topic that became done.
    pub finished_topic: bool,
    /// How many places it is stuck in (blocked or failed runs and topics).
    pub stuck: u8,
}

/// The status rule (see the module docs).
pub fn status_of(s: Signals) -> CharacterStatus {
    if !s.present {
        CharacterStatus::Offline
    } else if !s.bot {
        CharacterStatus::Idle
    } else if s.waits_on_person {
        CharacterStatus::NeedsInput
    } else if s.blocked {
        CharacterStatus::Error
    } else if s.streaming {
        CharacterStatus::Working
    } else if s.recent_success {
        CharacterStatus::Success
    } else {
        CharacterStatus::Idle
    }
}

/// The look rule: the status, and the face that tells its case apart (see the
/// module docs).
pub fn look_of(s: Signals) -> Look {
    let status = status_of(s);
    let emotion = match status {
        CharacterStatus::Working if s.starting => Emotion::Think,
        CharacterStatus::NeedsInput if s.waits_on_review => Emotion::Shy,
        CharacterStatus::Success if s.finished_topic => Emotion::Celebrate,
        CharacterStatus::Error if s.stuck >= 2 => Emotion::Aggrieved,
        _ => Emotion::of_status(status),
    };
    Look { status, emotion }
}

/// The status of a member for whom the tracker has no entry yet.
#[allow(dead_code)]
pub fn fallback(member: &Member) -> CharacterStatus {
    status_of(Signals {
        present: member.online && !member.deactivated,
        ..Signals::default()
    })
}

/// The looks avatars draw. Set by [`StatusTracker`].
#[derive(Clone, Debug, Default)]
pub struct StatusBoard {
    looks: HashMap<MemberId, Look>,
}

impl Global for StatusBoard {}

impl StatusBoard {
    #[cfg(test)]
    pub fn get(&self, member_id: &str) -> Option<CharacterStatus> {
        self.looks.get(member_id).map(|l| l.status)
    }

    pub fn get_look(&self, member_id: &str) -> Option<Look> {
        self.looks.get(member_id).copied()
    }

    /// The look of a member by id and presence flags without cloning `Member`.
    pub fn look_by_id(cx: &App, member_id: &str, online: bool, deactivated: bool) -> Look {
        cx.try_global::<StatusBoard>()
            .and_then(|b| b.get_look(member_id))
            .unwrap_or_else(|| {
                status_of(Signals {
                    present: online && !deactivated,
                    ..Signals::default()
                })
                .into()
            })
    }

    /// The look of a member: the board's entry, else [`fallback`] with its
    /// default face.
    #[allow(dead_code)]
    pub fn look(cx: &App, member: &Member) -> Look {
        Self::look_by_id(cx, &member.id, member.online, member.deactivated)
    }
}

/// A topic owned by a member, as far as the status needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Owned {
    topic_id: TopicId,
    owner: MemberId,
    status: TopicStatus,
}

/// Collects the inputs of [`status_of`] from the provider and keeps the
/// [`StatusBoard`] current.
pub struct StatusTracker {
    provider: Arc<dyn ChatProvider>,
    owned: HashMap<GroupId, Vec<Owned>>,
    streaming: HashMap<(GroupId, TopicId), HashSet<MemberId>>,
    /// The status of each bot's newest run, per topic.
    runs: HashMap<(GroupId, TopicId), HashMap<MemberId, RunStatus>>,
    /// Bots with an unanswered ask or draft card, per topic.
    asks: HashMap<(GroupId, TopicId), HashSet<MemberId>>,
    success_until: HashMap<MemberId, Instant>,
    /// Bots whose recent success is a topic that became done.
    finished: HashSet<MemberId>,
    _changes: Subscription,
}

impl StatusTracker {
    /// Starts tracking and sets the [`StatusBoard`] global.
    pub fn start(
        provider: &Arc<dyn ChatProvider>,
        hub: &Entity<ChangeHub>,
        cx: &mut App,
    ) -> Entity<StatusTracker> {
        let provider = provider.clone();
        let hub = hub.clone();
        cx.new(|cx| {
            let changes = cx.subscribe(&hub, |this: &mut Self, _, changes: &Changes, cx| {
                this.apply(changes, cx)
            });
            let mut this = StatusTracker {
                provider,
                owned: HashMap::new(),
                streaming: HashMap::new(),
                runs: HashMap::new(),
                asks: HashMap::new(),
                success_until: HashMap::new(),
                finished: HashSet::new(),
                _changes: changes,
            };
            this.scan_all();
            this.publish(cx);
            this
        })
    }

    fn scan_all(&mut self) {
        let now = crate::selftest::clock::utc_now().timestamp_millis();
        self.runs = self.provider.all_newest_run_statuses();
        for group in self.provider.groups() {
            let topics = self.provider.topics(&group.id);
            for t in &topics {
                let streaming_tail = if now - t.last_activity_at <= RECENT_MS {
                    TAIL
                } else {
                    0
                };
                let ask_tail = if t.status != TopicStatus::Done {
                    ASK_TAIL
                } else {
                    0
                };
                if streaming_tail > 0 || ask_tail > 0 {
                    self.read_topic_signals(&group.id, &t.id, streaming_tail, ask_tail);
                }
            }
            self.owned.insert(group.id.clone(), owned_of(&topics));
        }
    }

    /// Reads both streaming replies and unanswered ask/draft cards in a single pass.
    /// Returns `(previous_streaming, changed)`.
    fn read_topic_signals(
        &mut self,
        group_id: &str,
        topic_id: &str,
        streaming_tail: usize,
        ask_tail: usize,
    ) -> (HashSet<MemberId>, bool) {
        let (now_streaming, waiting_asks) =
            self.provider
                .topic_bot_signals(group_id, topic_id, streaming_tail, ask_tail);
        let key = (group_id.to_string(), topic_id.to_string());
        let asks_changed = if ask_tail == 0 || waiting_asks.is_empty() {
            self.asks.remove(&key).is_some()
        } else {
            self.asks.insert(key.clone(), waiting_asks.clone()) != Some(waiting_asks)
        };
        let (before, streaming_changed) = if streaming_tail == 0 {
            (self.streaming.get(&key).cloned().unwrap_or_default(), false)
        } else if now_streaming.is_empty() {
            match self.streaming.remove(&key) {
                Some(prev) => (prev, true),
                None => (HashSet::new(), false),
            }
        } else {
            let prev = self.streaming.insert(key, now_streaming.clone());
            let changed = prev.as_ref() != Some(&now_streaming);
            (prev.unwrap_or_default(), changed)
        };
        (before, asks_changed || streaming_changed)
    }

    /// The status of each bot's newest run in a topic (runs come newest
    /// first). Returns `true` when `self.runs` changed.
    fn read_runs(&mut self, group_id: &str, topic_id: &str) -> bool {
        let mut newest: HashMap<MemberId, RunStatus> = HashMap::new();
        for run in self.provider.runs(group_id, topic_id) {
            newest.entry(run.bot_id).or_insert(run.status);
        }
        let key = (group_id.to_string(), topic_id.to_string());
        if newest.is_empty() {
            self.runs.remove(&key).is_some()
        } else {
            self.runs.insert(key, newest.clone()) != Some(newest)
        }
    }

    fn apply(&mut self, changes: &Changes, cx: &mut Context<Self>) {
        let mut ended: Vec<MemberId> = Vec::new();
        let mut finished: Vec<MemberId> = Vec::new();
        let mut dirty = false;
        for change in &changes.0 {
            match change {
                Change::Messages { group_id, topic_id } => {
                    let done = self
                        .provider
                        .topic(group_id, topic_id)
                        .is_some_and(|t| t.status == TopicStatus::Done);
                    let ask_tail = if done { 0 } else { ASK_TAIL };
                    let (before, changed) =
                        self.read_topic_signals(group_id, topic_id, TAIL, ask_tail);
                    dirty |= changed;
                    let key = (group_id.clone(), topic_id.clone());
                    let after = self.streaming.get(&key).cloned().unwrap_or_default();
                    ended.extend(before.difference(&after).cloned());
                }
                Change::Runs { group_id, topic_id } => {
                    dirty |= self.read_runs(group_id, topic_id);
                }
                Change::Topics { group_id } => {
                    let next = owned_of(&self.provider.topics(group_id));
                    let before = self.owned.insert(group_id.clone(), next.clone());
                    dirty |= before.as_ref() != Some(&next);
                    finished.extend(newly_done(before.as_deref().unwrap_or(&[]), &next));
                }
                Change::Groups | Change::Session => {
                    dirty = true;
                    for group in self.provider.groups() {
                        if !self.owned.contains_key(&group.id) {
                            let topics = self.provider.topics(&group.id);
                            self.owned.insert(group.id.clone(), owned_of(&topics));
                        }
                    }
                }
                Change::Members => {
                    dirty = true;
                }
                _ => {}
            }
        }
        if !ended.is_empty() || !finished.is_empty() {
            dirty = true;
            let until = cx.background_executor().now() + SUCCESS_FOR;
            for id in &ended {
                // A reply that ends replaces an earlier topic's celebration.
                self.finished.remove(id);
                self.success_until.insert(id.clone(), until);
            }
            for id in finished {
                self.finished.insert(id.clone());
                self.success_until.insert(id, until);
            }
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SUCCESS_FOR).await;
                this.update(cx, |this, cx| this.publish(cx)).ok();
            })
            .detach();
        }
        let now = cx.background_executor().now();
        if dirty || self.success_until.values().any(|&t| t <= now) {
            self.publish(cx);
        }
    }

    /// The signals of every member with a character or a bot.
    fn signals(&self, members: &[Member], now: Instant) -> HashMap<MemberId, Signals> {
        let mut out: HashMap<MemberId, Signals> = members
            .iter()
            .map(|m| {
                let recent_success = self.success_until.get(&m.id).is_some_and(|&t| t > now);
                let s = Signals {
                    bot: m.is_bot(),
                    present: m.online && !m.deactivated,
                    recent_success,
                    finished_topic: recent_success && self.finished.contains(&m.id),
                    ..Signals::default()
                };
                (m.id.clone(), s)
            })
            .collect();
        // Writing: a streaming message or a running run. Only created runs are
        // `starting` until one of these shows.
        let mut writing: HashSet<&str> = HashSet::new();
        for bots in self.streaming.values() {
            for id in bots {
                writing.insert(id);
                if let Some(s) = out.get_mut(id) {
                    s.streaming = true;
                }
            }
        }
        let done: HashSet<(&str, &str)> = self
            .owned
            .iter()
            .flat_map(|(g, topics)| {
                topics
                    .iter()
                    .filter(|t| t.status == TopicStatus::Done)
                    .map(move |t| (g.as_str(), t.topic_id.as_str()))
            })
            .collect();
        for ((group_id, topic_id), bots) in &self.runs {
            for (id, status) in bots {
                let Some(s) = out.get_mut(id) else { continue };
                match status {
                    RunStatus::Waiting => s.waits_on_person = true,
                    RunStatus::Blocked => {
                        s.blocked = true;
                        s.stuck = s.stuck.saturating_add(1);
                    }
                    RunStatus::Failed
                        if !done.contains(&(group_id.as_str(), topic_id.as_str())) =>
                    {
                        s.blocked = true;
                        s.stuck = s.stuck.saturating_add(1);
                    }
                    RunStatus::Created => {
                        s.streaming = true;
                        if !writing.contains(id.as_str()) {
                            s.starting = true;
                        }
                    }
                    RunStatus::Running => {
                        s.streaming = true;
                        writing.insert(id);
                    }
                    _ => {}
                }
            }
        }
        for ((group_id, topic_id), bots) in &self.asks {
            if done.contains(&(group_id.as_str(), topic_id.as_str())) {
                continue;
            }
            for id in bots {
                if let Some(s) = out.get_mut(id) {
                    s.waits_on_person = true;
                }
            }
        }
        for topic in self.owned.values().flatten() {
            if let Some(s) = out.get_mut(&topic.owner) {
                match topic.status {
                    TopicStatus::WaitingAnswer => s.waits_on_person = true,
                    TopicStatus::WaitingReview => {
                        s.waits_on_person = true;
                        s.waits_on_review = true;
                    }
                    TopicStatus::Blocked => {
                        s.blocked = true;
                        s.stuck = s.stuck.saturating_add(1);
                    }
                    _ => {}
                }
            }
        }
        // A bot writing anywhere has started, whatever order its runs came in.
        for id in writing {
            if let Some(s) = out.get_mut(id) {
                s.starting = false;
            }
        }
        out
    }

    fn publish(&mut self, cx: &mut Context<Self>) {
        // The executor's clock, so tests can move it.
        let now = cx.background_executor().now();
        self.success_until.retain(|_, t| *t > now);
        let success_until = &self.success_until;
        self.finished.retain(|id| success_until.contains_key(id));
        let members = self.provider.members();
        let looks: HashMap<MemberId, Look> = self
            .signals(&members, now)
            .into_iter()
            .map(|(id, s)| (id, look_of(s)))
            .collect();
        let changed = cx
            .try_global::<StatusBoard>()
            .is_none_or(|b| b.looks != looks);
        if changed {
            cx.set_global(StatusBoard { looks });
            cx.refresh_windows();
        }
    }
}

fn owned_of(topics: &[crate::data::Topic]) -> Vec<Owned> {
    topics
        .iter()
        .filter_map(|t| {
            t.owner_id.as_ref().map(|owner| Owned {
                topic_id: t.id.clone(),
                owner: owner.clone(),
                status: t.status,
            })
        })
        .collect()
}

/// Owners of topics that became `done` between two snapshots of a group.
fn newly_done(before: &[Owned], after: &[Owned]) -> Vec<MemberId> {
    after
        .iter()
        .filter(|t| t.status == TopicStatus::Done)
        .filter(|t| {
            before
                .iter()
                .any(|b| b.topic_id == t.topic_id && b.status != TopicStatus::Done)
        })
        .map(|t| t.owner.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::{app::Services, fake::FakeProvider};

    #[gpui::test]
    fn the_fake_roster_shows_live_statuses(cx: &mut TestAppContext) {
        use CharacterStatus::*;
        let provider = FakeProvider::new();
        let dyn_provider: Arc<dyn ChatProvider> = provider.clone();
        let _services = cx.update(|cx| Services::new(dyn_provider, cx));
        cx.run_until_parked();
        let status =
            |cx: &mut TestAppContext, id: &str| cx.read(|cx| cx.global::<StatusBoard>().get(id));
        // Pocket streams the release notes; Forge runs in t-login; Jojo owns
        // a blocked topic; Ledger is offline. Watch owns a blocked topic too,
        // but its ask card in the card samples waits for an answer, and
        // Taro's draft card waits for a review: needs input wins.
        assert_eq!(status(cx, "m-docs"), Some(Working));
        assert_eq!(status(cx, "m-coder"), Some(Working));
        assert_eq!(status(cx, "m-deploy"), Some(Error));
        assert_eq!(status(cx, "m-ledger"), Some(Offline));
        assert_eq!(status(cx, "m-sentry"), Some(NeedsInput));
        assert_eq!(status(cx, "m-taro"), Some(NeedsInput));

        // Joye answers the ask: Watch shows its blocked topic again.
        let ask = cx.read(|_| {
            use crate::views::cards::samples as cs;
            provider
                .messages(cs::GROUP, cs::TOPIC, 50)
                .messages
                .iter()
                .rev()
                .find(|m| m.author_id == "m-sentry")
                .map(|m| m.id.clone())
                .unwrap()
        });
        {
            use crate::views::cards::samples as cs;
            provider.press_card_action(cs::GROUP, cs::TOPIC, &ask, "after-scout");
        }
        cx.run_until_parked();
        assert_eq!(status(cx, "m-sentry"), Some(Error));
        assert_eq!(status(cx, "m-tata"), Some(Idle));
        assert_eq!(status(cx, "m-reviewer"), Some(Idle));
        // People show presence only.
        assert_eq!(status(cx, crate::fake::ME), Some(Idle));
        assert_eq!(status(cx, "m-lixue"), Some(Offline));

        // Watch's blocked topic becomes done: success for a while, then idle.
        provider.set_topic_status("g-ops", "t-alert", TopicStatus::Done, vec![]);
        cx.run_until_parked();
        assert_eq!(status(cx, "m-sentry"), Some(Success));
        let look = cx.read(|cx| cx.global::<StatusBoard>().get_look("m-sentry"));
        assert_eq!(look.map(|l| l.emotion), Some(Emotion::Celebrate));
        cx.executor()
            .advance_clock(SUCCESS_FOR + Duration::from_millis(100));
        cx.run_until_parked();
        assert_eq!(status(cx, "m-sentry"), Some(Idle));

        // Jojo's blocked topic waits on a person now: needs-input wins over error.
        provider.set_topic_status(
            "g-dev",
            "t-blocked",
            TopicStatus::WaitingAnswer,
            vec![crate::fake::ME.into()],
        );
        cx.run_until_parked();
        assert_eq!(status(cx, "m-deploy"), Some(NeedsInput));
    }

    fn bot() -> Signals {
        Signals {
            bot: true,
            present: true,
            ..Signals::default()
        }
    }

    #[test]
    fn the_rule_picks_the_first_match() {
        use CharacterStatus::*;
        assert_eq!(status_of(bot()), Idle);
        let all = Signals {
            streaming: true,
            waits_on_person: true,
            blocked: true,
            recent_success: true,
            ..bot()
        };
        assert_eq!(
            status_of(Signals {
                present: false,
                ..all
            }),
            Offline
        );
        // Needs input > error > working > idle.
        assert_eq!(status_of(all), NeedsInput);
        let s = Signals {
            waits_on_person: false,
            ..all
        };
        assert_eq!(status_of(s), Error);
        let s = Signals {
            blocked: false,
            ..s
        };
        assert_eq!(status_of(s), Working);
        assert_eq!(
            status_of(Signals {
                streaming: false,
                ..s
            }),
            Success
        );
        // People show presence only.
        assert_eq!(status_of(Signals { bot: false, ..all }), Idle);
    }

    #[test]
    fn the_face_tells_the_case_apart() {
        let face = |s: Signals| look_of(s).emotion;
        assert_eq!(face(bot()), Emotion::Calm);
        assert_eq!(
            face(Signals {
                present: false,
                ..bot()
            }),
            Emotion::Sleepy
        );
        let working = Signals {
            streaming: true,
            ..bot()
        };
        assert_eq!(face(working), Emotion::Focus);
        assert_eq!(
            face(Signals {
                starting: true,
                ..working
            }),
            Emotion::Think
        );
        let asks = Signals {
            waits_on_person: true,
            ..bot()
        };
        assert_eq!(face(asks), Emotion::Curious);
        assert_eq!(
            face(Signals {
                waits_on_review: true,
                ..asks
            }),
            Emotion::Shy
        );
        let done = Signals {
            recent_success: true,
            ..bot()
        };
        assert_eq!(face(done), Emotion::Happy);
        assert_eq!(
            face(Signals {
                finished_topic: true,
                ..done
            }),
            Emotion::Celebrate
        );
        let stuck = Signals {
            blocked: true,
            stuck: 1,
            ..bot()
        };
        assert_eq!(face(stuck), Emotion::Puzzled);
        assert_eq!(face(Signals { stuck: 2, ..stuck }), Emotion::Aggrieved);
        // A face never changes the status: thinking while it waits is still waiting.
        let both = Signals {
            starting: true,
            streaming: true,
            ..asks
        };
        assert_eq!(look_of(both).status, CharacterStatus::NeedsInput);
        assert_eq!(face(both), Emotion::Curious);
    }

    #[test]
    fn done_transitions_name_the_owner() {
        let t = |id: &str, owner: &str, status| Owned {
            topic_id: id.into(),
            owner: owner.into(),
            status,
        };
        let before = [
            t("a", "b1", TopicStatus::InProgress),
            t("b", "b2", TopicStatus::Done),
        ];
        let after = [
            t("a", "b1", TopicStatus::Done),
            t("b", "b2", TopicStatus::Done),
            t("c", "b3", TopicStatus::Done),
        ];
        assert_eq!(newly_done(&before, &after), vec!["b1".to_string()]);
    }
}
