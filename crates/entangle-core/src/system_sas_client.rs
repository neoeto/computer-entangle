use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use entangle_proto::{
    ControlMessage, SystemSasAvailability, SystemSasOutcome, read_framed, write_framed,
};
use entangle_transport::TransportSession;
use parking_lot::{Mutex, RwLock};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval, timeout};

use crate::client::{DisconnectKind, mark_network_lost};
use crate::system_service::CONTROL_LIMIT;

const QUERY_INTERVAL: Duration = Duration::from_secs(3);
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SystemSasFeedback {
    #[default]
    Idle,
    Pending,
    Reply(SystemSasOutcome),
    TimedOut,
}

#[derive(Clone, Copy, Debug)]
pub struct SystemSasStatus {
    pub availability: Option<SystemSasAvailability>,
    pub feedback: SystemSasFeedback,
}

#[derive(Default)]
struct State {
    availability: Option<SystemSasAvailability>,
    feedback: SystemSasFeedback,
    last_id: u64,
    pending: Option<(u64, Instant)>,
}

impl State {
    fn expire_request(&mut self) {
        if self
            .pending
            .is_some_and(|(_, at)| at.elapsed() >= REPLY_TIMEOUT)
        {
            self.pending = None;
            self.feedback = SystemSasFeedback::TimedOut;
        }
    }

    fn receive_reply(&mut self, id: u64, outcome: SystemSasOutcome) {
        self.expire_request();
        if self.pending.is_some_and(|(request, _)| request == id) {
            self.pending = None;
            self.feedback = SystemSasFeedback::Reply(outcome);
            if let SystemSasOutcome::Unavailable(availability) = outcome {
                self.availability = Some(availability);
            }
        }
    }
}

/// Separate from desktop control so normal input messages cannot enter the service stream.
#[derive(Clone)]
pub(crate) struct SystemSasClient {
    started: Instant,
    state: Arc<Mutex<State>>,
    requests: mpsc::Sender<u64>,
}

impl SystemSasClient {
    pub(crate) fn start(
        session: TransportSession,
        mut send: impl AsyncWrite + Unpin + Send + 'static,
        mut receive: impl AsyncRead + Unpin + Send + 'static,
        running: Arc<AtomicBool>,
        disconnected: Arc<RwLock<DisconnectKind>>,
    ) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let started = Instant::now();
        let updates = state.clone();
        let (requests, mut rx) = mpsc::channel(1);
        tokio::spawn(async move {
            let read = async {
                loop {
                    match read_framed(&mut receive, CONTROL_LIMIT).await {
                        Ok(ControlMessage::SystemSasAvailability(availability)) => {
                            updates.lock().availability = Some(availability);
                        }
                        Ok(ControlMessage::SystemSasResult {
                            request_id,
                            outcome,
                        }) => {
                            updates.lock().receive_reply(request_id, outcome);
                        }
                        Ok(ControlMessage::Disconnect { reason }) => return Some(reason),
                        _ => return None,
                    }
                }
            };
            let write = async {
                let mut poll = interval(QUERY_INTERVAL);
                poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
                loop {
                    let message = tokio::select! {
                        _ = poll.tick() => {
                            if started.elapsed() >= REPLY_TIMEOUT && updates.lock().availability.is_none() {
                                continue;
                            }
                            ControlMessage::SystemSasQuery
                        }
                        request = rx.recv() => match request {
                            Some(request_id) => {
                                let mut state = updates.lock();
                                state.expire_request();
                                if state.pending.is_none_or(|(id, _)| id != request_id) {
                                    continue;
                                }
                                ControlMessage::SystemSasRequest { request_id }
                            }
                            None => return false,
                        }
                    };
                    if !matches!(
                        timeout(
                            QUERY_INTERVAL,
                            write_framed(&mut send, &message, CONTROL_LIMIT)
                        )
                        .await,
                        Ok(Ok(()))
                    ) {
                        return true;
                    }
                }
            };
            tokio::pin!(read);
            let reason = tokio::select! {
                reason = &mut read => reason,
                sending_failed = write => {
                    if sending_failed {
                        updates.lock().availability = Some(SystemSasAvailability::Unavailable);
                        read.await
                    } else {
                        None
                    }
                }
            };
            if let Some(reason) = reason {
                let mut state = disconnected.write();
                if *state == DisconnectKind::StillConnected {
                    *state = DisconnectKind::RemoteClosed(reason);
                }
            } else {
                mark_network_lost(&disconnected);
            }
            running.store(false, Ordering::Relaxed);
            session.close("system service control stream ended");
        });
        Self {
            started,
            state,
            requests,
        }
    }

    pub(crate) fn status(&self) -> SystemSasStatus {
        let mut state = self.state.lock();
        state.expire_request();
        let availability = state.availability.or_else(|| {
            (self.started.elapsed() >= REPLY_TIMEOUT).then_some(SystemSasAvailability::Unavailable)
        });
        SystemSasStatus {
            availability,
            feedback: state.feedback,
        }
    }

    pub(crate) fn request(&self) {
        let mut state = self.state.lock();
        state.expire_request();
        if state.availability != Some(SystemSasAvailability::Available) || state.pending.is_some() {
            return;
        }
        state.last_id = state.last_id.wrapping_add(1);
        if self.requests.try_send(state.last_id).is_ok() {
            state.pending = Some((state.last_id, Instant::now()));
            state.feedback = SystemSasFeedback::Pending;
        }
    }
}
