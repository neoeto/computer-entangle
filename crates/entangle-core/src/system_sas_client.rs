use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use entangle_proto::{
    ConsoleSessionStatus, ControlMessage, CursorShape, DisplayInfo, SystemSasAvailability,
    SystemSasOutcome, read_framed, write_framed,
};
use entangle_transport::TransportSession;
use parking_lot::{Mutex, RwLock};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};
use tokio::time::{MissedTickBehavior, interval, timeout};

use crate::client::{DisconnectKind, FrameBufferSlot, SessionTelemetry, mark_network_lost};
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

/// System-service control channel managing SAS queries/requests, console session lifecycle
/// updates, and gated desktop control/input forwarding.
#[derive(Clone)]
pub(crate) struct SystemSasClient {
    started: Instant,
    state: Arc<Mutex<State>>,
    console_status: Arc<RwLock<Option<ConsoleSessionStatus>>>,
    requests: mpsc::Sender<u64>,
}

impl SystemSasClient {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        session: TransportSession,
        mut send: impl AsyncWrite + Unpin + Send + 'static,
        mut receive: impl AsyncRead + Unpin + Send + 'static,
        mut ctrl_rx: mpsc::Receiver<ControlMessage>,
        displays: Arc<RwLock<Vec<DisplayInfo>>>,
        frames: Arc<FrameBufferSlot>,
        cursor_tx: watch::Sender<(bool, CursorShape)>,
        telemetry: Arc<RwLock<SessionTelemetry>>,
        running: Arc<AtomicBool>,
        disconnected: Arc<RwLock<DisconnectKind>>,
        supports_desktop_bridge: bool,
    ) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let console_status: Arc<RwLock<Option<ConsoleSessionStatus>>> = Arc::new(RwLock::new(None));
        let started = Instant::now();
        let updates = state.clone();
        let r_console = console_status.clone();
        let w_console = console_status.clone();
        let r_session = session.clone();
        let r_telemetry = telemetry.clone();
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
                        Ok(ControlMessage::ConsoleSessionUpdate(status)) => {
                            let streaming = status.desktop_streaming;
                            *r_console.write() = Some(status);
                            if !streaming {
                                // SECURITY: clear any stale decoded frame immediately when
                                // transitioning to locked / pre-login / logged-off / UAC-blocked!
                                frames.clear();
                            }
                        }
                        Ok(ControlMessage::DisplayList(list)) => {
                            *displays.write() = list;
                        }
                        Ok(ControlMessage::CursorUpdate { visible, shape }) => {
                            let _ = cursor_tx.send((visible, shape));
                        }
                        Ok(ControlMessage::Pong { .. }) => {
                            let metrics = r_session.metrics();
                            let mut tel = r_telemetry.write();
                            tel.rtt_ms = metrics.rtt_ms;
                            tel.route = metrics.route;
                        }
                        Ok(ControlMessage::Disconnect { reason }) => return Some(reason),
                        _ => return None,
                    }
                }
            };
            let write = async {
                let mut poll = interval(QUERY_INTERVAL);
                poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
                let mut ping_tick = interval(Duration::from_secs(2));
                ping_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
                let mut ping_seq: u64 = 1;

                loop {
                    let message = tokio::select! {
                        _ = poll.tick() => {
                            if started.elapsed() >= REPLY_TIMEOUT && updates.lock().availability.is_none() {
                                continue;
                            }
                            ControlMessage::SystemSasQuery
                        }
                        _ = ping_tick.tick(), if supports_desktop_bridge => {
                            let seq = ping_seq;
                            ping_seq = ping_seq.wrapping_add(1);
                            ControlMessage::Ping {
                                seq,
                                sent_at_us: started.elapsed().as_micros() as u64,
                            }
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
                        },
                        Some(msg) = ctrl_rx.recv() => {
                            match &msg {
                                ControlMessage::Disconnect { .. } => {
                                    let _ = timeout(
                                        Duration::from_secs(1),
                                        write_framed(&mut send, &msg, CONTROL_LIMIT),
                                    ).await;
                                    return false;
                                }
                                ControlMessage::Input(_) => {
                                    let allowed = w_console
                                        .read()
                                        .as_ref()
                                        .is_some_and(|s| s.desktop_streaming && s.input_allowed);
                                    if !allowed {
                                        continue;
                                    }
                                }
                                ControlMessage::SelectDisplay { .. }
                                | ControlMessage::ViewportUpdate { .. }
                                | ControlMessage::VideoConfigUpdate { .. }
                                | ControlMessage::RequestKeyFrame { .. } => {
                                    if !supports_desktop_bridge {
                                        continue;
                                    }
                                }
                                _ => continue,
                            }
                            msg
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
            frames.clear();
            running.store(false, Ordering::Relaxed);
            session.close("system service control stream ended");
        });
        Self {
            started,
            state,
            console_status,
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

    pub(crate) fn console_status(&self) -> Option<ConsoleSessionStatus> {
        self.console_status.read().clone()
    }

    pub(crate) fn console_status_slot(&self) -> Arc<RwLock<Option<ConsoleSessionStatus>>> {
        self.console_status.clone()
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
