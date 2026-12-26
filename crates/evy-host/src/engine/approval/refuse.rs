//! How the checks a turn waits for end without an answer of their own: the turn is stopped or over, a
//! question expired, or a check EVY needs could not be made. The last has one way to refuse,
//! [`Core::refuse_unchecked`].

use evy_contracts::Denial;
use evy_contracts::parts::{Blocked, PartId, troubles};
use tokio::sync::oneshot;

use super::native::answer_native;
use super::unchecked::{CLASSIFIER, Cause, Part, Unmade};
use super::{Asks, Intent, OpState, deny};
use crate::acp::PermissionReply;
use crate::config::Component;
use crate::engine::Core;
use crate::engine::audit::{AuditReason, Code};
use crate::engine::facts::OWN_TOOLS;
use crate::engine::health_state::Asker;
use crate::engine::messages_state::Saying;
use crate::engine::operations::Event as Audit;
use crate::engine::policy::Category;
use crate::engine::texts::TEXT;
use crate::engine::turn::Turn;
use crate::tools::permissions::CheckReply;

impl Core {
    /// The one way to refuse a step because a check of it could not be made. It ends the task: every
    /// call the turn holds is denied, those with their checks made included, so none runs afterwards.
    /// When no part of EVY is at fault, all I asked for in the turn comes back with its end.
    pub(super) fn refuse_unchecked(&mut self, unmade: Unmade, cause: Cause) {
        self.log.warn(
            Component::Engine,
            format!(
                "a step was refused unchecked ({unmade:?}): {}; stopping the turn",
                cause.words()
            ),
        );
        if let Some(turn) = self.turn.as_mut()
            && matches!(cause, Cause::Unusable)
            && turn.scheduled.is_none()
        {
            turn.approvals.returned = Some(turn.said());
        }
        let told = unmade.told();
        if let Some(turn) = self.turn.as_mut()
            && turn.approvals.end_error.is_none()
        {
            turn.told = Some(told.clone());
            let (chat, about) = (turn.conversation_id.clone(), turn.turn_id.clone());
            self.say(Saying::notice(chat, about, told.clone()));
        }
        self.stop_turn(&told, Denial::Unavailable, Denial::Unavailable);
        if matches!(cause, Cause::Prerequisite(Part::Model)) {
            self.request_full_check(PartId::LocalModel, Asker::Health);
        }
    }

    /// Why a call of the turn `generation` in `session` is not of the live turn. `None`: it is.
    pub(super) fn not_live(&self, generation: u64, session: &str) -> Option<Denial> {
        if self.live_context(generation, session).is_some() {
            return None;
        }
        let other_session = (self.turn.as_ref())
            .and_then(Turn::streaming_session)
            .is_some_and(|streaming| streaming != session);
        Some(if other_session {
            Denial::UnknownSession
        } else {
            Denial::NoActiveTurn
        })
    }

    /// Refuses a call of `tool` that arrives while a part EVY needs is failed or being checked, also
    /// in a task that a switch lets finish. EVY's own tools need no part. Gives `reply` back when
    /// nothing is in the way.
    pub(super) fn refuse_blocked(
        &mut self,
        tool: &str,
        reply: oneshot::Sender<CheckReply>,
    ) -> Option<oneshot::Sender<CheckReply>> {
        if OWN_TOOLS.contains(tool) {
            return Some(reply);
        }
        let Some(blocked) = self.unmade_for_parts() else {
            return Some(reply);
        };
        deny(reply, Denial::Unavailable);
        self.refuse_unchecked(blocked, Cause::Blocked);
        None
    }

    /// Why no step may go ahead while a part EVY needs is failed or being checked. `None`: all work.
    /// It is asked as a call arrives and again as it is allowed, since a part can fail in between.
    pub(super) fn unmade_for_parts(&self) -> Option<Unmade> {
        match self.blocked_by_parts()? {
            Blocked::Failed { parts } | Blocked::GettingReady { parts } => {
                Some(Unmade::Blocked(troubles(&parts)))
            }
            Blocked::Closing
            | Blocked::SwitchingBack { .. }
            | Blocked::Switching { .. }
            | Blocked::Updating { .. } => None,
        }
    }

    pub(in crate::engine) fn overflow(&mut self) {
        self.log.warn(
            Component::Engine,
            "too many permission questions at once; stopping the turn",
        );
        self.stop_turn(
            &TEXT.turn_errors.too_many_questions,
            Denial::TooManyQuestions,
            Code::Cancelled,
        );
    }

    pub(in crate::engine) fn expire_approvals(&mut self) {
        let now = self.clock.now();
        let Some(approvals) = self.turn.as_ref().map(|turn| &turn.approvals) else {
            return;
        };
        if approvals.unscored_deadline().is_some_and(|at| at <= now) {
            return self.refuse_unchecked(Unmade::ScoreInTime, CLASSIFIER);
        }
        if approvals.question_deadline().is_none_or(|at| at > now) {
            return;
        }
        self.log.info(
            Component::Engine,
            "a permission question was not answered in time; stopping the turn",
        );
        self.stop_turn(
            &TEXT.turn_errors.expired,
            Denial::Expired,
            Code::AuthorityExpired,
        );
    }

    /// Ends the turn with `error` in its chat, scheduled turns included. Every waiting check is denied
    /// for `reason` before the runtime is told to stop, and none is allowed afterwards.
    fn stop_turn(&mut self, error: &str, reason: Denial, audited: impl Into<AuditReason>) {
        if let Some(turn) = self.turn.as_mut() {
            turn.approvals.interrupted = true;
            turn.approvals
                .end_error
                .get_or_insert_with(|| error.to_owned());
        }
        self.retire_approvals(reason, audited);
        self.cancel_turn();
    }

    pub(in crate::engine) fn on_check_left(&mut self) {
        if let Some(turn) = self.turn.as_mut() {
            turn.approvals
                .looking
                .retain(|looked| !looked.check.reply.is_closed());
        }
        let left: Vec<String> = self.turn.as_ref().map_or_default(|turn| {
            (turn.approvals.ops.iter())
                .filter(|g| g.reply.is_closed())
                .map(|g| g.op.id().to_owned())
                .collect()
        });
        for id in left {
            if let Some(turn) = self.turn.as_mut()
                && turn
                    .approvals
                    .op(&id)
                    .is_some_and(|op| matches!(op.state, OpState::Asking { .. }))
            {
                turn.approvals.interrupted = true;
            }
            let category = self
                .turn
                .as_ref()
                .and_then(|t| t.approvals.op(&id))
                .map(|g| g.assessment.category.clone());
            self.close_operation(
                &id,
                Denial::Cancelled,
                category
                    .map(|category| Audit::denied(category, AuditReason::Store(Code::Cancelled))),
            );
        }
    }

    /// Stop issuing grants: every waiting check is denied and every native request answered
    /// `cancelled`. Called when the turn is cancelled or ends.
    pub(in crate::engine) fn cancel_approvals(&mut self) {
        self.retire_approvals(Denial::Cancelled, Code::Cancelled);
    }

    /// Ends everything the turn waits for: checks are denied, native requests answered `cancelled`,
    /// and intent extraction and scoring cancelled. Stop, expiry, overflow, the end of the turn and
    /// shutdown come here; a switch's drain does not, so its questions stay answerable until the
    /// turn ends.
    fn retire_approvals(&mut self, reason: Denial, audited: impl Into<AuditReason>) {
        let audited = audited.into();
        let conn = self.conn().cloned();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;
        // A name that failed once is not tried again for steps that are gone.
        (self.approvals.naming).retain(|_, naming| naming.failed.is_none());
        // Cancel the calls and discard any result already queued.
        approvals.extraction = None;
        approvals.intent = Intent::None;
        if !approvals.questions.is_empty() {
            approvals.interrupted = true;
        }
        for question in approvals.questions.drain(..) {
            if let Asks::Native { key, .. } = question.asks {
                answer_native(conn.as_deref(), &self.log, &key, PermissionReply::Cancelled);
            }
        }
        for looked in approvals.looking.drain(..) {
            deny(looked.check.reply, reason);
        }
        let closing: Vec<(String, Category)> = (approvals.ops.iter())
            .map(|g| (g.op.id().to_owned(), g.assessment.category.clone()))
            .collect();
        for (id, category) in closing {
            let audit = Audit::denied(category, audited);
            self.close_operation(&id, reason, Some(audit));
        }
    }
}
