//! The throwaway session of an agent's full check: it opens after every launch, and the agent works
//! once EVY's hook attached from it. Nothing is sent in it, and it is closed right after.
//!
//! It is an ACP open like a turn's ([`Core::begin_open`]), so no turn starts while one is open, and
//! a hook that does not attach stops the agent as it does in a turn.

use futures::FutureExt as _;

use super::checks::CheckFault;
use super::health_state::{HealthMsg, Subject};
use super::launched::Launched;
use super::turn::OpenFailed;
use super::{Core, TaskMsg};
use crate::config::Component;
use crate::model::check::ModelFault;

impl Core {
    /// Opens the session of the check `op` of the agent of `launch`, once its programs were found.
    pub(super) fn open_check_session(&mut self, op: u64, launch: u64) -> tokio::task::AbortHandle {
        let conn = self.conn().expect("only a running agent is checked");
        let conn = conn.clone();
        let paths = self.path_context().expect("a running agent has a launch");
        let cwd = paths.cwd.display().to_string();
        let checks = self.health.checks.clone();
        let programs = self.as_checked(&Subject::Agent(launch));
        self.begin_open(op, None);
        let answer = move |result| {
            TaskMsg::Health(HealthMsg::Opened {
                op,
                launch,
                result: Box::new(result),
            })
        };
        self.spawn_task(
            async move {
                answer(match checks.check(&programs).await {
                    Ok(()) => Ok(conn.new_session(&cwd).await),
                    Err(fault) => Err(fault),
                })
            },
            move |panic| answer(Err(ModelFault::Refused(panic).into())),
        )
    }

    /// The agent answered the open. The hook usually attached before that.
    pub(super) fn on_check_opened(
        &mut self,
        op: u64,
        launch: u64,
        result: Result<anyhow::Result<String>, CheckFault>,
    ) {
        let subject = Subject::Agent(launch);
        if self.health.running(&subject, op).is_none() {
            if let Ok(Ok(session_id)) = result
                && self.launched.as_ref().is_some_and(|l| l.number == launch)
            {
                self.discard_check_session(session_id);
            }
            return;
        }
        let fault = match result.map(|opened| opened.map_err(OpenFailed::open)) {
            Ok(Ok(session_id)) => {
                if let Some(check) = self.health.running(&subject, op)
                    && let Some(run) = check.running.as_mut()
                {
                    run.attaching = Some(session_id.clone());
                }
                self.admit_check_session(&session_id);
                if self.health.running(&subject, op).is_some() {
                    let line = format!("the check of {} waits for its hook", self.kind);
                    self.log.info(Component::Engine, line);
                }
                return;
            }
            // Its end is about to be told, and starts the agent again.
            Ok(Err(_))
                if self
                    .conn()
                    .is_none_or(|conn| conn.closed().now_or_never().is_some()) =>
            {
                return;
            }
            Ok(Err(failed))
                if failed.died
                    && (self.launched.as_ref()).is_some_and(Launched::open_died_without_hook) =>
            {
                return self.stop_not_attached(&format!(
                    "{} failed opening a session before its hook attached ({:#})",
                    self.kind, failed.error
                ));
            }
            Ok(Err(failed)) => CheckFault::Session(format!("{:#}", failed.error)),
            Err(fault) => fault,
        };
        self.end_check_session(&subject, fault);
    }

    /// The check of an agent ended before its hook attached.
    pub(super) fn end_check_session(&mut self, subject: &Subject, fault: CheckFault) {
        if let Some(launched) = self.launched.as_mut() {
            launched.abandon_open();
        }
        if let Some(check) = self.health.of_mut(subject) {
            check.end(subject, Err(fault));
        }
    }

    /// The agent works when its hook attached from `session_id` and that is the session its check
    /// waits for.
    pub(super) fn admit_check_session(&mut self, session_id: &str) {
        let Some(launched) = self.launched.as_mut() else {
            return;
        };
        let subject = Subject::Agent(launched.number);
        let now = self.clock.now();
        let Some(check) = self.health.of_mut(&subject).filter(|check| {
            (check.running.as_ref())
                .is_some_and(|run| run.attaching.as_deref() == Some(session_id) && run.until > now)
        }) else {
            return;
        };
        if !launched.admit(session_id) {
            return;
        }
        launched.forget_session(session_id);
        check.end(&subject, Ok(()));
        // It works, so its next unplanned end is the first one again.
        self.restart_failures = 0;
        self.discard_check_session(session_id.to_owned());
    }

    fn discard_check_session(&mut self, session_id: String) {
        let Some(conn) = self.conn().cloned() else {
            return;
        };
        let adapter = self.adapter(self.kind);
        self.tasks
            .spawn(async move { adapter.discard_session(&conn, &session_id).await });
    }
}
