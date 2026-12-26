//! Schedule selection and admission belong to the same actor that owns ACP turns.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context as _, Result, anyhow, bail};
use evy_contracts::record::{ConversationBody, short_id};
use evy_contracts::schedule::{
    Frequency, Occurrence, Recurrence, Schedule, ScheduleStatus, time_zone,
};
use evy_contracts::utc::format_utc_ms;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::recover_state::step_digest;
use super::turn_state::{ScheduledTurn, TurnPhase};
use super::{Clock, Core};
use crate::api::{PeerStatus, ScheduleRank, StoreName};
use crate::channel;
use crate::config::{Component, SchedulerSettings};
use crate::fresh::new_id;
use crate::host_rank::{HostRank, select_host};
use crate::store::operations::Link;
use crate::store::schedules::ScheduleWrites;
use crate::store::{Store, database_failed};
use crate::sync::{SchedulerOffer, SyncService};
use crate::text::clip;
use crate::tools::ingress::Stamp;
use crate::tools::{Change, Tool, ToolRequest};

/// A scheduled turn for the engine to admit.
pub(super) struct DueTurn {
    pub(super) conversation_id: String,
    pub(super) prompt: String,
    pub(super) turn: ScheduledTurn,
}

pub(super) struct Election {
    /// Every peer acknowledged this host as the one that dispatches.
    elected: bool,
    /// This host is able, my other computers are connected or had the time to connect, and each
    /// connected one has answered since: what it ran is in the store.
    pub(super) answered: bool,
    /// The names of my computers that had no part in it: none of them is connected.
    pub(super) unreached: Vec<String>,
}

pub(super) struct Scheduler {
    pub(super) tick_at: Instant,
    last_tick_ms: i64,
    /// Since when this host could run schedules. `None`: it is blocked. What came due before is
    /// missed, and starts only when I say so.
    able_since_ms: Option<i64>,
    /// When it became able: a computer that is not connected has the grace from then on to connect.
    able_at: Instant,
    /// The generations of the offers made since it became able, from the oldest one that a
    /// connected peer still echoes.
    offers_since: Vec<String>,
    /// Per schedule version, the instant up to which every occurrence already has a run:
    /// one cursor for occurrences missed before `able_since_ms`, one for those due since.
    missed_from: HashMap<String, i64>,
    live_from: HashMap<String, i64>,
    setup_retries: HashMap<Occurrence, (String, Instant)>,
    /// The schedule versions whose next time cannot be computed, each logged once.
    unplanned: HashSet<String>,
    offer: SchedulerOffer,
    pub(super) settings: SchedulerSettings,
}

impl Scheduler {
    pub(super) fn new(settings: &SchedulerSettings, clock: &Clock) -> Self {
        Self {
            settings: settings.clone(),
            tick_at: clock.now(),
            last_tick_ms: clock.now_ms(),
            able_since_ms: None,
            able_at: clock.now(),
            offers_since: Vec::new(),
            missed_from: HashMap::new(),
            live_from: HashMap::new(),
            setup_retries: HashMap::new(),
            unplanned: HashSet::new(),
            offer: SchedulerOffer::default(),
        }
    }

    fn became_able(&mut self, clock: &Clock) {
        self.able_since_ms = Some(clock.now_ms());
        self.able_at = clock.now();
        self.offers_since.clear();
        self.live_from.clear();
    }

    /// The occurrences of `schedule` that have no run: those missed before `able_since_ms`, at most
    /// `missed_listed` of them, and those due since, which are looked for only `with_live`. None
    /// while this host is blocked.
    pub(super) fn due(
        &mut self,
        store: &Store,
        schedule: &Schedule,
        now: i64,
        with_live: bool,
    ) -> Result<(Vec<Occurrence>, Vec<Occurrence>)> {
        let Some(since) = self.able_since_ms else {
            return Ok((Vec::new(), Vec::new()));
        };
        let cursor = (self.missed_from.entry(schedule.version.clone()))
            .or_insert(schedule.effective_ms.saturating_sub(1));
        let until = now.min(since.saturating_sub(1));
        let listed = self.settings.limits.missed_listed;
        let missed = unrun(store, schedule, cursor, until, listed)?;
        if !with_live {
            return Ok((missed, Vec::new()));
        }
        let cursor = (self.live_from.entry(schedule.version.clone()))
            .or_insert(schedule.effective_ms.max(since).saturating_sub(1));
        let live = unrun(store, schedule, cursor, now, usize::MAX)?;
        Ok((missed, live))
    }
}

impl Core {
    /// A dispatch that was open when the host stopped may have reached the runtime. Close it
    /// as interrupted and never send it again.
    pub(super) fn recover_schedules(&mut self) {
        let open = match self.store.open_attempts(&self.host_id) {
            Ok(open) => open,
            Err(error) => {
                let error = error.context("reading runs for recovery");
                return self.store_failed(StoreName::Chat, &error);
            }
        };
        for (occurrence, version) in open {
            self.interrupt_run(&occurrence, &version);
        }
    }

    /// The run `occurrence` was cut off, and nobody knows how far it came.
    pub(super) fn interrupt_run(&self, occurrence: &Occurrence, version: &str) {
        let now = self.clock.now_ms();
        let closed = (self.store).finish_run(&self.host_id, occurrence, version, None, now);
        self.run_recorded(occurrence, closed);
    }

    pub(super) fn close_scheduled_turn(&self, run: &ScheduledTurn, error: &str, cancelled: bool) {
        let (origin, now) = (&self.host_id, self.clock.now_ms());
        let (occurrence, version) = (&run.occurrence, run.version.as_str());
        let recorded = if run.claimed {
            self.store
                .finish_run(origin, occurrence, version, Some(error), now)
        } else {
            // Stopped before anything reached the runtime: a skip, not a failure.
            let failure = (!cancelled).then_some(error);
            self.store
                .decline_run(origin, occurrence, version, &run.superseded, failure, now)
        };
        self.run_recorded(occurrence, recorded);
    }

    fn run_recorded(&self, occurrence: &Occurrence, recorded: Result<bool>) {
        if let Err(error) = recorded {
            let error = error.context(format!("recording a run for {}", occurrence.schedule_id));
            self.chat_store_said(Component::Scheduler, &error);
        }
    }

    /// Keeps since when this host could run schedules. Called after every input: a run that comes due
    /// during a block shorter than a tick is missed too. A blocked host asks about no missed run.
    pub(super) fn note_able(&mut self) {
        if self.blocked().is_some() {
            self.scheduler.able_since_ms = None;
            self.keep_missed(&[]);
        } else if self.scheduler.able_since_ms.is_none() {
            self.scheduler.became_able(&self.clock);
        }
    }

    /// Whether this host could take a scheduled prompt now. A scheduled turn still preparing
    /// its session does not count against it: that turn is the one waiting to be claimed. My
    /// waiting messages go first.
    fn can_dispatch_schedules(&self) -> bool {
        self.blocked().is_none()
            && self.scheduler.able_since_ms.is_some()
            && self.waiting.is_empty()
            && self
                .turn
                .as_ref()
                .is_none_or(|turn| turn.scheduled.as_ref().is_some_and(|run| !run.claimed))
    }

    /// The local and remote hosts make the same choice from their current live offers. Wait for
    /// peers to acknowledge that choice so a connection or restart cannot start both copies.
    ///
    /// A peer's offer comes after every run it held when it made it. So once it echoes an offer made
    /// since this host became able, the store has what it ran while this host was blocked.
    pub(super) fn elect_scheduler(&mut self) -> Election {
        let peers = self
            .sync
            .as_ref()
            .map_or_else(Vec::new, SyncService::scheduler_peers);
        let rank = self.can_dispatch_schedules().then(|| {
            self.host_rank
                .borrow()
                .map(|sample| sample.rank)
                .unwrap_or_default()
        });
        let (winner, standing) = scheduler_host(&peers, rank, &self.host_id);
        let able_since = self.scheduler.able_since_ms;
        let offers_since = &mut self.scheduler.offers_since;
        let offer = &mut self.scheduler.offer;
        if (able_since.is_some() && offers_since.is_empty())
            || offer.rank != rank
            || offer.selected_host.as_deref() != winner
        {
            offer.generation = new_id();
            offer.rank = rank;
            offer.selected_host = winner.map(str::to_owned);
            if let Some(since) = able_since {
                offer.open_since_ms = since;
                offers_since.push(offer.generation.clone());
            }
        }
        offer.seen = peers
            .iter()
            .filter_map(|(id, peer)| Some((id.clone(), peer.as_ref()?.generation.clone())))
            .collect::<BTreeMap<_, _>>();
        let agrees = |peer: &Option<SchedulerOffer>| {
            peer.as_ref().is_some_and(|peer| {
                peer.selected_host.as_deref() == winner
                    && peer.seen.get(&self.host_id) == Some(&offer.generation)
            })
        };
        let echoed = oldest_echoed(&peers, &self.host_id, offers_since);
        if let Some(oldest) = echoed {
            offers_since.drain(..oldest);
        }
        let able_for = (self.clock.now()).saturating_duration_since(self.scheduler.able_at);
        let unreached = unreached(&self.snap.peers, &peers);
        let grace_elapsed =
            unreached.is_empty() || able_for >= self.scheduler.settings.peer_startup_grace;
        let answered = able_since.is_some() && grace_elapsed && echoed.is_some();
        self.snap.schedule_rank = if answered || rank.is_none() {
            standing
        } else {
            ScheduleRank::WaitingForPeers
        };
        let elected = answered
            && winner == Some(self.host_id.as_str())
            && peers.iter().all(|(_, offer)| agrees(offer));
        if let Some(sync) = &self.sync {
            sync.advertise_scheduler(offer.clone());
        }
        Election {
            elected,
            answered,
            unreached,
        }
    }

    /// The scheduled turn that is due and can start now, if any.
    pub(super) fn tick_scheduler(&mut self) -> Option<DueTurn> {
        self.scheduler.tick_at = self.clock.now() + self.scheduler.settings.tick;
        let now = self.clock.now_ms();
        let gap = now.saturating_sub(self.scheduler.last_tick_ms);
        if gap > self.scheduler.settings.offline_gap.as_millis() as i64
            && self.scheduler.able_since_ms.is_some()
        {
            self.scheduler.became_able(&self.clock);
        }
        self.scheduler.last_tick_ms = now;
        let election = self.elect_scheduler();
        match self.scan_schedules(now, &election) {
            Ok(due) => due,
            Err(error) => {
                self.chat_store_said(Component::Scheduler, &error.context("checking schedules"));
                None
            }
        }
    }

    fn scan_schedules(&mut self, now: i64, election: &Election) -> Result<Option<DueTurn>> {
        let schedules = self.store.schedules()?;
        // A host that is blocked made no offer in this tick, and so was not elected.
        let can_dispatch = election.elected && self.turn.is_none();
        let requested = if can_dispatch {
            self.store.requested_runs()?
        } else {
            Vec::new()
        };
        let wording = self.missed_wording(&election.unreached);
        let scheduler = &mut self.scheduler;
        let current: HashSet<_> = schedules.iter().map(|s| s.version.as_str()).collect();
        scheduler
            .missed_from
            .retain(|version, _| current.contains(version.as_str()));
        scheduler
            .live_from
            .retain(|version, _| current.contains(version.as_str()));
        scheduler
            .setup_retries
            .retain(|_, (version, _)| current.contains(version.as_str()));
        scheduler
            .unplanned
            .retain(|version| current.contains(version.as_str()));

        // A run that looks missed can be one that another computer has yet to tell of.
        if !election.answered {
            self.keep_missed(&[]);
            return Ok(None);
        }
        let mut questions = Vec::new();
        let mut next = None::<(ScheduledTurn, &Schedule)>;
        for schedule in schedules
            .iter()
            .filter(|schedule| schedule.status == ScheduleStatus::Active)
        {
            let due = scheduler
                .due(&self.store, schedule, now, can_dispatch)
                .and_then(|(missed, live)| Ok((wording.question(schedule, &missed)?, live)));
            let (question, mut live) = match due {
                Ok(due) => due,
                Err(error) if database_failed(&error) => return Err(error),
                // Its own fault: the others still run.
                Err(error) => {
                    if scheduler.unplanned.insert(schedule.version.clone()) {
                        let line = format!("schedule {} cannot run: {error:#}", schedule.id);
                        self.log.error(Component::Scheduler, line);
                    }
                    continue;
                }
            };
            questions.extend(question);
            if !can_dispatch {
                continue;
            }
            let queued = requested
                .iter()
                .filter(|run| run.occurrence.schedule_id == schedule.id)
                .map(|run| (run.occurrence.clone(), Vec::new()));
            // Several occurrences can come due while nothing could run them. One run covers
            // them: the latest goes to the runtime and takes the older ones with it.
            let latest = live.pop().map(|latest| (latest, live));
            for (occurrence, superseded) in queued.chain(latest) {
                let waiting = scheduler
                    .setup_retries
                    .get(&occurrence)
                    .is_some_and(|(_, retry_at)| *retry_at > self.clock.now());
                let earlier = next
                    .as_ref()
                    .is_none_or(|(turn, _)| occurrence.due_ms < turn.occurrence.due_ms);
                if !waiting && earlier {
                    let turn = ScheduledTurn {
                        occurrence,
                        version: schedule.version.clone(),
                        superseded,
                        claimed: false,
                    };
                    next = Some((turn, schedule));
                }
            }
        }
        let next = next.map(|(turn, schedule)| DueTurn {
            conversation_id: schedule.conversation_id.clone(),
            prompt: schedule.prompt.clone(),
            turn,
        });
        self.ask_about_missed(questions)?;
        Ok(next)
    }

    /// Record the active scheduled turn's dispatch, unless the election or the schedule moved
    /// on while its session was prepared.
    pub(super) fn claim_scheduled_turn(&mut self) -> Result<bool> {
        let elected = self.elect_scheduler().elected;
        let Some(run) = self.turn.as_mut().and_then(|turn| turn.scheduled.as_mut()) else {
            return Ok(false);
        };
        if !elected {
            return Ok(false);
        }
        run.claimed = self.store.claim_run(
            &self.host_id,
            &run.occurrence,
            &run.version,
            &run.superseded,
            self.clock.now_ms(),
        )?;
        if run.claimed {
            self.scheduler.setup_retries.remove(&run.occurrence);
        }
        Ok(run.claimed)
    }

    /// One retry for a failed session preparation, before the ACP prompt can have any effects.
    pub(super) fn defer_scheduled_setup(&mut self, turn: &ScheduledTurn) -> bool {
        match self.scheduler.setup_retries.entry(turn.occurrence.clone()) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert((
                    turn.version.clone(),
                    self.clock.now() + self.scheduler.settings.setup_retry,
                ));
                true
            }
            std::collections::hash_map::Entry::Occupied(entry) => {
                entry.remove();
                false
            }
        }
    }

    /// The question lists at most `missed_listed` occurrences. One answer settles every
    /// missed occurrence, so a long absence asks once: the latest is queued or skipped, and it
    /// takes the older ones with it.
    pub(super) fn decide_missed(&self, schedule_id: &str, version: &str, run: bool) -> Result<()> {
        let (Some(schedule), Some(since)) = (
            self.store.schedule(schedule_id)?,
            self.scheduler.able_since_ms,
        ) else {
            return Ok(());
        };
        let now = self.clock.now_ms();
        let mut cursor = (self.scheduler.missed_from.get(version).copied())
            .unwrap_or(schedule.effective_ms.saturating_sub(1));
        let until = now.min(since.saturating_sub(1));
        let mut missed = unrun(&self.store, &schedule, &mut cursor, until, usize::MAX)?;
        let Some(latest) = missed.pop() else {
            return Ok(());
        };
        let origin = &self.host_id;
        if run {
            self.store
                .request_run(origin, &latest, version, &missed, now)?;
        } else {
            self.store
                .decline_run(origin, &latest, version, &missed, None, now)?;
        }
        Ok(())
    }

    pub(super) fn on_tool_request(&mut self, request: ToolRequest) {
        if request.reply.is_closed() {
            return;
        }
        let ToolRequest {
            stamp,
            tool,
            arguments,
            reply,
        } = request;
        let result = self.call_tool(stamp, tool, arguments);
        if let Err(error) = &result
            && database_failed(error)
        {
            self.store_failed(StoreName::Chat, error);
        }
        channel::answer(reply, result.map_err(|error| format!("{error:#}")));
    }

    fn call_tool(&mut self, stamp: Stamp, tool: Tool, arguments: Value) -> Result<Value> {
        let running = (self.launched.as_ref()).is_some_and(|run| run.number == stamp.launch);
        let turn = self
            .turn
            .as_mut()
            .filter(|turn| {
                running
                    && Some(turn.generation) == stamp.turn
                    && !turn.cancelling
                    && self.closing.is_none()
                    && matches!(turn.phase, TurnPhase::Streaming { .. })
            })
            .ok_or_else(|| anyhow!("The turn that requested this tool is no longer active."))?;
        let now = self.clock.now_ms();
        // Any other call in between, or a failed one, ends the repeat (see below).
        let last_change = turn.last_change.take();
        let change = match tool {
            Tool::Time => {
                let zone = host_time_zone();
                // RFC 3339 with the zone's numeric offset, rounded to the minute.
                let local = zone.as_ref().and_then(|zone| {
                    let instant = Timestamp::from_millisecond(now).ok()?;
                    Some(
                        instant
                            .display_with_offset(zone.to_offset(instant))
                            .to_string(),
                    )
                });
                return Ok(json!({
                    "utc": format_utc_ms(now),
                    "local": local,
                    "time_zone": zone.as_ref().and_then(TimeZone::iana_name),
                }));
            }
            Tool::List => {
                let schedules: Vec<_> = self
                    .store
                    .schedules()?
                    .into_iter()
                    .filter(|schedule| schedule.status != ScheduleStatus::Removed)
                    .collect();
                return Ok(serde_json::to_value(schedules)?);
            }
            Tool::Change(change) => change,
        };
        if turn.scheduled.is_some() {
            bail!("A scheduled turn cannot create, change or run schedules.");
        }
        // A small model can send the same call twice in a row. The repeat gets the first
        // answer instead of a second schedule or run.
        let key = (change, arguments.to_string());
        if let Some((last_key, result)) = last_change
            && last_key == key
        {
            turn.last_change = Some((last_key, result.clone()));
            return Ok(result);
        }
        let digest = step_digest(change.name(), &arguments);
        let answers = &mut turn.life.own_answers;
        let result = if let Some(made) = answers.iter().position(|(of, _)| *of == digest) {
            // Made before the task paused or was cut.
            answers.remove(made).1
        } else {
            let conversation = turn.conversation_body();
            let max = self.config.settings.engine().acp.limits.clip_bytes;
            let step = Link {
                operation: &new_id(),
                turn_id: &turn.turn_id,
                tool: change.name(),
                digest: &digest,
                step: &clip(&format!("{} {arguments}", change.name()), max),
                reads: false,
            };
            (self.store).change_schedules(&self.host_id, now, |writes| {
                let result = apply_change(writes, change, arguments, &conversation, now)?;
                writes.save_answered(&step, &result.to_string())?;
                Ok(result)
            })?
        };
        turn.last_change = Some((key, result.clone()));
        Ok(result)
    }
}

fn apply_change(
    writes: &mut ScheduleWrites<'_>,
    change: Change,
    mut arguments: Value,
    conversation: &ConversationBody,
    now: i64,
) -> Result<Value> {
    Ok(match change {
        Change::Create | Change::Update => {
            let id = if change == Change::Update {
                let id = arguments
                    .as_object_mut()
                    .and_then(|arguments| arguments.remove("id"))
                    .context("schedule_update requires an id")?;
                Some(serde_json::from_value::<String>(id).context("id must be a string")?)
            } else {
                None
            };
            let input: ScheduleInput = serde_json::from_value(arguments)?;
            let recurrence = Recurrence {
                frequency: input.recurrence,
                start_local: input.starts_at,
                timezone: input
                    .time_zone
                    .or_else(|| host_time_zone()?.iana_name().map(str::to_owned))
                    .context("The host time zone is unavailable. Supply an IANA time_zone.")?,
            };
            let due = recurrence
                .next_after(now.saturating_sub(1))?
                .ok_or_else(|| anyhow!("The schedule must have a future occurrence."))?;
            let prompt = input.prompt.trim();
            let schedule = if let Some(id) = id {
                writes.update(&id, recurrence, prompt)?
            } else {
                // The schedule is saved when the tool replies, so the chat it belongs to is
                // saved with it even if this first turn is later stopped.
                writes.create(conversation, recurrence, prompt)?
            };
            json!({"schedule": schedule, "next_due_utc": format_utc_ms(due)})
        }
        Change::Run => {
            let input: ScheduleId = serde_json::from_value(arguments)?;
            let schedule = writes
                .schedule(&input.id)?
                .ok_or_else(|| anyhow!("Schedule not found."))?;
            let occurrence = Occurrence {
                schedule_id: schedule.id,
                due_ms: now,
                manual_id: Some(new_id()),
            };
            if !writes.request_run(&occurrence, &schedule.version)? {
                bail!("This schedule is no longer active.");
            }
            json!({"queued": occurrence})
        }
        Change::Status(status) => {
            let input: ScheduleId = serde_json::from_value(arguments)?;
            serde_json::to_value(writes.set_status(&input.id, status)?)?
        }
    })
}

/// The winner among eligible hosts, and where this host stands among them.
fn scheduler_host<'a>(
    peers: &'a [(String, Option<SchedulerOffer>)],
    local: Option<HostRank>,
    id: &'a str,
) -> (Option<&'a str>, ScheduleRank) {
    let local = local.map(|rank| (rank, id));
    let candidates: Vec<_> = peers
        .iter()
        .filter_map(|(peer, offer)| Some((offer.as_ref()?.rank?, peer.as_str())))
        .chain(local)
        .collect();
    let winner = select_host(candidates.iter().copied());
    let standing = local.map_or(ScheduleRank::NotEligible, |(mine, _)| {
        let ahead = |&&(rank, peer): &&(HostRank, &str)| rank.key(peer) > mine.key(id);
        ScheduleRank::Ranked {
            position: 1 + candidates.iter().filter(ahead).count(),
            eligible: candidates.len(),
        }
    });
    (winner, standing)
}

/// The names of the computers `listed` that are not among the `connected` ones. The list can be older
/// than they are, so the state it has for each is not read.
fn unreached(listed: &[PeerStatus], connected: &[(String, Option<SchedulerOffer>)]) -> Vec<String> {
    (listed.iter())
        .filter(|peer| connected.iter().all(|(id, _)| *id != peer.id))
        .map(|peer| (peer.name.as_deref().unwrap_or_else(|| short_id(&peer.id))).to_owned())
        .collect()
}

/// Which of the offers `made` by this host, oldest first, is the oldest that a connected peer echoes.
/// `None`: a peer echoes none of them, so it has yet to answer.
fn oldest_echoed(
    peers: &[(String, Option<SchedulerOffer>)],
    id: &str,
    made: &[String],
) -> Option<usize> {
    peers
        .iter()
        .map(|(_, offer)| {
            let echoed = offer.as_ref()?.seen.get(id)?;
            made.iter().position(|generation| generation == echoed)
        })
        .try_fold(made.len().saturating_sub(1), |oldest, echoed| {
            Some(oldest.min(echoed?))
        })
}

/// The schedule's due occurrences in `(cursor, until]` that have no run yet, oldest first and
/// at most `limit`. Moves `cursor` past the leading occurrences that already have one.
fn unrun(
    store: &Store,
    schedule: &Schedule,
    cursor: &mut i64,
    until: i64,
    limit: usize,
) -> Result<Vec<Occurrence>> {
    let mut found = Vec::new();
    let mut after = *cursor;
    while found.len() < limit
        && let Some(due_ms) = schedule
            .recurrence
            .next_after(after)?
            .filter(|due| *due <= until)
    {
        let occurrence = Occurrence::due(&schedule.id, due_ms);
        if store.run(&occurrence)?.is_none() {
            found.push(occurrence);
        } else if found.is_empty() {
            *cursor = due_ms;
        }
        after = due_ms;
    }
    Ok(found)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleInput {
    prompt: String,
    starts_at: String,
    time_zone: Option<String>,
    recurrence: Frequency,
}

fn host_time_zone() -> Option<TimeZone> {
    time_zone(&iana_time_zone::get_timezone().ok()?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleId {
    id: String,
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    /// `config/fixtures/host/scheduler.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        unrun: Unrun,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Unrun {
        hour_ms: i64,
        host: String,
        claimed_hours: Vec<i64>,
        horizon_hours: i64,
        unrun_hours: Vec<i64>,
        cursor_after_hours: i64,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/scheduler.json"
        ))
        .unwrap()
    });

    #[test]
    fn the_better_ranked_host_wins_and_a_busy_peer_is_not_a_candidate() {
        use crate::host_rank::Connectivity;
        let local = HostRank {
            connectivity: Connectivity::Wifi,
            ..Default::default()
        };
        let peer = SchedulerOffer {
            rank: Some(HostRank::default()),
            ..Default::default()
        };
        let mut peers = vec![("a".into(), Some(peer))];
        assert_eq!(
            scheduler_host(&peers, Some(local), "b"),
            (
                Some("b"),
                ScheduleRank::Ranked {
                    position: 1,
                    eligible: 2
                }
            )
        );
        assert_eq!(
            scheduler_host(&peers, None, "b"),
            (Some("a"), ScheduleRank::NotEligible)
        );
        peers.push(("c".into(), Some(SchedulerOffer::default())));
        assert_eq!(
            scheduler_host(&peers, Some(local), "b"),
            (
                Some("b"),
                ScheduleRank::Ranked {
                    position: 1,
                    eligible: 2
                }
            )
        );
    }

    #[test]
    fn an_offer_from_before_the_fix_answers_nothing() {
        let me = "me";
        let echo = |generation: &str| SchedulerOffer {
            seen: BTreeMap::from([(me.to_owned(), generation.to_owned())]),
            ..Default::default()
        };
        let made = ["fixed", "busy", "idle"].map(str::to_owned);
        let answer = |offers: Vec<Option<SchedulerOffer>>| {
            let peers: Vec<_> = (offers.into_iter().zip(["a", "b"]))
                .map(|(offer, peer)| (peer.to_owned(), offer))
                .collect();
            oldest_echoed(&peers, me, &made)
        };
        assert_eq!(answer(vec![Some(echo("before"))]), None);
        assert_eq!(answer(vec![Some(SchedulerOffer::default())]), None);
        assert_eq!(answer(vec![None]), None, "it made no offer in this session");
        assert_eq!(answer(vec![Some(echo("idle")), Some(echo("before"))]), None);
        // An older offer made since is an answer: my own work does not take the question back.
        assert_eq!(
            answer(vec![Some(echo("idle")), Some(echo("busy"))]),
            Some(1)
        );
        assert_eq!(answer(Vec::new()), Some(2), "nobody to ask");
    }

    #[test]
    fn unrun_lists_occurrences_without_a_run_and_moves_past_the_leading_ones_with_one() {
        let u = &FX.unrun;
        let hour_ms = u.hour_ms;
        let horizon = u.horizon_hours * hour_ms;
        let cursor_after = u.cursor_after_hours * hour_ms;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("db"),
            &crate::config::Settings::defaults().engine().store,
        )
        .unwrap();
        let schedule = store.hourly_fixture();
        let at = |hour: i64| Occurrence::due(&schedule.id, hour * hour_ms);
        for &hour in &u.claimed_hours {
            let claimed = store.claim_run(&u.host, &at(hour), &schedule.version, &[], horizon);
            assert!(claimed.unwrap());
        }
        let unrun_at: Vec<Occurrence> = u.unrun_hours.iter().map(|&h| at(h)).collect();
        let mut cursor = -1;
        let scan = |cursor: &mut i64, until, limit| {
            unrun(&store, &schedule, cursor, until, limit).unwrap()
        };
        assert_eq!(scan(&mut cursor, horizon, usize::MAX), unrun_at);
        assert_eq!(cursor, cursor_after);
        assert_eq!(scan(&mut cursor, horizon, 1), unrun_at[..1]);
        let first_unrun = unrun_at[0].due_ms;
        assert_eq!(scan(&mut cursor, first_unrun - 1, usize::MAX), []);
        assert_eq!(cursor, cursor_after);

        let mut backlog = scan(&mut cursor, horizon, usize::MAX);
        let latest = backlog.pop().unwrap();
        let claimed = store.claim_run(&u.host, &latest, &schedule.version, &backlog, horizon);
        assert!(claimed.unwrap());
        assert_eq!(scan(&mut cursor, horizon, usize::MAX), []);
        assert_eq!(cursor, horizon);
    }
}
