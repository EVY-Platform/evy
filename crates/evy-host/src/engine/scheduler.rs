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
use crate::api::{MissedSchedule, ModelState};
use crate::record::{ConversationBody, format_utc_ms, new_id, now_ms, title_from_prompt};
use crate::schedule::{Frequency, Occurrence, Recurrence, RunState, Schedule, ScheduleStatus};
use crate::sync::{SchedulerOffer, SchedulerRank};
use crate::tools::ToolRequest;

const TICK: Duration = Duration::from_secs(1);
const PEER_STARTUP_GRACE: Duration = Duration::from_secs(4);
const SETUP_RETRY_DELAY: Duration = Duration::from_secs(3);
const OFFLINE_GAP_MS: i64 = 60_000;
const MAX_MISSED_BATCH: usize = 100;
const SOURCE: &str = "scheduler";

#[derive(Clone)]
pub(super) struct ScheduledTurn {
    pub(super) occurrence: Occurrence,
    pub(super) version: String,
    pub(super) started: bool,
}

pub(super) struct Scheduler {
    pub(super) tick_at: Instant,
    started: Instant,
    last_tick_ms: i64,
    open_since_ms: i64,
    elected: bool,
    caught_up: bool,
    covered: HashMap<String, i64>,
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
            covered: HashMap::new(),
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
        tokio::spawn(async move {
            let _ = tx.send(host_rank().await);
        });
    }
}

impl Core {
    pub(super) fn recover_schedules(&mut self) {
        for (occurrence, version) in
            self.store
                .open_attempts(&self.host_id)
                .unwrap_or_else(|error| {
                    self.log
                        .error(SOURCE, format!("reading runs for recovery: {error:#}"));
                    Vec::new()
                })
        {
            self.update_run(&occurrence, &version, RunState::Interrupted);
        }
    }

    pub(super) fn update_run(&self, occurrence: &Occurrence, version: &str, state: RunState) {
        if let Err(error) =
            self.store
                .transition_run(&self.host_id, occurrence, version, state, now_ms())
        {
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
                .is_none_or(|turn| turn.scheduled.as_ref().is_some_and(|run| !run.started))
            && !self
                .switch
                .as_ref()
                .is_some_and(|switch| switch.admission_closed()))
        .then_some(self.scheduler.rank);
        let local = rank.map(|rank| (rank, self.host_id.as_str()));
        let winner = peers
            .iter()
            .filter_map(|(id, offer)| offer.as_ref()?.rank.map(|rank| (rank, id.as_str())))
            .chain(local)
            .max_by(|(left_rank, left_id), (right_rank, right_id)| {
                left_rank
                    .cmp(right_rank)
                    .then_with(|| right_id.cmp(left_id))
            })
            .map(|(_, host)| host);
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
        let runs = self.store.requested_runs()?;
        self.scheduler.covered.retain(|version, _| {
            schedules
                .iter()
                .any(|schedule| &schedule.version == version)
        });
        self.scheduler.setup_retries.retain(|_, (version, _)| {
            schedules
                .iter()
                .any(|schedule| &schedule.version == version)
        });
        let retries = &self.scheduler.setup_retries;
        let mut missed = Vec::new();
        let mut next = None::<(Occurrence, &Schedule)>;
        let mut consider = |occurrence: Occurrence, schedule| {
            if retries
                .get(&occurrence)
                .is_some_and(|(_, retry_at)| *retry_at > Instant::now())
            {
                return false;
            }
            if next
                .as_ref()
                .is_none_or(|(previous, _)| occurrence.due_ms < previous.due_ms)
            {
                next = Some((occurrence, schedule));
            }
            true
        };
        for schedule in schedules
            .iter()
            .filter(|schedule| schedule.status == ScheduleStatus::Active)
        {
            for run in runs.iter().filter(|run| {
                run.occurrence.schedule_id == schedule.id && run.version == schedule.version
            }) {
                consider(run.occurrence.clone(), schedule);
            }
            let covered = self
                .scheduler
                .covered
                .entry(schedule.version.clone())
                .or_insert_with(|| schedule.effective_ms.saturating_sub(1));
            let mut after = *covered;
            let mut occurrences = Vec::new();
            while let Some(due_ms) = schedule
                .recurrence
                .next_after(after)?
                .filter(|due| *due <= now && *due < open_since)
            {
                let occurrence = Occurrence {
                    schedule_id: schedule.id.clone(),
                    due_ms,
                    manual_id: None,
                };
                after = due_ms;
                if self.store.run(&occurrence)?.is_some() {
                    if occurrences.is_empty() {
                        *covered = due_ms;
                    }
                    continue;
                }
                occurrences.push(occurrence);
                if occurrences.len() == MAX_MISSED_BATCH {
                    break;
                }
            }
            let mut live_after = (*covered).max(open_since.saturating_sub(1));
            let mut live_gap = !occurrences.is_empty();
            while let Some(due_ms) = schedule
                .recurrence
                .next_after(live_after)?
                .filter(|due| *due <= now)
            {
                let occurrence = Occurrence {
                    schedule_id: schedule.id.clone(),
                    due_ms,
                    manual_id: None,
                };
                if self.store.run(&occurrence)?.is_none() {
                    if consider(occurrence, schedule) {
                        break;
                    }
                    live_gap = true;
                } else if !live_gap {
                    *covered = due_ms;
                }
                live_after = due_ms;
            }
            if self.scheduler.caught_up && !occurrences.is_empty() {
                missed.push(MissedSchedule {
                    conversation_id: schedule.conversation_id.clone(),
                    prompt: schedule.prompt.clone(),
                    version: schedule.version.clone(),
                    occurrences,
                });
            }
        }
        self.snap.missed_schedules = missed;
        if self.scheduler.elected
            && self.admission_error().is_none()
            && let Some((occurrence, schedule)) = next
        {
            self.admit_prompt(
                Some(schedule.conversation_id.clone()),
                schedule.prompt.clone(),
                Some(ScheduledTurn {
                    occurrence,
                    version: schedule.version.clone(),
                    started: false,
                }),
            );
        }
        Ok(())
    }

    pub(super) fn claim_scheduled_turn(&mut self, turn: &ScheduledTurn) -> Result<bool> {
        self.elect_scheduler();
        if !self.scheduler.elected {
            return Ok(false);
        }
        let claimed = self.store.transition_run(
            &self.host_id,
            &turn.occurrence,
            &turn.version,
            RunState::Started,
            now_ms(),
        )?;
        if claimed {
            self.scheduler.setup_retries.remove(&turn.occurrence);
        }
        Ok(claimed)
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
        if !self
            .snap
            .missed_schedules
            .iter()
            .any(|group| group.occurrences == occurrences && group.version == version)
        {
            return;
        }
        let pending: Vec<_> = occurrences
            .into_iter()
            .map(|item| (item, version.clone()))
            .collect();
        if let Err(error) = self
            .store
            .decide_missed(&self.host_id, &pending, run, now_ms())
        {
            self.log.error(
                SOURCE,
                format!("recording a missed-run decision: {error:#}"),
            );
        }
    }

    pub(super) fn on_tool_request(&mut self, request: ToolRequest) {
        if request.reply.is_closed() {
            return;
        }
        let mutation = request.name.starts_with("schedule_") && request.name != "schedule_list";
        let key = mutation.then(|| (request.name.clone(), request.arguments.to_string()));
        let result = self.call_tool(
            request.runtime,
            request.turn,
            &request.name,
            request.arguments,
            key.as_ref(),
        );
        if let (Some(key), Ok(value), Some(turn)) = (key, &result, self.turn.as_mut()) {
            turn.tool_results.insert(key, value.clone());
        }
        let _ = request
            .reply
            .send(result.map_err(|error| format!("{error:#}")));
    }

    fn call_tool(
        &self,
        runtime: crate::runtime::RuntimeKind,
        generation: u64,
        name: &str,
        arguments: Value,
        key: Option<&(String, String)>,
    ) -> Result<Value> {
        let turn = self
            .turn
            .as_ref()
            .filter(|turn| {
                turn.runtime == runtime
                    && turn.generation == generation
                    && !turn.cancelling
                    && self.closing.is_none()
                    && matches!(turn.phase, TurnPhase::Streaming { .. })
            })
            .ok_or_else(|| anyhow!("The turn that requested this tool is no longer active."))?;
        let now = now_ms();
        match name {
            "evy_time" => {
                let zone = host_time_zone();
                let local = zone.and_then(|zone| {
                    DateTime::<Utc>::from_timestamp_millis(now)
                        .map(|time| time.with_timezone(&zone).to_rfc3339())
                });
                return Ok(
                    json!({"utc": format_utc_ms(now), "local": local, "time_zone": zone.map(|zone| zone.name())}),
                );
            }
            "schedule_list" => {
                let schedules: Vec<_> = self
                    .store
                    .schedules()?
                    .into_iter()
                    .filter(|schedule| schedule.status != ScheduleStatus::Removed)
                    .collect();
                return Ok(serde_json::to_value(schedules)?);
            }
            _ => {}
        }
        if turn.scheduled.is_some() {
            bail!("A scheduled turn cannot create, change or run schedules.");
        }
        if let Some(result) = key.and_then(|key| turn.tool_results.get(key)) {
            return Ok(result.clone());
        }
        if name == "schedule_create" {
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
            let conversation = ConversationBody {
                id: turn.conversation_id.clone(),
                title: title_from_prompt(&turn.user_text),
                created_at_ms: turn.started_at_ms,
            };
            let schedule = if let Some(id) = input.id {
                self.store.update_schedule(
                    &self.host_id,
                    &id,
                    recurrence,
                    input.prompt.trim(),
                    now,
                )?
            } else {
                self.store.create_schedule(
                    &self.host_id,
                    &conversation,
                    recurrence,
                    input.prompt.trim(),
                    now,
                )?
            };
            return Ok(json!({"schedule": schedule, "next_due_utc": format_utc_ms(due)}));
        }
        let input: ScheduleId = serde_json::from_value(arguments)?;
        let status = match name {
            "schedule_pause" => ScheduleStatus::Paused,
            "schedule_resume" => ScheduleStatus::Active,
            "schedule_remove" => ScheduleStatus::Removed,
            "schedule_run" => {
                let schedule = self
                    .store
                    .schedule(&input.id)?
                    .ok_or_else(|| anyhow!("Schedule not found."))?;
                let occurrence = Occurrence {
                    schedule_id: schedule.id,
                    due_ms: now,
                    manual_id: Some(new_id()),
                };
                if !self.store.transition_run(
                    &self.host_id,
                    &occurrence,
                    &schedule.version,
                    RunState::Requested,
                    now,
                )? {
                    bail!("This schedule is no longer active.");
                }
                return Ok(json!({"queued": occurrence}));
            }
            _ => bail!("Unknown tool."),
        };
        let schedule = self
            .store
            .set_schedule_status(&self.host_id, &input.id, status, now)?;
        Ok(serde_json::to_value(schedule)?)
    }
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

async fn host_rank() -> SchedulerRank {
    // The current shipped desktop host is macOS. Unsupported readings have the lowest preference.
    let (battery, memory) = tokio::join!(
        probe("/usr/bin/pmset", &["-g", "batt"]),
        probe("/usr/bin/vm_stat", &[])
    );
    SchedulerRank {
        plugged_in: battery.is_some_and(|line| line.contains("'AC Power'")),
        enough_memory: memory
            .as_deref()
            .and_then(available_memory)
            .is_some_and(|bytes| bytes >= 1024 * 1024 * 1024),
    }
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
