//! Schedule selection and admission belong to the same actor that owns ACP turns.

use std::collections::{BTreeMap, HashMap};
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
use crate::api::{MAX_MISSED_LISTED, MissedSchedule, ModelState};
use crate::record::{format_utc_ms, new_id, now_ms};
use crate::runtime::RuntimeKind;
use crate::schedule::{Frequency, Occurrence, Recurrence, Schedule, ScheduleStatus};
use crate::store::Store;
use crate::sync::{SchedulerOffer, SchedulerRank};
use crate::tools::{Change, Tool, ToolRequest};

const TICK: Duration = Duration::from_secs(1);
const PEER_STARTUP_GRACE: Duration = Duration::from_secs(4);
const SETUP_RETRY_DELAY: Duration = Duration::from_secs(3);
const OFFLINE_GAP_MS: i64 = 60_000;
/// Available memory that makes a host a good choice, and the lower level at which it stops
/// being one. A reading near a single limit would flip the rank and restart the election.
const ENOUGH_MEMORY: u64 = 1 << 30;
const LOW_MEMORY: u64 = 1 << 29;
const SOURCE: &str = "scheduler";

pub(super) struct ScheduledTurn {
    pub(super) occurrence: Occurrence,
    pub(super) version: String,
    /// Older due occurrences this run stands in for. They are skipped when it is claimed.
    superseded: Vec<Occurrence>,
    /// The dispatch is recorded and the prompt is going to the runtime.
    pub(super) claimed: bool,
}

pub(super) struct Scheduler {
    pub(super) tick_at: Instant,
    started: Instant,
    last_tick_ms: i64,
    open_since_ms: i64,
    elected: bool,
    caught_up: bool,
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
}

impl Scheduler {
    pub(super) fn new() -> Self {
        let wall_time = now_ms();
        Self {
            tick_at: Instant::now(),
            started: Instant::now(),
            last_tick_ms: wall_time,
            open_since_ms: wall_time,
            elected: false,
            caught_up: false,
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
        self.rank_refresh = Instant::now() + Duration::from_secs(30);
        let (tx, rx) = oneshot::channel();
        self.rank_probe = Some(rx);
        let was_enough = self.rank.enough_memory;
        tokio::spawn(async move {
            let _ = tx.send(host_rank(was_enough).await);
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
                self.log
                    .error(SOURCE, format!("reading runs for recovery: {error:#}"));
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
                SOURCE,
                format!("recording a run for {}: {error:#}", occurrence.schedule_id),
            );
        }
    }

    /// The local and remote hosts make the same choice from their current live offers. Wait for
    /// peers to acknowledge that choice so a connection or restart cannot start both copies.
    fn elect_scheduler(&mut self) -> i64 {
        let peers = self
            .sync
            .as_ref()
            .map_or_else(Vec::new, |sync| sync.scheduler_peers());
        let rank = (self.running().is_some()
            && self.snap.model.state == ModelState::Ready
            && self.closing.is_none()
            && self
                .turn
                .as_ref()
                .is_none_or(|turn| turn.scheduled.as_ref().is_some_and(|run| !run.claimed))
            && !self
                .switch
                .as_ref()
                .is_some_and(|switch| switch.admission_closed()))
        .then_some(self.scheduler.rank);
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
        let grace_elapsed =
            self.snap.peers.is_empty() || self.scheduler.started.elapsed() >= PEER_STARTUP_GRACE;
        self.scheduler.caught_up = grace_elapsed && peers.iter().all(|(_, offer)| offer.is_some());
        self.scheduler.elected = self.scheduler.caught_up
            && winner == Some(self.host_id.as_str())
            && peers.iter().all(|(_, offer)| agrees(offer));
        if let Some(sync) = &self.sync {
            sync.advertise_scheduler(offer.clone());
        }
        peers
            .into_iter()
            .filter_map(|(_, offer)| offer)
            .map(|offer| offer.open_since_ms)
            .chain([self.scheduler.open_since_ms])
            .min()
            .expect("local host always participates")
    }

    pub(super) fn tick_scheduler(&mut self) {
        self.scheduler.tick_at = Instant::now() + TICK;
        let now = now_ms();
        if now.saturating_sub(self.scheduler.last_tick_ms) > OFFLINE_GAP_MS {
            self.scheduler.open_since_ms = now;
        }
        self.scheduler.last_tick_ms = now;
        self.scheduler.refresh_rank();
        let open_since = self.elect_scheduler();
        if let Err(error) = self.scan_schedules(now, open_since) {
            self.log
                .error(SOURCE, format!("checking schedules: {error:#}"));
        }
    }

    fn scan_schedules(&mut self, now: i64, open_since: i64) -> Result<()> {
        let schedules = self.store.schedules()?;
        let can_dispatch = self.scheduler.elected && self.admission_error().is_none();
        let requested = if can_dispatch {
            self.store.requested_runs()?
        } else {
            Vec::new()
        };
        let scheduler = &mut self.scheduler;
        if scheduler.live_since != open_since {
            scheduler.live_since = open_since;
            scheduler.live_from.clear();
        }
        let current = |version: &String| schedules.iter().any(|s| &s.version == version);
        scheduler.missed_from.retain(|version, _| current(version));
        scheduler.live_from.retain(|version, _| current(version));
        scheduler
            .setup_retries
            .retain(|_, (version, _)| current(version));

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
                MAX_MISSED_LISTED,
            )?;
            if scheduler.caught_up && !occurrences.is_empty() {
                missed.push(MissedSchedule {
                    conversation_id: schedule.conversation_id.clone(),
                    prompt: schedule.prompt.clone(),
                    version: schedule.version.clone(),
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
        self.elect_scheduler();
        let Some(run) = self.turn.as_mut().and_then(|turn| turn.scheduled.as_mut()) else {
            return Ok(false);
        };
        if !self.scheduler.elected {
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
                entry.insert((turn.version.clone(), Instant::now() + SETUP_RETRY_DELAY));
                true
            }
            std::collections::hash_map::Entry::Occupied(entry) => {
                entry.remove();
                false
            }
        }
    }

    pub(super) fn resolve_missed(
        &mut self,
        occurrences: Vec<Occurrence>,
        version: String,
        run: bool,
    ) {
        // Only a question that is still on screen can be answered.
        if !self
            .snap
            .missed_schedules
            .iter()
            .any(|group| group.occurrences == occurrences && group.version == version)
        {
            return;
        }
        if let Err(error) = self.decide_missed(&occurrences[0].schedule_id, &version, run) {
            self.log.error(
                SOURCE,
                format!("recording a missed-run decision: {error:#}"),
            );
        }
    }

    /// The question lists at most [`MAX_MISSED_LISTED`] occurrences. One answer settles every
    /// missed occurrence, so a long absence asks once.
    fn decide_missed(&self, schedule_id: &str, version: &str, run: bool) -> Result<()> {
        let Some(schedule) = self.store.schedule(schedule_id)? else {
            return Ok(());
        };
        let now = now_ms();
        let mut cursor = match self.scheduler.missed_from.get(version) {
            Some(cursor) => *cursor,
            None => schedule.effective_ms.saturating_sub(1),
        };
        let until = now.min(self.scheduler.live_since.saturating_sub(1));
        let missed = unrun(&self.store, &schedule, &mut cursor, until, usize::MAX)?;
        self.store
            .decide_missed(&self.host_id, &missed, version, run, now)?;
        Ok(())
    }

    pub(super) fn on_tool_request(&mut self, request: ToolRequest) {
        if request.reply.is_closed() {
            return;
        }
        let result = self.call_tool(
            request.runtime,
            request.turn,
            request.tool,
            request.arguments,
        );
        let _ = request
            .reply
            .send(result.map_err(|error| format!("{error:#}")));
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
        let result = match change {
            Change::Create => {
                let input: Create = serde_json::from_value(arguments)?;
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
                let schedule = if let Some(id) = input.id {
                    self.store
                        .update_schedule(&self.host_id, &id, recurrence, prompt, now)?
                } else {
                    // The schedule is saved when the tool replies, so the chat it belongs to is
                    // saved with it even if this first turn is later stopped.
                    self.store.create_schedule(
                        &self.host_id,
                        &turn.conversation_body(),
                        recurrence,
                        prompt,
                        now,
                    )?
                };
                json!({"schedule": schedule, "next_due_utc": format_utc_ms(due)})
            }
            Change::Run => {
                let input: ScheduleId = serde_json::from_value(arguments)?;
                let schedule = self
                    .store
                    .schedule(&input.id)?
                    .ok_or_else(|| anyhow!("Schedule not found."))?;
                let occurrence = Occurrence {
                    schedule_id: schedule.id,
                    due_ms: now,
                    manual_id: Some(new_id()),
                };
                if !self
                    .store
                    .request_run(&self.host_id, &occurrence, &schedule.version, now)?
                {
                    bail!("This schedule is no longer active.");
                }
                json!({"queued": occurrence})
            }
            Change::Status(status) => {
                let input: ScheduleId = serde_json::from_value(arguments)?;
                let schedule =
                    self.store
                        .set_schedule_status(&self.host_id, &input.id, status, now)?;
                serde_json::to_value(schedule)?
            }
        };
        turn.last_change = Some((key, result.clone()));
        Ok(result)
    }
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
        let occurrence = Occurrence {
            schedule_id: schedule.id.clone(),
            due_ms,
            manual_id: None,
        };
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
struct Create {
    id: Option<String>,
    prompt: String,
    starts_at: String,
    time_zone: Option<String>,
    recurrence: Frequency,
}

fn host_time_zone() -> Option<Tz> {
    iana_time_zone::get_timezone().ok()?.parse().ok()
}

async fn host_rank(was_enough: bool) -> SchedulerRank {
    // The current shipped desktop host is macOS. Unsupported readings have the lowest preference.
    let (battery, memory) = tokio::join!(
        probe("/usr/bin/pmset", &["-g", "batt"]),
        probe("/usr/bin/vm_stat", &[])
    );
    SchedulerRank {
        plugged_in: battery.is_some_and(|line| line.contains("'AC Power'")),
        enough_memory: enough_memory(memory.as_deref().and_then(available_memory), was_enough),
    }
}

fn enough_memory(available: Option<u64>, was_enough: bool) -> bool {
    let needed = if was_enough {
        LOW_MEMORY
    } else {
        ENOUGH_MEMORY
    };
    available.is_some_and(|bytes| bytes >= needed)
}

async fn probe(command: &str, args: &[&str]) -> Option<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(2),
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

fn available_memory(stats: &str) -> Option<u64> {
    let mut lines = stats.lines();
    let page_size: u64 = lines
        .next()?
        .split("page size of ")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = lines
        .filter_map(|line| {
            let (label, value) = line.split_once(':')?;
            matches!(label, "Pages free" | "Pages inactive" | "Pages speculative")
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
    use super::*;
    use crate::record::ConversationBody;

    #[test]
    fn the_most_capable_host_wins_and_ties_go_to_the_lowest_id() {
        let rank = |plugged_in, enough_memory| SchedulerRank {
            plugged_in,
            enough_memory,
        };
        let pick =
            |candidates: &[(SchedulerRank, &'static str)]| select_host(candidates.iter().copied());
        assert_eq!(
            pick(&[(rank(false, true), "a"), (rank(true, false), "b")]),
            Some("b")
        );
        assert_eq!(
            pick(&[(rank(true, false), "a"), (rank(true, true), "b")]),
            Some("b")
        );
        assert_eq!(
            pick(&[(rank(true, true), "c"), (rank(true, true), "b")]),
            Some("b")
        );
        assert_eq!(pick(&[]), None);
    }

    #[test]
    fn a_memory_reading_near_the_limit_does_not_flip_the_rank() {
        let between = Some(ENOUGH_MEMORY - 1);
        assert!(!enough_memory(between, false));
        assert!(enough_memory(between, true));
        assert!(enough_memory(Some(ENOUGH_MEMORY), false));
        assert!(!enough_memory(Some(LOW_MEMORY - 1), true));
        assert!(!enough_memory(None, true));
    }

    #[test]
    fn unrun_lists_occurrences_without_a_run_and_moves_past_the_leading_ones_with_one() {
        const HOUR: i64 = 3_600_000;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db")).unwrap();
        let conversation = ConversationBody {
            id: "chat".into(),
            title: "Check in".into(),
            created_at_ms: 0,
        };
        let recurrence = Recurrence {
            frequency: Frequency::Hourly,
            start_local: "1970-01-01T00:00".into(),
            timezone: "UTC".into(),
        };
        let schedule = store
            .create_schedule("a", &conversation, recurrence, "Check in", 0)
            .unwrap();
        let at = |hour: i64| Occurrence {
            schedule_id: schedule.id.clone(),
            due_ms: hour * HOUR,
            manual_id: None,
        };
        for hour in [0, 1, 4] {
            let claimed = store.claim_run("a", &at(hour), &schedule.version, &[], 5 * HOUR);
            assert!(claimed.unwrap());
        }
        let mut cursor = -1;
        let scan = |cursor: &mut i64, until, limit| {
            unrun(&store, &schedule, cursor, until, limit).unwrap()
        };
        assert_eq!(
            scan(&mut cursor, 5 * HOUR, usize::MAX),
            [at(2), at(3), at(5)]
        );
        assert_eq!(cursor, HOUR);
        assert_eq!(scan(&mut cursor, 5 * HOUR, 1), [at(2)]);
        assert_eq!(scan(&mut cursor, 2 * HOUR - 1, usize::MAX), []);
        assert_eq!(cursor, HOUR);

        // One run stands in for a backlog: claiming the latest settles the older ones.
        let mut backlog = scan(&mut cursor, 5 * HOUR, usize::MAX);
        let latest = backlog.pop().unwrap();
        let claimed = store.claim_run("a", &latest, &schedule.version, &backlog, 5 * HOUR);
        assert!(claimed.unwrap());
        assert_eq!(scan(&mut cursor, 5 * HOUR, usize::MAX), []);
        assert_eq!(cursor, 5 * HOUR);
    }
}
