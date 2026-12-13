//! Schedule selection and admission belong to the same actor that owns ACP turns.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::Core;
use super::turn::TurnPhase;
use crate::api::{MissedSchedule, ModelState};
use crate::config::operational::{MemoryProbe, PowerProbe};
use crate::config::{Component, SchedulerSettings};
use crate::record::{ConversationBody, format_utc_ms, new_id, now_ms};
use crate::runtime::RuntimeKind;
use crate::schedule::{Frequency, Occurrence, Recurrence, Schedule, ScheduleStatus};
use crate::store::Store;
use crate::sync::{SchedulerOffer, SchedulerRank};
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
    rank: SchedulerRank,
    rank_refresh: Instant,
    rank_probe: Option<oneshot::Receiver<SchedulerRank>>,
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
            rank: SchedulerRank {
                plugged_in: false,
                enough_memory: false,
            },
            rank_refresh: Instant::now(),
            rank_probe: None,
            offer: SchedulerOffer::default(),
        }
    }

    fn refresh_rank(&mut self) {
        if let Some(probe) = &mut self.rank_probe
            && let Ok(rank) = probe.try_recv()
        {
            self.rank = rank;
            self.rank_probe = None;
        }
        if self.rank_refresh > Instant::now() {
            return;
        }
        self.rank_refresh = Instant::now() + self.settings.rank_refresh;
        let (tx, rx) = oneshot::channel();
        self.rank_probe = Some(rx);
        let was_enough = self.rank.enough_memory;
        let settings = self.settings.clone();
        tokio::spawn(async move {
            let _ = tx.send(host_rank(&settings, was_enough).await);
        });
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
                .is_some_and(|switch| switch.admission_closed())
    }

    /// The local and remote hosts make the same choice from their current live offers. Wait for
    /// peers to acknowledge that choice so a connection or restart cannot start both copies.
    fn elect_scheduler(&mut self) -> Election {
        let peers = self
            .sync
            .as_ref()
            .map_or_else(Vec::new, |sync| sync.scheduler_peers());
        let rank = self.can_dispatch_schedules().then_some(self.scheduler.rank);
        let local = rank.map(|rank| (rank, self.host_id.as_str()));
        let winner = select_host(
            peers
                .iter()
                .filter_map(|(id, offer)| offer.as_ref()?.rank.map(|rank| (rank, id.as_str())))
                .chain(local),
        );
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
        self.scheduler.refresh_rank();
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
                let local = zone.and_then(|zone| {
                    DateTime::<Utc>::from_timestamp_millis(now)
                        .map(|time| time.with_timezone(&zone).to_rfc3339())
                });
                return Ok(json!({
                    "utc": format_utc_ms(now),
                    "local": local,
                    "time_zone": zone.map(|zone| zone.name()),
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
                    .or_else(|| host_time_zone().map(|zone| zone.name().to_owned()))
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

/// The most capable host that can dispatch now. Ties go to the lowest host ID, so every host
/// makes the same choice from the same offers.
fn select_host<'a>(candidates: impl Iterator<Item = (SchedulerRank, &'a str)>) -> Option<&'a str> {
    candidates
        .max_by(|(left_rank, left_id), (right_rank, right_id)| {
            left_rank
                .cmp(right_rank)
                .then_with(|| right_id.cmp(left_id))
        })
        .map(|(_, host)| host)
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

fn host_time_zone() -> Option<Tz> {
    iana_time_zone::get_timezone().ok()?.parse().ok()
}

async fn host_rank(settings: &SchedulerSettings, was_enough: bool) -> SchedulerRank {
    // The current shipped desktop host is macOS. Unsupported readings have the lowest preference.
    let PowerProbe {
        program: power,
        args: power_args,
        plugged_in_marker,
    } = &settings.power_probe;
    let memory_probe = &settings.memory_probe;
    let (battery, memory) = tokio::join!(
        probe(power, power_args, settings.probe_timeout),
        probe(
            &memory_probe.program,
            &memory_probe.args,
            settings.probe_timeout
        )
    );
    let available = memory
        .as_deref()
        .and_then(|stats| available_memory(stats, memory_probe));
    SchedulerRank {
        plugged_in: battery.is_some_and(|line| line.contains(plugged_in_marker.as_str())),
        enough_memory: enough_memory(settings, available, was_enough),
    }
}

/// A host keeps its preference until memory falls below the low level, so a reading near a
/// single limit cannot flip the rank and restart the election.
fn enough_memory(settings: &SchedulerSettings, available: Option<u64>, was_enough: bool) -> bool {
    let needed = if was_enough {
        settings.low_memory_bytes
    } else {
        settings.limits.enough_memory_bytes
    };
    available.is_some_and(|bytes| bytes >= needed)
}

async fn probe(command: &str, args: &[String], timeout: Duration) -> Option<String> {
    let output = tokio::time::timeout(
        timeout,
        tokio::process::Command::new(command)
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn available_memory(stats: &str, probe: &MemoryProbe) -> Option<u64> {
    let mut lines = stats.lines();
    let page_size: u64 = lines
        .next()?
        .split(probe.page_size_marker.as_str())
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = lines
        .filter_map(|line| {
            let (label, value) = line.split_once(':')?;
            probe
                .available_labels
                .iter()
                .any(|wanted| wanted == label)
                .then(|| value.trim().trim_end_matches('.').parse::<u64>().ok())
                .flatten()
        })
        .sum::<u64>();
    Some(pages.saturating_mul(page_size))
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
        ranking: Ranking,
        memory: Memory,
        unrun: Unrun,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Ranking {
        hosts: [String; 3],
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Memory {
        /// An odd enough level…
        enough_bytes: u64,
        /// …and the lower level derived from it (half, rounded down).
        low_bytes: u64,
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
    fn the_most_capable_host_wins_and_ties_go_to_the_lowest_id() {
        let rank = |plugged_in, enough_memory| SchedulerRank {
            plugged_in,
            enough_memory,
        };
        let pick =
            |candidates: &[(SchedulerRank, &'static str)]| select_host(candidates.iter().copied());
        let [a, b, c] = FX.ranking.hosts.each_ref().map(String::as_str);
        assert_eq!(
            pick(&[(rank(false, true), a), (rank(true, false), b)]),
            Some(b)
        );
        assert_eq!(
            pick(&[(rank(true, false), a), (rank(true, true), b)]),
            Some(b)
        );
        assert_eq!(
            pick(&[(rank(true, true), c), (rank(true, true), b)]),
            Some(b)
        );
        assert_eq!(pick(&[]), None);
    }

    /// A host gains its preference at the enough level and keeps it down to the derived lower
    /// level, so a reading near a single limit cannot flip the rank and restart the election.
    #[test]
    fn a_memory_reading_near_the_limit_does_not_flip_the_rank() {
        let m = &FX.memory;
        let settings = crate::config::Settings::defaults_with(|o| {
            o.limits.scheduler.enough_memory_bytes = m.enough_bytes
        })
        .unwrap();
        let s = &settings.engine().scheduler;
        assert_eq!(s.low_memory_bytes, m.low_bytes);
        // Gaining the preference: exactly at the enough level, not one byte below.
        assert!(enough_memory(s, Some(m.enough_bytes), false));
        assert!(!enough_memory(s, Some(m.enough_bytes - 1), false));
        // Keeping it: exactly at the lower level, lost one byte below.
        assert!(enough_memory(s, Some(m.enough_bytes - 1), true));
        assert!(enough_memory(s, Some(m.low_bytes), true));
        assert!(!enough_memory(s, Some(m.low_bytes - 1), true));
        assert!(!enough_memory(s, None, true));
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
