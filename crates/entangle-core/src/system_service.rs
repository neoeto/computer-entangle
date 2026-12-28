//! The boot-time endpoint accepts device authentication without starting desktop components.

use std::fs;
use std::future::Future;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use entangle_identity::{DeviceId, DeviceIdentity, generate_salt, verify_session_challenge};
use entangle_proto::{
    AuthMethod, BiStreamKind, ControlMessage, DEFAULT_SYSTEM_SERVICE_PORT, HostCapabilities,
    LEGACY_PROTOCOL_VERSION, OsKind, PROTOCOL_V2, PROTOCOL_V3, PROTOCOL_VERSION, ProtoError,
    SystemSasAvailability, SystemSasOutcome, read_framed, write_framed,
};
use entangle_transport::{LanDiscovery, QuicTransport, TransportSession};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;
use tokio::time::{interval, timeout};

use crate::CoreError;

const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const APPROVAL_POLL: Duration = Duration::from_secs(1);
pub(crate) const CONTROL_LIMIT: usize = 4096;
const MAX_SESSIONS: usize = 32;
const SAS_INTERVAL: Duration = Duration::from_secs(2);

/// Supplied only by an OS service that supports the platform's secure attention sequence.
pub trait SystemSas: Send + Sync {
    fn availability(&self) -> SystemSasAvailability;
    fn request(&self) -> SystemSasOutcome;
}

struct SasControl {
    backend: Box<dyn SystemSas>,
    last_request: Mutex<Option<Instant>>,
}

impl SasControl {
    fn request(&self, still_approved: impl FnOnce() -> bool) -> Option<SystemSasOutcome> {
        let mut last = self.last_request.lock();
        if !still_approved() {
            return None;
        }
        if last.is_some_and(|at| at.elapsed() < SAS_INTERVAL) {
            return Some(SystemSasOutcome::RateLimited);
        }
        *last = Some(Instant::now());
        Some(self.backend.request())
    }
}

/// Files below the administrator-owned directory installed for the service.
/// Each approval is a separate file so changes to different devices cannot overwrite each other.
#[derive(Clone)]
pub struct SystemServiceDirectory(PathBuf);

#[derive(Serialize, Deserialize)]
struct ServiceConfig {
    name: String,
    secret: [u8; 32],
}

impl SystemServiceDirectory {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn initialize(&self, name: &str) -> io::Result<()> {
        if name.trim().is_empty() || name.len() > 80 || name.chars().any(char::is_control) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Service name must contain 1–80 bytes of printable text",
            ));
        }

        fs::create_dir_all(self.0.join("approved"))?;
        if self.0.join("service.json").try_exists()? {
            self.load()?;
            return Ok(());
        }

        write_new_file(
            &self.0.join("service.json"),
            &serde_json::to_vec(&ServiceConfig {
                name: name.to_owned(),
                secret: DeviceIdentity::generate().secret_bytes(),
            })?,
        )?;
        self.load()?;
        Ok(())
    }

    fn load(&self) -> io::Result<ServiceConfig> {
        Ok(serde_json::from_reader(fs::File::open(
            self.0.join("service.json"),
        )?)?)
    }

    pub fn info(&self) -> io::Result<(String, DeviceId)> {
        let config = self.load()?;
        let identity = DeviceIdentity::from_secret_bytes(config.secret);
        Ok((config.name, identity.device_id().clone()))
    }

    pub fn set_approved(&self, key: &[u8; 32], approved: bool) -> io::Result<()> {
        self.load()?;
        let path = self.approval_path(key);
        if approved {
            write_new_file(&path, &generate_salt())
        } else {
            match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        }
    }

    pub fn approved_devices(&self) -> io::Result<Vec<[u8; 32]>> {
        let mut keys = Vec::new();
        for entry in fs::read_dir(self.0.join("approved"))? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && let Some(name) = entry.file_name().to_str()
                && let Ok(key) = decode_device_key(name)
                && self.approval(&key).is_some()
            {
                keys.push(key);
            }
        }
        keys.sort_unstable();
        Ok(keys)
    }

    fn approval_path(&self, key: &[u8; 32]) -> PathBuf {
        self.0.join("approved").join(hex::encode(key))
    }

    fn approval(&self, key: &[u8; 32]) -> Option<[u8; 32]> {
        let path = self.approval_path(key);
        if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() == 32) {
            return None;
        }
        fs::read(path).ok()?.try_into().ok()
    }
}

fn write_new_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing service directory"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error),
    }
}

pub fn decode_device_key(value: &str) -> io::Result<[u8; 32]> {
    let mut key = [0; 32];
    hex::decode_to_slice(value, &mut key).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a 64-digit device public key",
        )
    })?;
    Ok(key)
}

pub struct SystemService {
    transport: QuicTransport,
    directory: SystemServiceDirectory,
    name: String,
    sas: Option<Arc<SasControl>>,
}

impl SystemService {
    fn bind(
        directory: SystemServiceDirectory,
        address: SocketAddr,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let config = directory.load()?;
        let transport =
            QuicTransport::bind_addr(DeviceIdentity::from_secret_bytes(config.secret), address)?;
        let port = address.port();
        if port != 0 && transport.local_addr().port() != port {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("System service UDP port {port} is unavailable"),
            )
            .into());
        }
        Ok(Self {
            transport,
            directory,
            name: config.name,
            sas: None,
        })
    }

    pub fn port(&self) -> u16 {
        self.transport.local_addr().port()
    }

    pub fn bind_default(
        directory: SystemServiceDirectory,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::bind(
            directory,
            (Ipv4Addr::UNSPECIFIED, DEFAULT_SYSTEM_SERVICE_PORT).into(),
        )
    }

    pub fn with_sas(mut self, backend: impl SystemSas + 'static) -> Self {
        self.sas = Some(Arc::new(SasControl {
            backend: Box::new(backend),
            last_request: Mutex::new(None),
        }));
        self
    }

    pub async fn run(self, stop: impl Future<Output = ()>, advertise: bool) {
        let discovery = advertise.then(|| {
            LanDiscovery::start(
                self.transport.identity().device_id().clone(),
                self.name.clone(),
                self.port(),
                true,
            )
        });
        if let Some(Err(error)) = &discovery {
            tracing::warn!(%error, "System service LAN discovery unavailable; direct connection still works");
        }

        let mut sessions = JoinSet::new();
        tokio::pin!(stop);
        loop {
            tokio::select! {
                () = &mut stop => break,
                result = self.transport.accept() => match result {
                    Ok(session) => {
                        while sessions.try_join_next().is_some() {}
                        if sessions.len() >= MAX_SESSIONS {
                            session.close("system service busy");
                            continue;
                        }
                        let identity = self.transport.identity().clone();
                        let name = self.name.clone();
                        let directory = self.directory.clone();
                        let sas = self.sas.clone();
                        sessions.spawn(async move {
                            if let Err(error) =
                                serve_session(&session, &identity, &name, &directory, sas.as_deref()).await
                            {
                                tracing::debug!(%error, "System service session ended");
                            }
                            session.close("system service session ended");
                        });
                    }
                    Err(entangle_transport::TransportError::EndpointClosed) => break,
                    Err(error) => tracing::debug!(%error, "System service transport handshake failed"),
                }
            }
        }

        self.transport.close();
        sessions.shutdown().await;
        if let Some(Ok(discovery)) = discovery {
            discovery.shutdown();
        }
    }
}

async fn serve_session(
    session: &TransportSession,
    identity: &DeviceIdentity,
    name: &str,
    directory: &SystemServiceDirectory,
    sas: Option<&SasControl>,
) -> Result<(), CoreError> {
    let peer_key = session.peer_public_key()?;
    let handshake = async {
        let (kind, mut send, mut recv) = session.accept_bi_stream().await?;
        if kind != BiStreamKind::Control {
            return Err(CoreError::AuthRejected("expected control stream".into()));
        }
        let ControlMessage::AuthHello {
            protocol_version,
            device_id,
            public_key,
            ..
        } = read_framed(&mut recv, CONTROL_LIMIT).await?
        else {
            return Err(CoreError::AuthRejected("expected AuthHello".into()));
        };

        let approval = directory.approval(&peer_key);
        if !matches!(
            protocol_version,
            PROTOCOL_VERSION | PROTOCOL_V3 | PROTOCOL_V2 | LEGACY_PROTOCOL_VERSION
        )
            || public_key != peer_key
            || DeviceId::from_public_key(&peer_key).as_str() != device_id
            || approval.is_none()
        {
            write_framed(
                &mut send,
                &ControlMessage::AuthResult {
                    accepted: false,
                    reason: Some("此设备未获准连接系统服务".into()),
                    capabilities: None,
                    displays: vec![],
                },
                CONTROL_LIMIT,
            )
            .await?;
            let _ = send.finish();
            let _ = send.stopped().await;
            return Err(CoreError::AuthRejected(
                "unauthorized system service connection".into(),
            ));
        }

        let salt = generate_salt();
        write_framed(
            &mut send,
            &ControlMessage::AuthChallenge {
                method: AuthMethod::SystemServiceKey,
                salt,
                host_device_id: identity.device_id().as_str().to_owned(),
                host_name: name.to_owned(),
                host_os: OsKind::current(),
                host_public_key: identity.public_key_bytes(),
            },
            CONTROL_LIMIT,
        )
        .await?;

        let ControlMessage::AuthResponse {
            key_signature,
            pin_proof: None,
            request_trust: false,
        } = read_framed(&mut recv, CONTROL_LIMIT).await?
        else {
            return Err(CoreError::AuthRejected(
                "expected approved device key proof".into(),
            ));
        };
        if verify_session_challenge(
            &peer_key,
            &session.tls_exporter_secret()?,
            &salt,
            &key_signature,
        )
        .is_err()
            || directory.approval(&peer_key) != approval
        {
            return Err(CoreError::AuthRejected(
                "system service key proof rejected".into(),
            ));
        }

        write_framed(
            &mut send,
            &ControlMessage::AuthResult {
                accepted: true,
                reason: None,
                capabilities: Some(HostCapabilities {
                    os: OsKind::current(),
                    host_name: name.to_owned(),
                    supported_video_codecs: vec![],
                    supports_audio: false,
                    supports_file_transfer: false,
                    supports_clipboard: false,
                }),
                displays: vec![],
            },
            CONTROL_LIMIT,
        )
        .await?;
        Ok((send, recv, approval))
    };

    let (mut send, mut recv, approved_at) = timeout(AUTH_TIMEOUT, handshake)
        .await
        .map_err(|_| CoreError::AuthRejected("system service authentication timed out".into()))??;
    let device_id = DeviceId::from_public_key(&peer_key);
    tracing::info!(device = %device_id.as_str(), "System service connection approved");

    {
        let controls = async {
            loop {
                let message = match read_framed(&mut recv, CONTROL_LIMIT).await {
                    Ok(message) => message,
                    // The first version of the client finishes its send stream after auth.
                    // Its status connection must still remain live and subject to revocation.
                    Err(ProtoError::UnexpectedEof) => return std::future::pending().await,
                    Err(error) => return Err(CoreError::from(error)),
                };

                if directory.approval(&peer_key) != approved_at {
                    return Ok(());
                }
                let reply = match message {
                    ControlMessage::SystemSasQuery => ControlMessage::SystemSasAvailability(
                        sas.map_or(SystemSasAvailability::Unavailable, |sas| {
                            sas.backend.availability()
                        }),
                    ),
                    ControlMessage::SystemSasRequest { request_id } => {
                        let outcome = match sas {
                            Some(sas) => {
                                let Some(outcome) =
                                    sas.request(|| directory.approval(&peer_key) == approved_at)
                                else {
                                    return Ok(());
                                };
                                outcome
                            }
                            None => {
                                SystemSasOutcome::Unavailable(SystemSasAvailability::Unavailable)
                            }
                        };
                        tracing::info!(device = %device_id.as_str(), ?outcome, "System service SAS request");
                        ControlMessage::SystemSasResult {
                            request_id,
                            outcome,
                        }
                    }
                    _ => {
                        return Err(CoreError::AuthRejected(
                            "unsupported system service command".into(),
                        ));
                    }
                };
                write_framed(&mut send, &reply, CONTROL_LIMIT).await?;
            }
        };
        tokio::pin!(controls);
        let mut approval = interval(APPROVAL_POLL);
        loop {
            tokio::select! {
                () = session.closed() => return Ok(()),
                result = &mut controls => {
                    result?;
                    break;
                }
                _ = approval.tick() => {
                    if directory.approval(&peer_key) != approved_at {
                        break;
                    }
                }
            }
        }
    }

    let _ = timeout(APPROVAL_POLL, async {
        let _ = write_framed(
            &mut send,
            &ControlMessage::Disconnect {
                reason: "系统服务访问权限已撤销".into(),
            },
            CONTROL_LIMIT,
        )
        .await;
        let _ = send.finish();
        let _ = send.stopped().await;
    })
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use entangle_transport::EndpointLocator;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::sync::oneshot;

    use super::*;
    use crate::{
        ClientSessionHandle, ConnectRequest, DisconnectKind, SystemSasFeedback, SystemSasStatus,
    };

    #[tokio::test]
    async fn system_service_requires_individual_approval_and_disconnects_revoked_devices() {
        let temp = tempfile::tempdir().unwrap();
        let directory = SystemServiceDirectory::new(temp.path().to_path_buf());
        directory.initialize("Test system service").unwrap();
        let (_, host_id) = directory.info().unwrap();
        directory.initialize("Reinstall").unwrap();
        assert_eq!(directory.info().unwrap().1, host_id);

        let approved = DeviceIdentity::generate();
        let unapproved = DeviceIdentity::generate();
        directory
            .set_approved(&approved.public_key_bytes(), true)
            .unwrap();

        let loopback = (Ipv4Addr::LOCALHOST, 0).into();
        let service = SystemService::bind(directory.clone(), loopback).unwrap();
        let port = service.port();
        let locator = EndpointLocator::LanDirect {
            addr: (Ipv4Addr::LOCALHOST, port).into(),
            expected_device_id: Some(host_id),
        };
        let (stop_tx, stop_rx) = oneshot::channel();
        let server = tokio::spawn(service.run(
            async {
                let _ = stop_rx.await;
            },
            false,
        ));

        let request = ConnectRequest {
            locator,
            pin_or_password: Some("123456".into()),
            request_trust: true,
            device_name: "Test controller".into(),
            preferred_codec: None,
            enable_audio: true,
            enable_clipboard: true,
            session_mode: entangle_proto::SessionMode::Desktop,
        };
        let unapproved_transport = QuicTransport::bind_addr(unapproved.clone(), loopback).unwrap();
        let rejected =
            ClientSessionHandle::connect(&unapproved_transport, &unapproved, request.clone()).await;
        assert!(
            matches!(rejected, Err(CoreError::AuthRejected(reason)) if reason.contains("未获准"))
        );

        let transport = QuicTransport::bind_addr(approved.clone(), loopback).unwrap();
        let session = ClientSessionHandle::connect(&transport, &approved, request.clone())
            .await
            .unwrap();
        assert!(session.is_connected());
        assert!(session.is_system_service_only());
        assert!(session.displays().is_empty());
        assert!(!session.capabilities.supports_file_transfer);
        assert!(!session.capabilities.supports_clipboard);
        assert!(!session.capabilities.supports_audio);
        assert!(matches!(
            session
                .file_control(entangle_proto::FileControlRequest::ListRoots)
                .await,
            Err(CoreError::DesktopUnavailable)
        ));

        directory
            .set_approved(&approved.public_key_bytes(), false)
            .unwrap();
        timeout(Duration::from_secs(4), async {
            while session.is_connected() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            session.disconnect_kind(),
            DisconnectKind::RemoteClosed(_)
        ));

        let rejected = ClientSessionHandle::connect(&transport, &approved, request).await;
        assert!(matches!(rejected, Err(CoreError::AuthRejected(_))));
        stop_tx.send(()).unwrap();
        server.await.unwrap();
    }

    struct MockSas {
        allowed: Arc<AtomicBool>,
        calls: Arc<AtomicUsize>,
    }

    impl SystemSas for MockSas {
        fn availability(&self) -> SystemSasAvailability {
            if self.allowed.load(Ordering::Relaxed) {
                SystemSasAvailability::Available
            } else {
                SystemSasAvailability::PolicyBlocked
            }
        }

        fn request(&self) -> SystemSasOutcome {
            let status = self.availability();
            if status != SystemSasAvailability::Available {
                return SystemSasOutcome::Unavailable(status);
            }
            self.calls.fetch_add(1, Ordering::Relaxed);
            SystemSasOutcome::Requested
        }
    }

    async fn wait_for_sas_status(
        session: &ClientSessionHandle,
        matches: impl Fn(SystemSasStatus) -> bool,
    ) {
        timeout(Duration::from_secs(6), async {
            loop {
                if session.system_sas_status().is_some_and(&matches) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("expected system SAS status");
    }

    #[tokio::test]
    async fn system_sas_checks_policy_on_request_and_rate_limits_across_sessions() {
        let temp = tempfile::tempdir().unwrap();
        let directory = SystemServiceDirectory::new(temp.path().to_path_buf());
        directory.initialize("Test SAS service").unwrap();
        let controller = DeviceIdentity::generate();
        directory
            .set_approved(&controller.public_key_bytes(), true)
            .unwrap();
        let allowed = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(AtomicUsize::new(0));
        let bind = (Ipv4Addr::LOCALHOST, 0).into();
        let service = SystemService::bind(directory.clone(), bind)
            .unwrap()
            .with_sas(MockSas {
                allowed: allowed.clone(),
                calls: calls.clone(),
            });
        let request = ConnectRequest {
            locator: EndpointLocator::LanDirect {
                addr: (Ipv4Addr::LOCALHOST, service.port()).into(),
                expected_device_id: Some(directory.info().unwrap().1),
            },
            pin_or_password: None,
            request_trust: false,
            device_name: "Test SAS controller".into(),
            preferred_codec: None,
            enable_audio: false,
            enable_clipboard: false,
            session_mode: entangle_proto::SessionMode::Desktop,
        };
        let (stop, stopped) = oneshot::channel();
        let server = tokio::spawn(service.run(
            async {
                let _ = stopped.await;
            },
            false,
        ));
        let transport = QuicTransport::bind_addr(controller.clone(), bind).unwrap();
        let first = ClientSessionHandle::connect(&transport, &controller, request.clone())
            .await
            .unwrap();
        let second = ClientSessionHandle::connect(&transport, &controller, request)
            .await
            .unwrap();
        let ready =
            |status: SystemSasStatus| status.availability == Some(SystemSasAvailability::Available);
        wait_for_sas_status(&first, ready).await;
        wait_for_sas_status(&second, ready).await;

        // A previously advertised capability cannot authorize a later request.
        allowed.store(false, Ordering::Relaxed);
        first.request_system_sas();
        wait_for_sas_status(&first, |status| {
            status.feedback
                == SystemSasFeedback::Reply(SystemSasOutcome::Unavailable(
                    SystemSasAvailability::PolicyBlocked,
                ))
        })
        .await;
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        allowed.store(true, Ordering::Relaxed);
        wait_for_sas_status(&first, ready).await;
        first.request_system_sas();
        wait_for_sas_status(&first, |status| {
            status.feedback == SystemSasFeedback::Reply(SystemSasOutcome::Requested)
        })
        .await;
        second.request_system_sas();
        wait_for_sas_status(&second, |status| {
            status.feedback == SystemSasFeedback::Reply(SystemSasOutcome::RateLimited)
        })
        .await;
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        stop.send(()).unwrap();
        server.await.unwrap();
    }
}
