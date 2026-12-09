//! Non-blocking Unix domain socket NDJSON IPC server and push-event broadcaster.

use std::collections::VecDeque;
use std::env;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use gwm_core::{IpcEvent, IpcRequest, IpcResponse, decode_ndjson_line, encode_ndjson_line};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction};
use tracing::{debug, info, warn};

use crate::error::CompositorError;
use crate::state::CompositorState;

/// Maximum buffered incoming bytes per client connection before dropping the connection.
const MAX_REQUEST_BUFFER_BYTES: usize = 64 * 1024;
/// Maximum queued outgoing bytes per push-event subscriber before dropping slow clients.
const MAX_SUBSCRIBER_BUFFER_BYTES: usize = 64 * 1024;

/// Computes the canonical IPC socket path `$XDG_RUNTIME_DIR/gwm/<WAYLAND_DISPLAY>.sock`.
pub(crate) fn socket_path_for_display(wayland_display: &str) -> PathBuf {
    let base = env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(env::temp_dir, PathBuf::from);
    base.join("gwm").join(format!("{wayland_display}.sock"))
}

/// Removes the IPC socket file on clean compositor shutdown (best-effort).
pub(crate) fn remove_socket_file(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => debug!(path = %path.display(), "unlinked IPC socket"),
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => warn!(path = %path.display(), %err, "failed to unlink IPC socket"),
    }
}

/// Binds a non-blocking [`UnixListener`] at `path`, cleaning any stale socket left by a crash.
pub(crate) fn bind_ipc_listener(path: &Path) -> Result<UnixListener, CompositorError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| {
            CompositorError::Ipc(format!(
                "failed to create IPC socket directory {}: {err}",
                parent.display()
            ))
        })?;
    }

    if path.exists() {
        if UnixStream::connect(path).is_ok() {
            return Err(CompositorError::Ipc(format!(
                "IPC socket {} is already in use by another process",
                path.display()
            )));
        }
        warn!(path = %path.display(), "removing stale IPC socket file");
        fs::remove_file(path).map_err(|err| {
            CompositorError::Ipc(format!(
                "failed to remove stale IPC socket {}: {err}",
                path.display()
            ))
        })?;
    }

    let listener = UnixListener::bind(path).map_err(|err| {
        CompositorError::Ipc(format!(
            "failed to bind IPC socket {}: {err}",
            path.display()
        ))
    })?;
    listener.set_nonblocking(true).map_err(|err| {
        let _ = fs::remove_file(path);
        CompositorError::Ipc(format!("failed to set IPC listener non-blocking: {err}"))
    })?;

    info!(path = %path.display(), "bound gwm IPC Unix socket");
    Ok(listener)
}

struct SubscriberClient {
    stream: UnixStream,
    pending: VecDeque<u8>,
}

impl SubscriberClient {
    fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            pending: VecDeque::new(),
        }
    }

    /// Enqueues `bytes` and attempts a non-blocking flush. Returns `false` if the subscriber
    /// disconnected or exceeded the backpressure buffer cap and must be dropped.
    fn push_and_flush(&mut self, bytes: &[u8]) -> bool {
        if self.pending.len().saturating_add(bytes.len()) > MAX_SUBSCRIBER_BUFFER_BYTES {
            debug!("dropping slow IPC subscriber (backpressure cap exceeded)");
            return false;
        }
        self.pending.extend(bytes);
        self.flush()
    }

    /// Attempts to drain queued bytes without blocking. Returns `false` if the peer is gone.
    fn flush(&mut self) -> bool {
        while !self.pending.is_empty() {
            let (front, _) = self.pending.as_slices();
            if front.is_empty() {
                self.pending.make_contiguous();
                continue;
            }
            match self.stream.write(front) {
                Ok(0) => return false,
                Ok(written) => {
                    self.pending.drain(..written);
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    return true;
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                Err(err) => {
                    debug!(%err, "dropping disconnected IPC subscriber");
                    return false;
                }
            }
        }
        true
    }
}

/// Non-blocking broadcast hub for subscribed IPC clients stored on [`CompositorState`].
#[derive(Default)]
pub(crate) struct IpcBroadcaster {
    subscribers: Vec<SubscriberClient>,
}

impl IpcBroadcaster {
    /// Registers a newly subscribed client stream and writes the initial `Subscribed` snapshot.
    pub(crate) fn add_subscriber(&mut self, stream: UnixStream, initial_response: &IpcResponse) {
        if let Err(err) = stream.set_nonblocking(true) {
            warn!(%err, "failed to set IPC subscriber non-blocking");
            return;
        }
        let Ok(encoded) = encode_ndjson_line(initial_response) else {
            warn!("failed to encode initial IPC Subscribed response");
            return;
        };

        let mut client = SubscriberClient::new(stream);
        if client.push_and_flush(encoded.as_bytes()) {
            self.subscribers.push(client);
            debug!(
                subscribers = self.subscribers.len(),
                "registered IPC event subscriber"
            );
        }
    }

    /// Broadcasts `event` as a single NDJSON line to all active subscribers.
    ///
    /// Performs zero allocations when no subscribers are connected.
    pub(crate) fn broadcast(&mut self, event: &IpcEvent) {
        if self.subscribers.is_empty() {
            return;
        }
        let Ok(encoded) = encode_ndjson_line(event) else {
            warn!(?event, "failed to encode IPC event");
            return;
        };
        let bytes = encoded.as_bytes();
        self.subscribers
            .retain_mut(|client| client.push_and_flush(bytes));
    }

    /// Drains any buffered subscriber output without blocking and prunes dead subscribers.
    pub(crate) fn flush_subscribers(&mut self) {
        if self.subscribers.is_empty() {
            return;
        }
        self.subscribers.retain_mut(SubscriberClient::flush);
    }

    /// Returns the number of currently connected subscribers.
    #[cfg(test)]
    pub(crate) fn subscriber_count(&self) -> usize {
        self.subscribers.len()
    }
}

/// Registers the IPC [`UnixListener`] and dynamic per-client `calloop` sources.
///
/// Generic over event loop data `D` so both `winit`, future `udev`, and headless unit tests
/// share the exact same non-blocking NDJSON server loop.
pub(crate) fn register_ipc_sources<D, F, M>(
    loop_handle: &LoopHandle<'static, D>,
    socket_path: &Path,
    get_state: F,
    on_mutation: M,
) -> Result<(), CompositorError>
where
    D: 'static,
    F: Fn(&mut D) -> &mut CompositorState + Clone + 'static,
    M: Fn(&mut D) + Clone + 'static,
{
    let listener = bind_ipc_listener(socket_path)?;
    let handle_for_clients = loop_handle.clone();

    loop_handle
        .insert_source(
            Generic::new(listener, Interest::READ, Mode::Level),
            move |_, listener_fd, data| {
                loop {
                    match listener_fd.accept() {
                        Ok((stream, _addr)) => {
                            if let Err(err) = stream.set_nonblocking(true) {
                                warn!(%err, "failed to set accepted IPC client non-blocking");
                                continue;
                            }
                            if let Err(err) = insert_client_source(
                                &handle_for_clients,
                                stream,
                                get_state.clone(),
                                on_mutation.clone(),
                            ) {
                                warn!(%err, "failed to register IPC client source in calloop");
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == ErrorKind::Interrupted => {}
                        Err(err) => {
                            warn!(%err, "IPC listener accept error");
                            break;
                        }
                    }
                }
                let _ = data;
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| CompositorError::Ipc(format!("failed to register IPC listener: {err}")))?;

    Ok(())
}

fn insert_client_source<D, F, M>(
    loop_handle: &LoopHandle<'static, D>,
    stream: UnixStream,
    get_state: F,
    on_mutation: M,
) -> Result<(), CompositorError>
where
    D: 'static,
    F: Fn(&mut D) -> &mut CompositorState + 'static,
    M: Fn(&mut D) + 'static,
{
    let mut read_buf: Vec<u8> = Vec::new();
    let mut chunk = [0_u8; 4096];

    loop_handle
        .insert_source(
            Generic::new(stream, Interest::READ, Mode::Level),
            move |_, stream_fd, data| {
                let mut eof = false;
                loop {
                    match (&**stream_fd).read(&mut chunk) {
                        Ok(0) => {
                            eof = true;
                            break;
                        }
                        Ok(n) => {
                            if read_buf.len().saturating_add(n) > MAX_REQUEST_BUFFER_BYTES {
                                warn!("dropping IPC client exceeding request buffer limit");
                                return Ok(PostAction::Remove);
                            }
                            read_buf.extend_from_slice(&chunk[..n]);
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == ErrorKind::Interrupted => {}
                        Err(err) => {
                            debug!(%err, "IPC client read error; closing connection");
                            return Ok(PostAction::Remove);
                        }
                    }
                }

                while let Some(newline_pos) = read_buf.iter().position(|&b| b == b'\n') {
                    let line_bytes: Vec<u8> = read_buf.drain(..=newline_pos).collect();
                    let line = String::from_utf8_lossy(&line_bytes);
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }

                    let request = match decode_ndjson_line::<IpcRequest>(trimmed) {
                        Ok(req) => req,
                        Err(err) => {
                            let resp = IpcResponse::Error {
                                message: format!("invalid IPC request: {err}"),
                            };
                            if !write_response_nonblocking(stream_fd, &resp) {
                                return Ok(PostAction::Remove);
                            }
                            continue;
                        }
                    };

                    if matches!(request, IpcRequest::Subscribe) {
                        let state = get_state(data);
                        let initial = IpcResponse::Subscribed {
                            snapshot: state.state_snapshot(),
                        };
                        match stream_fd.try_clone() {
                            Ok(sub_stream) => {
                                state.ipc.add_subscriber(sub_stream, &initial);
                            }
                            Err(err) => {
                                warn!(%err, "failed to clone UnixStream for IPC subscriber");
                            }
                        }
                        // Ownership of this connection transfers to `IpcBroadcaster`.
                        return Ok(PostAction::Remove);
                    }

                    let (response, mutated) = {
                        let state = get_state(data);
                        state.handle_ipc_request(request)
                    };

                    if mutated {
                        on_mutation(data);
                    }
                    if !write_response_nonblocking(stream_fd, &response) {
                        return Ok(PostAction::Remove);
                    }
                }

                if eof {
                    Ok(PostAction::Remove)
                } else {
                    Ok(PostAction::Continue)
                }
            },
        )
        .map_err(|err| CompositorError::Ipc(format!("failed to register IPC client: {err}")))?;

    Ok(())
}

fn write_response_nonblocking(stream: &UnixStream, response: &IpcResponse) -> bool {
    let Ok(encoded) = encode_ndjson_line(response) else {
        warn!("failed to encode IPC response");
        return false;
    };

    let bytes = encoded.as_bytes();
    let mut offset = 0;
    let mut attempts = 0_u8;

    while offset < bytes.len() {
        match (&*stream).write(&bytes[offset..]) {
            Ok(0) => return false,
            Ok(written) => {
                offset += written;
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                attempts = attempts.saturating_add(1);
                if attempts > 8 {
                    debug!("IPC client write blocked; dropping slow response consumer");
                    return false;
                }
                std::thread::yield_now();
            }
            Err(err) => {
                debug!(%err, "IPC client write error");
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use std::ffi::OsString;
    use std::io::{BufRead, BufReader};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use gwm_core::{MonitorRole, Topology};
    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::wayland_server::Display;

    use super::*;
    use crate::config::RuntimeOptions;

    struct TestLoopData {
        state: CompositorState,
        mutations: usize,
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "gwm-ipc-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_headless_state(dir: &Path) -> (CompositorState, Display<CompositorState>) {
        let display = Display::<CompositorState>::new().unwrap();
        let display_handle = display.handle();
        let options = RuntimeOptions {
            config_path: Some(dir.join("config.toml")),
            state_file: Some(dir.join("window_memory.dev.json")),
            autostart: false,
            dev_mode: true,
            xwayland: false,
        };
        let mut state = CompositorState::new(
            display_handle,
            Topology::nested_dev(),
            OsString::from("wayland-ipc-test"),
            &options,
        )
        .unwrap();
        state.ipc_socket_path = dir.join("gwm.sock");
        (state, display)
    }

    fn dispatch_rounds(event_loop: &mut EventLoop<'static, TestLoopData>, data: &mut TestLoopData) {
        for _ in 0..4 {
            event_loop
                .dispatch(Some(Duration::from_millis(10)), data)
                .unwrap();
        }
    }

    fn connect_client(sock_path: &Path) -> (UnixStream, BufReader<UnixStream>) {
        let stream = UnixStream::connect(sock_path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        (stream, reader)
    }

    fn send_request(
        stream: &mut UnixStream,
        req: &IpcRequest,
        event_loop: &mut EventLoop<'static, TestLoopData>,
        data: &mut TestLoopData,
    ) {
        stream
            .write_all(encode_ndjson_line(req).unwrap().as_bytes())
            .unwrap();
        dispatch_rounds(event_loop, data);
    }

    fn read_next_json<T: serde::de::DeserializeOwned>(reader: &mut BufReader<UnixStream>) -> T {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        decode_ndjson_line(&line).unwrap()
    }

    #[test]
    fn ipc_unix_socket_request_response_and_subscribe_streaming() {
        let dir = unique_temp_dir("roundtrip");
        let (state, _display) = make_headless_state(&dir);
        let sock_path = state.ipc_socket_path.clone();

        let mut event_loop: EventLoop<'static, TestLoopData> = EventLoop::try_new().unwrap();
        register_ipc_sources(
            &event_loop.handle(),
            &sock_path,
            |data: &mut TestLoopData| &mut data.state,
            |data: &mut TestLoopData| {
                data.mutations += 1;
            },
        )
        .unwrap();

        let mut loop_data = TestLoopData {
            state,
            mutations: 0,
        };

        // 1. Query outputs and verify invalid JSON returns IpcResponse::Error.
        let (mut req_stream, mut req_reader) = connect_client(&sock_path);
        send_request(
            &mut req_stream,
            &IpcRequest::GetOutputs,
            &mut event_loop,
            &mut loop_data,
        );
        match read_next_json::<IpcResponse>(&mut req_reader) {
            IpcResponse::Outputs { outputs } => {
                assert_eq!(outputs.len(), 2);
                assert!(outputs.iter().any(|o| o.role == MonitorRole::Primary));
                assert!(outputs.iter().any(|o| o.role == MonitorRole::Secondary));
            }
            other => panic!("expected Outputs response, got {other:?}"),
        }

        req_stream.write_all(b"{broken json\n").unwrap();
        dispatch_rounds(&mut event_loop, &mut loop_data);
        assert!(matches!(
            read_next_json::<IpcResponse>(&mut req_reader),
            IpcResponse::Error { .. }
        ));

        // 2. Subscribe and verify initial snapshot + SwapOutputs -> OutputsSwapped + WindowChanged.
        let (mut sub_stream, mut sub_reader) = connect_client(&sock_path);
        send_request(
            &mut sub_stream,
            &IpcRequest::Subscribe,
            &mut event_loop,
            &mut loop_data,
        );
        assert!(matches!(
            read_next_json::<IpcResponse>(&mut sub_reader),
            IpcResponse::Subscribed { .. }
        ));
        assert_eq!(loop_data.state.ipc.subscriber_count(), 1);

        let dp_id = loop_data
            .state
            .core
            .topology
            .output_by_role(MonitorRole::Primary)
            .unwrap()
            .0;
        let dp_rect = gwm_core::LogicalRect::new(100, 100, 640, 360);
        let win_id = loop_data.state.core.windows.insert(gwm_core::WindowRecord {
            app_id: Some(String::from("foot")),
            title: Some(String::from("Shell")),
            output: dp_id,
            mode: gwm_core::WindowMode::Floating(dp_rect),
            floating_rect: dp_rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        send_request(
            &mut req_stream,
            &IpcRequest::SwapOutputs,
            &mut event_loop,
            &mut loop_data,
        );
        assert_eq!(
            read_next_json::<IpcResponse>(&mut req_reader),
            IpcResponse::Ok
        );
        assert!(loop_data.mutations >= 1);
        assert_eq!(
            read_next_json::<IpcEvent>(&mut sub_reader),
            IpcEvent::OutputsSwapped
        );
        match read_next_json::<IpcEvent>(&mut sub_reader) {
            IpcEvent::WindowChanged { window } => {
                assert_eq!(window.id, win_id.to_raw());
                assert_eq!(window.output_connector, "HDMI-A-1");
            }
            other => panic!("expected WindowChanged after OutputsSwapped, got {other:?}"),
        }

        // 3. Drop subscriber -> next broadcast prunes it cleanly without blocking.
        drop(sub_reader);
        drop(sub_stream);
        loop_data.state.emit_ipc_event(&IpcEvent::ConfigReloaded);
        loop_data.state.emit_ipc_event(&IpcEvent::ConfigReloaded);
        assert_eq!(loop_data.state.ipc.subscriber_count(), 0);

        loop_data.state.shutdown();
        assert!(!sock_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    fn setup_phase_4a_ipc_fixture(
        label: &str,
    ) -> (
        PathBuf,
        Display<CompositorState>,
        EventLoop<'static, TestLoopData>,
        TestLoopData,
        gwm_core::WindowId,
        gwm_core::WindowId,
        String,
        String,
    ) {
        let dir = unique_temp_dir(label);
        let (state, display) = make_headless_state(&dir);
        let sock_path = state.ipc_socket_path.clone();

        let event_loop: EventLoop<'static, TestLoopData> = EventLoop::try_new().unwrap();
        register_ipc_sources(
            &event_loop.handle(),
            &sock_path,
            |data: &mut TestLoopData| &mut data.state,
            |data: &mut TestLoopData| {
                data.mutations += 1;
            },
        )
        .unwrap();

        let mut loop_data = TestLoopData {
            state,
            mutations: 0,
        };
        let (dp_id, dp_rec) = loop_data
            .state
            .core
            .topology
            .output_by_role(MonitorRole::Primary)
            .unwrap();
        let dp_connector = dp_rec.spec.connector.clone();
        let hdmi_connector = loop_data
            .state
            .core
            .topology
            .output_by_role(MonitorRole::Secondary)
            .unwrap()
            .1
            .spec
            .connector
            .clone();

        let rect = gwm_core::LogicalRect::new(50, 50, 640, 360);
        let win_a = loop_data.state.core.windows.insert(gwm_core::WindowRecord {
            app_id: Some(String::from("foot")),
            title: Some(String::from("Term A")),
            output: dp_id,
            mode: gwm_core::WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        let win_b = loop_data.state.core.windows.insert(gwm_core::WindowRecord {
            app_id: Some(String::from("code")),
            title: Some(String::from("Editor B")),
            output: dp_id,
            mode: gwm_core::WindowMode::Fullscreen { vrr_eligible: true },
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        (
            dir,
            display,
            event_loop,
            loop_data,
            win_a,
            win_b,
            dp_connector,
            hdmi_connector,
        )
    }

    fn send_ok(
        stream: &mut UnixStream,
        reader: &mut BufReader<UnixStream>,
        req: &IpcRequest,
        event_loop: &mut EventLoop<'static, TestLoopData>,
        data: &mut TestLoopData,
    ) {
        send_request(stream, req, event_loop, data);
        assert_eq!(read_next_json::<IpcResponse>(reader), IpcResponse::Ok);
    }

    fn subscribe_client(
        sock_path: &Path,
        event_loop: &mut EventLoop<'static, TestLoopData>,
        data: &mut TestLoopData,
    ) -> (UnixStream, BufReader<UnixStream>, gwm_core::StateSnapshot) {
        let (mut sub_stream, mut sub_reader) = connect_client(sock_path);
        send_request(&mut sub_stream, &IpcRequest::Subscribe, event_loop, data);
        let snapshot = match read_next_json::<IpcResponse>(&mut sub_reader) {
            IpcResponse::Subscribed { snapshot } => snapshot,
            other => panic!("expected Subscribed response, got {other:?}"),
        };
        (sub_stream, sub_reader, snapshot)
    }

    #[test]
    fn phase_4a_ipc_overlay_and_gaming_guarded_osd() {
        let (dir, _display, mut event_loop, mut loop_data, _, win_b, dp_connector, hdmi_connector) =
            setup_phase_4a_ipc_fixture("phase4a-osd");
        let sock_path = loop_data.state.ipc_socket_path.clone();

        let (_sub_stream, mut sub_reader, snapshot) =
            subscribe_client(&sock_path, &mut event_loop, &mut loop_data);
        assert!(snapshot.has_fullscreen_on_primary);
        assert_eq!(snapshot.focused_window, Some(win_b.to_raw()));

        let (mut req_stream, mut req_reader) = connect_client(&sock_path);

        // TriggerOsd while primary has fullscreen -> routes to secondary connector.
        send_ok(
            &mut req_stream,
            &mut req_reader,
            &IpcRequest::TriggerOsd {
                kind: gwm_core::OsdKind::Volume,
                value: Some(65),
                muted: Some(false),
                label: Some(String::from("Speakers")),
            },
            &mut event_loop,
            &mut loop_data,
        );
        assert_eq!(
            read_next_json::<IpcEvent>(&mut sub_reader),
            IpcEvent::OsdRequested {
                kind: gwm_core::OsdKind::Volume,
                value: Some(65),
                muted: Some(false),
                label: Some(String::from("Speakers")),
                target_output: hdmi_connector,
            }
        );

        // ToggleMaximizeWindow on win_b exits fullscreen -> subsequent OSD routes to primary.
        send_ok(
            &mut req_stream,
            &mut req_reader,
            &IpcRequest::ToggleMaximizeWindow {
                window_id: win_b.to_raw(),
            },
            &mut event_loop,
            &mut loop_data,
        );
        assert!(matches!(
            read_next_json::<IpcEvent>(&mut sub_reader),
            IpcEvent::WindowChanged { .. }
        ));

        send_ok(
            &mut req_stream,
            &mut req_reader,
            &IpcRequest::TriggerOsd {
                kind: gwm_core::OsdKind::Mute,
                value: None,
                muted: Some(true),
                label: None,
            },
            &mut event_loop,
            &mut loop_data,
        );
        assert_eq!(
            read_next_json::<IpcEvent>(&mut sub_reader),
            IpcEvent::OsdRequested {
                kind: gwm_core::OsdKind::Mute,
                value: None,
                muted: Some(true),
                label: None,
                target_output: dp_connector.clone(),
            }
        );

        // ToggleOverlay broadcasts OverlayRequested on expected monitor.
        send_ok(
            &mut req_stream,
            &mut req_reader,
            &IpcRequest::ToggleOverlay {
                overlay: gwm_core::OverlayKind::CommandPalette,
                mode: Some(String::from("actions")),
            },
            &mut event_loop,
            &mut loop_data,
        );
        assert_eq!(
            read_next_json::<IpcEvent>(&mut sub_reader),
            IpcEvent::OverlayRequested {
                overlay: gwm_core::OverlayKind::CommandPalette,
                mode: Some(String::from("actions")),
                target_output: dp_connector,
            }
        );

        loop_data.state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase_4a_ipc_targeted_window_ops() {
        let (
            dir,
            _display,
            mut event_loop,
            mut loop_data,
            win_a,
            _win_b,
            _dp_connector,
            hdmi_connector,
        ) = setup_phase_4a_ipc_fixture("phase4a-winops");
        let sock_path = loop_data.state.ipc_socket_path.clone();

        let (mut sub_stream, mut sub_reader) = connect_client(&sock_path);
        send_request(
            &mut sub_stream,
            &IpcRequest::Subscribe,
            &mut event_loop,
            &mut loop_data,
        );
        assert!(matches!(
            read_next_json::<IpcResponse>(&mut sub_reader),
            IpcResponse::Subscribed { .. }
        ));

        let (mut req_stream, mut req_reader) = connect_client(&sock_path);

        send_ok(
            &mut req_stream,
            &mut req_reader,
            &IpcRequest::MoveWindowToOutput {
                window_id: win_a.to_raw(),
                target: gwm_core::MonitorTarget::Secondary,
            },
            &mut event_loop,
            &mut loop_data,
        );
        match read_next_json::<IpcEvent>(&mut sub_reader) {
            IpcEvent::WindowChanged { window } => {
                assert_eq!(window.id, win_a.to_raw());
                assert_eq!(window.output_connector, hdmi_connector);
            }
            other => panic!("expected WindowChanged after MoveWindowToOutput, got {other:?}"),
        }

        send_ok(
            &mut req_stream,
            &mut req_reader,
            &IpcRequest::SnapWindow {
                window_id: win_a.to_raw(),
                preset: gwm_core::SnapPreset::DevSplitLeft,
            },
            &mut event_loop,
            &mut loop_data,
        );
        match read_next_json::<IpcEvent>(&mut sub_reader) {
            IpcEvent::WindowChanged { window } => {
                assert_eq!(window.id, win_a.to_raw());
                assert_eq!(
                    window.mode,
                    gwm_core::WindowMode::Snapped(gwm_core::SnapPreset::DevSplitLeft)
                );
            }
            other => panic!("expected WindowChanged after SnapWindow, got {other:?}"),
        }

        loop_data.state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase_4a_ipc_switcher_select_and_cancel_lifecycle() {
        let (dir, _display, mut event_loop, mut loop_data, win_a, win_b, _, _) =
            setup_phase_4a_ipc_fixture("phase4a-switcher");
        let sock_path = loop_data.state.ipc_socket_path.clone();

        let (mut sub_stream, mut sub_reader) = connect_client(&sock_path);
        send_request(
            &mut sub_stream,
            &IpcRequest::Subscribe,
            &mut event_loop,
            &mut loop_data,
        );
        assert!(matches!(
            read_next_json::<IpcResponse>(&mut sub_reader),
            IpcResponse::Subscribed { .. }
        ));

        let (mut req_stream, mut req_reader) = connect_client(&sock_path);

        // Switcher step -> broadcast active, then SwitcherSelect commits & focuses win_a.
        loop_data.state.switcher_step(false);
        dispatch_rounds(&mut event_loop, &mut loop_data);
        match read_next_json::<IpcEvent>(&mut sub_reader) {
            IpcEvent::SwitcherStateChanged {
                active,
                windows,
                selected_index,
                ..
            } => {
                assert!(active);
                assert_eq!(windows.len(), 2);
                assert_eq!(windows[0].id, win_b.to_raw());
                assert_eq!(windows[1].id, win_a.to_raw());
                assert_eq!(selected_index, 1);
            }
            other => panic!("expected SwitcherStateChanged active, got {other:?}"),
        }

        send_ok(
            &mut req_stream,
            &mut req_reader,
            &IpcRequest::SwitcherSelect {
                window_id: win_a.to_raw(),
            },
            &mut event_loop,
            &mut loop_data,
        );
        assert!(matches!(
            read_next_json::<IpcEvent>(&mut sub_reader),
            IpcEvent::SwitcherStateChanged { active: false, .. }
        ));
        assert_eq!(loop_data.state.core.windows.focused(), Some(win_a));
        assert!(!loop_data.state.core.switcher.is_active());

        // Switcher open then SwitcherCancel restores origin (win_a).
        loop_data.state.switcher_step(false);
        dispatch_rounds(&mut event_loop, &mut loop_data);
        assert!(matches!(
            read_next_json::<IpcEvent>(&mut sub_reader),
            IpcEvent::SwitcherStateChanged { active: true, .. }
        ));
        send_ok(
            &mut req_stream,
            &mut req_reader,
            &IpcRequest::SwitcherCancel,
            &mut event_loop,
            &mut loop_data,
        );
        assert!(matches!(
            read_next_json::<IpcEvent>(&mut sub_reader),
            IpcEvent::SwitcherStateChanged { active: false, .. }
        ));
        assert_eq!(loop_data.state.core.windows.focused(), Some(win_a));

        loop_data.state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase_4a_ipc_minimize_and_focus_restore() {
        let (dir, _display, mut event_loop, mut loop_data, win_a, win_b, _, _) =
            setup_phase_4a_ipc_fixture("phase4a-minimize");
        let sock_path = loop_data.state.ipc_socket_path.clone();

        let (_sub_stream, mut sub_reader, _snap) =
            subscribe_client(&sock_path, &mut event_loop, &mut loop_data);
        let (mut req_stream, mut req_reader) = connect_client(&sock_path);

        // Minimize win_b -> broadcasts WindowChanged(minimized=true) and shifts focus to win_a.
        send_ok(
            &mut req_stream,
            &mut req_reader,
            &IpcRequest::MinimizeWindow {
                window_id: win_b.to_raw(),
            },
            &mut event_loop,
            &mut loop_data,
        );
        match read_next_json::<IpcEvent>(&mut sub_reader) {
            IpcEvent::WindowChanged { window } => {
                assert_eq!(window.id, win_b.to_raw());
                assert!(window.minimized);
            }
            other => panic!("expected WindowChanged(minimized=true), got {other:?}"),
        }
        assert!(loop_data.state.is_window_minimized(win_b));
        assert_eq!(loop_data.state.core.windows.focused(), Some(win_a));

        // FocusWindow on minimized win_b restores minimized=false and focuses win_b.
        send_ok(
            &mut req_stream,
            &mut req_reader,
            &IpcRequest::FocusWindow {
                window_id: win_b.to_raw(),
            },
            &mut event_loop,
            &mut loop_data,
        );
        match read_next_json::<IpcEvent>(&mut sub_reader) {
            IpcEvent::WindowChanged { window } => {
                assert_eq!(window.id, win_b.to_raw());
                assert!(!window.minimized);
            }
            other => panic!("expected WindowChanged(minimized=false), got {other:?}"),
        }
        assert!(!loop_data.state.is_window_minimized(win_b));
        assert_eq!(loop_data.state.core.windows.focused(), Some(win_b));

        loop_data.state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase_4a_ipc_drag_snap_deduplication_and_commit() {
        let (dir, _display, mut event_loop, mut loop_data, _, _, dp_connector, _) =
            setup_phase_4a_ipc_fixture("phase4a-drag-snap");
        let sock_path = loop_data.state.ipc_socket_path.clone();
        let dp_id = loop_data
            .state
            .core
            .topology
            .output_by_role(MonitorRole::Primary)
            .unwrap()
            .0;

        let (_sub_stream, mut sub_reader, _snap) =
            subscribe_client(&sock_path, &mut event_loop, &mut loop_data);

        // Broadcasts ONLY on state transitions (second open-desktop motion emits nothing).
        loop_data
            .state
            .update_drag_snap(dp_id, gwm_core::LogicalPoint::new(640.0, 360.0));
        loop_data
            .state
            .update_drag_snap(dp_id, gwm_core::LogicalPoint::new(650.0, 370.0));
        loop_data
            .state
            .update_drag_snap(dp_id, gwm_core::LogicalPoint::new(5.0, 360.0));
        let drop_zone = loop_data.state.finish_drag_snap();
        assert_eq!(drop_zone, Some((dp_id, gwm_core::SnapDropZone::LeftHalf)));
        dispatch_rounds(&mut event_loop, &mut loop_data);

        assert!(matches!(
            read_next_json::<IpcEvent>(&mut sub_reader),
            IpcEvent::DragSnapChanged {
                active: true,
                pill_visible: false,
                hovered_zone: None,
                ..
            }
        ));
        match read_next_json::<IpcEvent>(&mut sub_reader) {
            IpcEvent::DragSnapChanged {
                active,
                target_output,
                hovered_zone,
                preview_rect,
                ..
            } => {
                assert!(active);
                assert_eq!(target_output, dp_connector);
                assert_eq!(hovered_zone, Some(gwm_core::SnapDropZone::LeftHalf));
                assert!(preview_rect.is_some());
            }
            other => panic!("expected DragSnapChanged(LeftHalf), got {other:?}"),
        }
        assert!(matches!(
            read_next_json::<IpcEvent>(&mut sub_reader),
            IpcEvent::DragSnapChanged {
                active: false,
                pill_visible: false,
                hovered_zone: None,
                preview_rect: None,
                ..
            }
        ));

        loop_data.state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase_4b_ipc_shader_state_and_output_telemetry_deduplication() {
        let (dir, _display, mut event_loop, mut loop_data, _, _, dp_connector, _) =
            setup_phase_4a_ipc_fixture("phase4b-shaders");
        let sock_path = loop_data.state.ipc_socket_path.clone();
        let dp_id = loop_data
            .state
            .core
            .topology
            .output_by_role(MonitorRole::Primary)
            .unwrap()
            .0;

        let (_sub_stream, mut sub_reader, snap) =
            subscribe_client(&sock_path, &mut event_loop, &mut loop_data);
        assert!(snap.shaders.srgb_clamp);
        assert!(!snap.shaders.oled_idle_dim);
        assert!(
            snap.outputs
                .iter()
                .all(|o| !o.direct_scanout_active && !o.vrr_active)
        );

        let (mut req_stream, mut req_reader) = connect_client(&sock_path);

        // 1. GetShaderState returns current defaults.
        send_request(
            &mut req_stream,
            &IpcRequest::GetShaderState,
            &mut event_loop,
            &mut loop_data,
        );
        match read_next_json::<IpcResponse>(&mut req_reader) {
            IpcResponse::ShaderState { shaders } => {
                assert!(shaders.srgb_clamp);
                assert!(!shaders.oled_idle_dim);
                assert!(!shaders.ips_sharpen);
            }
            other => panic!("expected ShaderState response, got {other:?}"),
        }

        // 2. SetShaderState toggles oled_idle_dim + ips_sharpen and broadcasts ShaderStateChanged.
        send_request(
            &mut req_stream,
            &IpcRequest::SetShaderState {
                patch: gwm_core::ShaderPatch {
                    oled_idle_dim: Some(true),
                    ips_sharpen: Some(true),
                    ..gwm_core::ShaderPatch::default()
                },
            },
            &mut event_loop,
            &mut loop_data,
        );
        match read_next_json::<IpcResponse>(&mut req_reader) {
            IpcResponse::ShaderState { shaders } => {
                assert!(shaders.srgb_clamp);
                assert!(shaders.oled_idle_dim);
                assert!(shaders.ips_sharpen);
            }
            other => panic!("expected updated ShaderState response, got {other:?}"),
        }
        match read_next_json::<IpcEvent>(&mut sub_reader) {
            IpcEvent::ShaderStateChanged { shaders } => {
                assert!(shaders.oled_idle_dim);
                assert!(shaders.ips_sharpen);
            }
            other => panic!("expected ShaderStateChanged event, got {other:?}"),
        }

        // 3. update_output_telemetry broadcasts ONLY on transitions (deduplicates unchanged calls).
        loop_data.state.update_output_telemetry(dp_id, false, false); // unchanged -> no event
        loop_data.state.update_output_telemetry(dp_id, true, true); // changed -> 1 event
        loop_data.state.update_output_telemetry(dp_id, true, true); // unchanged -> no event
        loop_data.state.update_output_telemetry(dp_id, false, false); // changed -> 2nd event
        dispatch_rounds(&mut event_loop, &mut loop_data);

        match read_next_json::<IpcEvent>(&mut sub_reader) {
            IpcEvent::OutputTelemetryChanged { output } => {
                assert_eq!(output.connector, dp_connector);
                assert!(output.direct_scanout_active);
                assert!(output.vrr_active);
            }
            other => panic!("expected first OutputTelemetryChanged, got {other:?}"),
        }
        match read_next_json::<IpcEvent>(&mut sub_reader) {
            IpcEvent::OutputTelemetryChanged { output } => {
                assert!(!output.direct_scanout_active);
                assert!(!output.vrr_active);
            }
            other => panic!("expected second OutputTelemetryChanged, got {other:?}"),
        }

        loop_data.state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vrr_ipc_get_and_set_mode_updates_fullscreen_eligibility_and_broadcasts() {
        let (dir, _display, mut event_loop, mut loop_data, _, _, _, _) =
            setup_phase_4a_ipc_fixture("vrr-ipc");
        let sock_path = loop_data.state.ipc_socket_path.clone();

        let dp_id = loop_data
            .state
            .core
            .topology
            .output_by_role(MonitorRole::Primary)
            .unwrap()
            .0;
        let rect = gwm_core::LogicalRect::new(0, 0, 1280, 720);
        // Add a fullscreen browser (non-game) and a fullscreen Steam game on DP-1.
        let browser_id = loop_data.state.core.windows.insert(gwm_core::WindowRecord {
            app_id: Some(String::from("google-chrome")),
            title: Some(String::from("YouTube")),
            output: dp_id,
            mode: gwm_core::WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        let game_id = loop_data.state.core.windows.insert(gwm_core::WindowRecord {
            app_id: Some(String::from("steam_app_730")),
            title: Some(String::from("Counter-Strike 2")),
            output: dp_id,
            mode: gwm_core::WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        loop_data.state.set_fullscreen(browser_id, true, None);
        loop_data.state.set_fullscreen(game_id, true, None);

        // In default `games` mode: Chrome is NOT VRR-eligible, CS2 IS VRR-eligible.
        assert_eq!(
            loop_data.state.core.windows.get(browser_id).unwrap().mode,
            gwm_core::WindowMode::Fullscreen {
                vrr_eligible: false
            }
        );
        assert_eq!(
            loop_data.state.core.windows.get(game_id).unwrap().mode,
            gwm_core::WindowMode::Fullscreen { vrr_eligible: true }
        );

        let (_sub_stream, mut sub_reader, snapshot) =
            subscribe_client(&sock_path, &mut event_loop, &mut loop_data);
        assert_eq!(snapshot.vrr_mode, gwm_core::VrrMode::Games);

        let (mut req_stream, mut req_reader) = connect_client(&sock_path);
        send_request(
            &mut req_stream,
            &IpcRequest::GetVrrState,
            &mut event_loop,
            &mut loop_data,
        );
        match read_next_json::<IpcResponse>(&mut req_reader) {
            IpcResponse::VrrState { vrr } => {
                assert_eq!(vrr.mode, gwm_core::VrrMode::Games);
                assert!(vrr.allow_app_ids.iter().any(|id| id == "ferrite"));
            }
            other => panic!("expected VrrState response, got {other:?}"),
        }

        // Switching to `off` disables VRR on CS2 and broadcasts VrrStateChanged.
        send_request(
            &mut req_stream,
            &IpcRequest::SetVrrMode {
                mode: gwm_core::VrrMode::Off,
            },
            &mut event_loop,
            &mut loop_data,
        );
        match read_next_json::<IpcResponse>(&mut req_reader) {
            IpcResponse::VrrState { vrr } => {
                assert_eq!(vrr.mode, gwm_core::VrrMode::Off);
            }
            other => panic!("expected updated VrrState response, got {other:?}"),
        }
        assert_eq!(
            loop_data.state.core.windows.get(game_id).unwrap().mode,
            gwm_core::WindowMode::Fullscreen {
                vrr_eligible: false
            }
        );

        let mut saw_vrr_event = false;
        for _ in 0..4 {
            let ev = read_next_json::<IpcEvent>(&mut sub_reader);
            if matches!(
                ev,
                IpcEvent::VrrStateChanged {
                    vrr: gwm_core::VrrState {
                        mode: gwm_core::VrrMode::Off,
                        ..
                    }
                }
            ) {
                saw_vrr_event = true;
                break;
            }
        }
        assert!(saw_vrr_event);

        loop_data.state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn urgency_transitions_and_manual_lock_ipc_work_end_to_end() {
        let (dir, _display, mut event_loop, mut loop_data, win_a, _win_b, _, _) =
            setup_phase_4a_ipc_fixture("session-security");
        let sock_path = loop_data.state.ipc_socket_path.clone();

        let (_sub_stream, mut sub_reader, snapshot) =
            subscribe_client(&sock_path, &mut event_loop, &mut loop_data);
        assert!(snapshot.windows.iter().all(|w| !w.urgent));

        // Marking a window urgent broadcasts WindowChanged with urgent == true.
        assert!(loop_data.state.set_window_urgent(win_a, true));
        assert!(!loop_data.state.set_window_urgent(win_a, true));
        let ev = read_next_json::<IpcEvent>(&mut sub_reader);
        match ev {
            IpcEvent::WindowChanged { window } => {
                assert_eq!(window.id, win_a.to_raw());
                assert!(window.urgent);
            }
            other => panic!("expected WindowChanged with urgent=true, got {other:?}"),
        }

        // Clearing urgency broadcasts WindowChanged with urgent == false.
        assert!(loop_data.state.set_window_urgent(win_a, false));
        let ev_clear = read_next_json::<IpcEvent>(&mut sub_reader);
        match ev_clear {
            IpcEvent::WindowChanged { window } => {
                assert_eq!(window.id, win_a.to_raw());
                assert!(!window.urgent);
            }
            other => panic!("expected WindowChanged with urgent=false, got {other:?}"),
        }

        // Manual LockScreen IPC request with empty lock command returns Ok cleanly without
        // spawning anything or panicking.
        loop_data.state.config.commands.lock.clear();
        let (mut req_stream, mut req_reader) = connect_client(&sock_path);
        send_request(
            &mut req_stream,
            &IpcRequest::LockScreen,
            &mut event_loop,
            &mut loop_data,
        );
        assert_eq!(
            read_next_json::<IpcResponse>(&mut req_reader),
            IpcResponse::Ok
        );

        loop_data.state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }
}
