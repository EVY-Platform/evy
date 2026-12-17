//! Schedule selection and admission belong to the same actor that owns ACP turns.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context as _, Result, anyhow, bail};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::Core;
use super::turn::TurnPhase;
use crate::api::{MissedSchedule, ModelState, ScheduleRank};
use crate::config::{Component, SchedulerSettings};
use crate::host_rank::{HostRank, select_host};
use crate::record::{ConversationBody, format_utc_ms, new_id, now_ms};
use crate::runtime::RuntimeKind;
use crate::schedule::{Frequency, Occurrence, Recurrence, Schedule, ScheduleStatus, time_zone};
use crate::store::Store;
use crate::sync::SchedulerOffer;
use crate::tools::{Change, Tool, ToolRequest};

pub(super) struct ScheduledTurn {
    pub(super) occurrence: Occurrence,
    pub(super) version: String,
    /// Older due occurrences this run stands in for. They are skipped when it is claimed.
    superseded: Vec<Occurrence>,
    /// The dispatch is recorded and the prompt is going to the runtime.
    pub(super) claimed: bool,
}

/// What this host and its peers agree on at one tick.
struct Election {
    /// Every peer acknowledged this host as the one that dispatches.
    elected: bool,
    /// The startup grace is over and every connected peer has sent its offer.
    caught_up: bool,
    /// The earliest instant since which this host or a connected peer has been open.
    open_since: i64,
}

pub(super) struct Scheduler {
    pub(super) tick_at: Instant,
    started: Instant,
    last_tick_ms: i64,
    open_since_ms: i64,
    /// The failure of the latest scan, so a lasting one is logged once and not every tick.
    scan_error: Option<String>,
    /// Per schedule version, the instant up to which every occurrence already has a run:
    /// one cursor for occurrences missed before `open_since`, one for those due since.
    missed_from: HashMap<String, i64>,
    live_from: HashMap<String, i64>,
    /// The `open_since` of the latest scan, which the live cursors were measured from.
    live_since: i64,
    setup_retries: HashMap<Occurrence, (String, Instant)>,
    offer: SchedulerOffer,
    pub(super) settings: SchedulerSettings,
}

impl Scheduler {
    pub(super) fn new(settings: &SchedulerSettings) -> Self {
        let wall_time = now_ms();
        Self {
            settings: settings.clone(),
            tick_at: Instant::now(),
            started: Instant::now(),
            last_tick_ms: wall_time,
            open_since_ms: wall_time,
            scan_error: None,
            missed_from: HashMap::new(),
            live_from: HashMap::new(),
            live_since: wall_time,
            setup_retries: HashMap::new(),
            offer: SchedulerOffer {
                extended_rank: true,
                ..Default::default()
            },
        }
    }
}

impl Core {
    /// A dispatch that was open when the host stopped may have reached the runtime. Close it
    /// as interrupted and never send it again.
    pub(super) fn recover_schedules(&mut self) {
        let open = self
            .store
            .open_attempts(&self.host_id)
            .unwrap_or_else(|error| {
                self.log.error(
                    Component::Scheduler,
                    format!("reading runs for recovery: {error:#}"),
                );
                Vec::new()
            });
        for (occurrence, version) in open {
            let closed =
                self.store
                    .finish_run(&self.host_id, &occurrence, &version, None, now_ms());
            self.log_run_error(&occurrence, closed);
        }
    }

    /// Record that the scheduled turn `run` ended without a reply.
    pub(super) fn close_scheduled_turn(&self, run: &ScheduledTurn, error: &str, cancelled: bool) {
        let (origin, now) = (&self.host_id, now_ms());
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
        self.log_run_error(occurrence, recorded);
    }

    fn log_run_error(&self, occurrence: &Occurrence, recorded: Result<bool>) {
        if let Err(error) = recorded {
            self.log.error(
                Component::Scheduler,
                format!("recording a run for {}: {error:#}", occurrence.schedule_id),
            );
        }
    }

    /// Whether this host could take a scheduled prompt now. A scheduled turn still preparing
    /// its session does not count against it: that turn is the one waiting to be claimed.
    fn can_dispatch_schedules(&self) -> bool {
        self.running().is_some()
            && self.snap.model.state == ModelState::Ready
            && self.closing.is_none()
            && self
                .turn
                .as_ref()
                .is_none_or(|turn| turn.scheduled.as_ref().is_some_and(|run| !run.claimed))
            && !self
                .switch
                .as_ref()
                .is_some_and(super::switch::Switch::admission_closed)
    }

    /// The local and remote hosts make the same choice from their current live offers. Wait for
    /// peers to acknowledge that choice so a connection or restart cannot start both copies.
    fn elect_scheduler(&mut self) -> Election {
        let peers = self
            .sync
            .as_ref()
            .map_or_else(Vec::new, super::super::sync::SyncService::scheduler_peers);
        let rank = self.can_dispatch_schedules().then(|| {
            self.host_rank
                .borrow()
                .map(|sample| sample.rank)
                .unwrap_or_default()
        });
        let (winner, standing) = scheduler_host(&peers, rank, &self.host_id);
        let offer = &mut self.scheduler.offer;
        if offer.open_since_ms != self.scheduler.open_since_ms
            || offer.rank != rank
            || offer.selected_host.as_deref() != winner
        {
            offer.generation = new_id();
            offer.open_since_ms = self.scheduler.open_since_ms;
            offer.rank = rank;
            offer.selected_host = winner.map(str::to_owned);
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
        let grace_elapsed = self.snap.peers.is_empty()
            || self.scheduler.started.elapsed() >= self.scheduler.settings.peer_startup_grace;
        let caught_up = grace_elapsed && peers.iter().all(|(_, offer)| offer.is_some());
        self.snap.schedule_rank = if caught_up || rank.is_none() {
            standing
        } else {
            ScheduleRank::WaitingForPeers
        };
        let elected = caught_up
            && winner == Some(self.host_id.as_str())
            && peers.iter().all(|(_, offer)| agrees(offer));
        if let Some(sync) = &self.sync {
            sync.advertise_scheduler(offer.clone());
        }
        let open_since = peers
            .iter()
            .filter_map(|(_, offer)| Some(offer.as_ref()?.open_since_ms))
            .fold(self.scheduler.open_since_ms, i64::min);
        Election {
            elected,
            caught_up,
            open_since,
        }
    }

    pub(super) fn tick_scheduler(&mut self) {
        self.scheduler.tick_at = Instant::now() + self.scheduler.settings.tick;
        let now = now_ms();
        if now.saturating_sub(self.scheduler.last_tick_ms)
            > self.scheduler.settings.offline_gap.as_millis() as i64
        {
            self.scheduler.open_since_ms = now;
        }
        self.scheduler.last_tick_ms = now;
        let election = self.elect_scheduler();
        let error = self
            .scan_schedules(now, &election)
            .err()
            .map(|error| format!("checking schedules: {error:#}"));
        if let Some(message) = &error
            && self.scheduler.scan_error.as_ref() != Some(message)
        {
            self.log.error(Component::Scheduler, message.clone());
        }
        self.scheduler.scan_error = error;
    }

    fn scan_schedules(&mut self, now: i64, election: &Election) -> Result<()> {
        let open_since = election.open_since;
        let schedules = self.store.schedules()?;
        let can_dispatch = election.elected && self.admission_error().is_none();
        let requested = if can_dispatch {
            self.store.requested_runs()?
        } else {
            Vec::new()
        };
        let missed_listed = self.scheduler.settings.limits.missed_listed;
        let scheduler = &mut self.scheduler;
        if scheduler.live_since != open_since {
            scheduler.live_since = open_since;
            scheduler.live_from.clear();
        }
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

        // Election requires catch-up. Until then, discard stale questions without scanning runs.
        if !election.caught_up {
            self.snap.missed_schedules.clear();
            return Ok(());
        }
        let mut missed = Vec::new();
        let mut next = None::<(ScheduledTurn, &Schedule)>;
        for schedule in schedules
            .iter()
            .filter(|schedule| schedule.status == ScheduleStatus::Active)
        {
            let cursor = scheduler
                .missed_from
                .entry(schedule.version.clone())
                .or_insert(schedule.effective_ms.saturating_sub(1));
            let occurrences = unrun(
                &self.store,
                schedule,
                cursor,
                now.min(open_since.saturating_sub(1)),
                missed_listed,
            )?;
            if !occurrences.is_empty() {
                missed.push(MissedSchedule {
                    conversation_id: schedule.conversation_id.clone(),
                    prompt: schedule.prompt.clone(),
                    version: schedule.version.clone(),
                    capped: occurrences.len() >= missed_listed,
                    occurrences,
                });
            }
            if !can_dispatch {
                continue;
            }
            let queued = requested
                .iter()
                .filter(|run| run.occurrence.schedule_id == schedule.id)
                .map(|run| (run.occurrence.clone(), Vec::new()));
            // Several occurrences can come due while nothing could run them. One run covers
            // them: the latest goes to the runtime and takes the older ones with it.
            let cursor = scheduler
                .live_from
                .entry(schedule.version.clone())
                .or_insert(schedule.effective_ms.max(open_since).saturating_sub(1));
            let mut live = unrun(&self.store, schedule, cursor, now, usize::MAX)?;
            let latest = live.pop().map(|latest| (latest, live));
            for (occurrence, superseded) in queued.chain(latest) {
                let waiting = scheduler
                    .setup_retries
                    .get(&occurrence)
                    .is_some_and(|(_, retry_at)| *retry_at > Instant::now());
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
        self.snap.missed_schedules = missed;
        if let Some((turn, schedule)) = next {
            self.admit_prompt(
                Some(schedule.conversation_id.clone()),
                schedule.prompt.clone(),
                Vec::new(),
                Some(turn),
            );
        }
        Ok(())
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
            now_ms(),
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
                    Instant::now() + self.scheduler.settings.setup_retry,
                ));
                true
            }
            std::collections::hash_map::Entry::Occupied(entry) => {
                entry.remove();
                false
            }
        }
    }

    pub(super) fn resolve_missed(&mut self, version: &str, run: bool) {
        // Only a question that is still on screen can be answered.
        let missed = &self.snap.missed_schedules;
        let Some(group) = missed.iter().find(|group| group.version == version) else {
            return;
        };
        if let Err(error) = self.decide_missed(&group.occurrences[0].schedule_id, version, run) {
            self.log.error(
                Component::Scheduler,
                format!("recording a missed-run decision: {error:#}"),
            );
        }
    }

    /// The question lists at most `missed_listed` occurrences. One answer settles every
    /// missed occurrence, so a long absence asks once: the latest is queued or skipped, and it
    /// takes the older ones with it.
    fn decide_missed(&self, schedule_id: &str, version: &str, run: bool) -> Result<()> {
        let Some(schedule) = self.store.schedule(schedule_id)? else {
            return Ok(());
        };
        let now = now_ms();
        let mut cursor = (self.scheduler.missed_from.get(version).copied())
            .unwrap_or(schedule.effective_ms.saturating_sub(1));
        let until = now.min(self.scheduler.live_since.saturating_sub(1));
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
            runtime,
            generation,
            tool,
            arguments,
            reply,
        } = request;
        let result = self.call_tool(runtime, generation, tool, arguments);
        let _ = reply.send(result.map_err(|error| format!("{error:#}")));
    }

    fn call_tool(
        &mut self,
        runtime: RuntimeKind,
        generation: u64,
        tool: Tool,
        arguments: Value,
    ) -> Result<Value> {
        let turn = self
            .turn
            .as_mut()
            .filter(|turn| {
                turn.runtime == runtime
                    && turn.generation == generation
                    && !turn.cancelling
                    && self.closing.is_none()
                    && matches!(turn.phase, TurnPhase::Streaming { .. })
            })
            .ok_or_else(|| anyhow!("The turn that requested this tool is no longer active."))?;
        let now = now_ms();
        // Any other call in between, or a failed one, ends the repeat (see below).
        let last_change = turn.last_change.take();
        let change = match tool {
            Tool::Time => {
                let zone = host_time_zone();
                let local = zone.as_ref().and_then(|zone| local_rfc3339(now, zone));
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
        let conversation = turn.conversation_body();
        let result = apply_change(&self.store, &self.host_id, change, arguments, &conversation)?;
        turn.last_change = Some((key, result.clone()));
        Ok(result)
    }
}

/// Create, edit, queue or re-status a schedule for a turn in `conversation`.
fn apply_change(
    store: &Store,
    origin: &str,
    change: Change,
    mut arguments: Value,
    conversation: &ConversationBody,
) -> Result<Value> {
    let now = now_ms();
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
                store.update_schedule(origin, &id, recurrence, prompt, now)?
            } else {
                // The schedule is saved when the tool replies, so the chat it belongs to is
                // saved with it even if this first turn is later stopped.
                store.create_schedule(origin, conversation, recurrence, prompt, now)?
            };
            json!({"schedule": schedule, "next_due_utc": format_utc_ms(due)})
        }
        Change::Run => {
            let input: ScheduleId = serde_json::from_value(arguments)?;
            let schedule = store
                .schedule(&input.id)?
                .ok_or_else(|| anyhow!("Schedule not found."))?;
            let occurrence = Occurrence {
                schedule_id: schedule.id,
                due_ms: now,
                manual_id: Some(new_id()),
            };
            if !store.request_run(origin, &occurrence, &schedule.version, &[], now)? {
                bail!("This schedule is no longer active.");
            }
            json!({"queued": occurrence})
        }
        Change::Status(status) => {
            let input: ScheduleId = serde_json::from_value(arguments)?;
            serde_json::to_value(store.set_schedule_status(origin, &input.id, status, now)?)?
        }
    })
}

/// The winner among eligible hosts, and where this host stands among them. Old peers ignore the
/// new rank fields, so match their comparison until all peers understand them.
fn scheduler_host<'a>(
    peers: &'a [(String, Option<SchedulerOffer>)],
    local: Option<HostRank>,
    id: &'a str,
) -> (Option<&'a str>, ScheduleRank) {
    let extended = peers
        .iter()
        .all(|(_, offer)| offer.as_ref().is_some_and(|o| o.extended_rank));
    let comparable = |rank: HostRank| if extended { rank } else { rank.legacy() };
    let local = local.map(|rank| (comparable(rank), id));
    let candidates: Vec<_> = peers
        .iter()
        .filter_map(|(peer, offer)| Some((comparable(offer.as_ref()?.rank?), peer.as_str())))
        .chain(local)
        .collect();
    let winner = select_host(candidates.iter().copied());
    let standing = local.map_or(ScheduleRank::NotEligible, |(mine, _)| {
        let ahead = |&&(rank, peer): &&(HostRank, &str)| rank.key(peer) > mine.key(id);
        ScheduleRank::Ranked {
            position: 1 + candidates.iter().filter(ahead).count(),
            eligible: candidates.len(),
            legacy: !extended,
        }
    });
    (winner, standing)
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

/// `ms` on `zone`'s clock in RFC 3339, written as chrono's `to_rfc3339` wrote it: no fraction on
/// a whole second, else the milliseconds; the offset rounded to the minute; a year outside
/// 0000 to 9999 signed. None outside the instants jiff represents.
fn local_rfc3339(ms: i64, zone: &TimeZone) -> Option<String> {
    let instant = Timestamp::from_millisecond(ms).ok()?;
    let offset = zone.to_offset(instant).seconds();
    let t = zone.to_datetime(instant);
    let year = t.year();
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{year:+05}")
    };
    let fraction = match t.millisecond() {
        0 => String::new(),
        millis => format!(".{millis:03}"),
    };
    let sign = if offset < 0 { '-' } else { '+' };
    let minutes = (offset.abs() + 30) / 60;
    Some(format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}{fraction}{sign}{:02}:{:02}",
        t.month(),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        minutes / 60,
        minutes % 60
    ))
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
    fn even_a_busy_legacy_peer_must_agree_on_the_winner() {
        use crate::host_rank::Connectivity;
        let local = HostRank {
            connectivity: Connectivity::Wifi,
            ..Default::default()
        };
        let peer = SchedulerOffer {
            rank: Some(HostRank::default()),
            extended_rank: true,
            ..Default::default()
        };
        let mut peers = vec![("a".into(), Some(peer))];
        assert_eq!(
            scheduler_host(&peers, Some(local), "b"),
            (
                Some("b"),
                ScheduleRank::Ranked {
                    position: 1,
                    eligible: 2,
                    legacy: false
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
                Some("a"),
                ScheduleRank::Ranked {
                    position: 2,
                    eligible: 2,
                    legacy: true
                }
            )
        );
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

        // One run stands in for a backlog: claiming the latest settles the older ones.
        let mut backlog = scan(&mut cursor, horizon, usize::MAX);
        let latest = backlog.pop().unwrap();
        let claimed = store.claim_run(&u.host, &latest, &schedule.version, &backlog, horizon);
        assert!(claimed.unwrap());
        assert_eq!(scan(&mut cursor, horizon, usize::MAX), []);
        assert_eq!(cursor, horizon);
    }
}
