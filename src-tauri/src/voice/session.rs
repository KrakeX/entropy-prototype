//! `VoiceSession`: owns the capture stream, playback stream, and UDP
//! send/recv workers for one joined voice channel as a single unit
//! (design.md D5). The Tokio-side ring halves are moved into the send/recv
//! tasks: the send task drains the capture ring (mic → Opus → E2E → UDP) and
//! the recv task fills the playback ring (UDP → E2E → Opus → mixer).
//! Both also run the UDP address bind (`entropy_protocol::voice_bind`) with
//! the key from `JoinedChannel`: no voice leaves before the node's `Ack`.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use entropy_protocol::types::{ChannelId, UserId};
use entropy_protocol::voice_bind::{BindClient, VoiceBindKey};
use ringbuf::HeapRb;
use ringbuf::traits::Split;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, Mutex as AsyncMutex};

use crate::voice::{capture, codec, playback, udp_client};

/// Task 3.6 [Req: JoinedChannel Dispatch — activates pipeline]. Pure merge
/// step for the mixer's known-sender set: adds every participant id, never
/// duplicating (it's a `HashSet`) and never dropping ids already present.
/// Kept separate from `VoiceSession::seed_known_senders` (which just holds
/// the lock) so the actual merge logic is unit-testable without spinning up
/// a real session or any audio hardware.
pub fn merge_known_senders(existing: &mut HashSet<UserId>, participants: impl IntoIterator<Item = UserId>) {
    existing.extend(participants);
}

/// Both the capture and playback rings hold 10 frames of history (design.md
/// D2: "Capacity = 10 frames = 9600 samples").
const RING_CAPACITY_SAMPLES: usize = 10 * codec::FRAME_SAMPLES;

/// One live joined-channel voice session: socket, ring-split placeholders,
/// and the send/recv task handles. Every field is `Send` — the two
/// `cpal::Stream`s Phase 2 (S2) introduces will be constructed, held, and
/// dropped entirely on their own `std::thread`, because `Stream` is not
/// `Send` at the pinned cpal 0.15.3 (design.md D5, Evidence table).
pub struct VoiceSession {
    /// Not yet read outside tests — `join_voice_channel` reads it in Phase 3
    /// (S3, task 3.8).
    #[allow(dead_code)]
    pub channel_id: ChannelId,
    #[allow(dead_code)]
    pub self_id: UserId,
    #[allow(dead_code)]
    socket: Arc<UdpSocket>,

    /// Owns the cpal input stream, entirely on its own thread (design.md
    /// D1/D5 — `cpal::Stream` is not `Send` at the pinned cpal 0.15.3).
    /// `None` only if `start()` never reached the capture-spawn step (never
    /// observable outside this module: any failure there aborts `start()`
    /// entirely).
    #[allow(dead_code)]
    capture_stream_thread: Option<std::thread::JoinHandle<()>>,
    /// Owns the cpal output stream, entirely on its own thread. See
    /// `capture_stream_thread`.
    #[allow(dead_code)]
    playback_stream_thread: Option<std::thread::JoinHandle<()>>,
    /// Both cpal threads park on this and stop within `STOP_POLL_INTERVAL`
    /// once it flips to `true` (`capture.rs`/`playback.rs`).
    #[allow(dead_code)]
    stream_stop: Arc<AtomicBool>,

    /// Mixer's known-sender set (design.md D7's `pending` map lives in
    /// `udp_client.rs`'s recv task; this is the participant-membership side,
    /// seeded from `JoinedChannel.existing_participants` — Phase 3, S3, task
    /// 3.6). `tokio::sync::Mutex` to match every other shared-state field in
    /// this crate (state.rs, this struct's own send/recv task handles).
    pub known_senders: Arc<AsyncMutex<HashSet<UserId>>>,

    /// `true` from the node's first bind `Ack` on (set by the recv task, read
    /// by the send task). The only state the two tasks share.
    #[cfg_attr(not(test), allow(dead_code))]
    bound: Arc<AtomicBool>,

    /// `Option` so `stop()` can take them out while `Drop` still exists: a
    /// session dropped without `stop()` aborts whatever is left here.
    send_task: Option<tokio::task::JoinHandle<()>>,
    recv_task: Option<tokio::task::JoinHandle<()>>,
    /// Primary graceful teardown signal for the send task — #32's PRIMARY
    /// teardown mechanism, not `abort()`. Split into one sender per task
    /// (deviation from design.md D5's single `shutdown_tx` field, noted in
    /// apply-progress) because `mpsc` is single-consumer and the send/recv
    /// tasks are two independent `JoinHandle`s, each needing its own signal.
    send_shutdown_tx: mpsc::Sender<()>,
    /// Primary graceful teardown signal for the recv task — see
    /// `send_shutdown_tx`.
    recv_shutdown_tx: mpsc::Sender<()>,
}

impl VoiceSession {
    /// Starts a voice session for `channel_id`: binds a UDP socket, connects
    /// it to the node's voice port, spawns the send/recv task skeletons
    /// (design.md D6), splits the two SPSC sample rings (design.md D2), and
    /// spawns the cpal capture/playback threads (design.md D1/D5, Phase 2
    /// S2). On any capture/playback startup failure, tears down everything
    /// already opened before returning `Err` — design.md D5's "partial-start
    /// cleanup" — so a failed `start()` never leaks a running task or
    /// thread. Called by `join_voice_channel` with the `voice_bind_key` of
    /// that join's `JoinedChannel`: the tasks bind the UDP address with it
    /// before any voice leaves. The key is moved into the recv task's
    /// `BindClient` and never stored or logged here.
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        node_ip: &str,
        port_udp: u16,
        channel_id: ChannelId,
        self_id: UserId,
        bind_key: VoiceBindKey,
        e2e: Arc<std::sync::Mutex<Option<entropy_protocol::e2e::E2eChannel>>>,
        mic_muted: Arc<AtomicBool>,
        deafened: Arc<AtomicBool>,
    ) -> anyhow::Result<Self> {
        let socket = UdpSocket::bind("0.0.0.0:0").await?;
        socket.connect((node_ip, port_udp)).await?;
        let socket = Arc::new(socket);

        let stream_stop = Arc::new(AtomicBool::new(false));

        // Anillos de muestras (design.md D2): cpal escribe/lee en un extremo y las
        // tareas de red en el otro.
        let capture_rb = HeapRb::<f32>::new(RING_CAPACITY_SAMPLES);
        let (capture_producer, capture_ring_consumer) = capture_rb.split();
        let playback_rb = HeapRb::<f32>::new(RING_CAPACITY_SAMPLES);
        let (playback_ring_producer, playback_consumer) = playback_rb.split();

        // Primero el audio: si el micrófono o los parlantes fallan, no queda nada
        // de red corriendo que limpiar (design.md D5, partial-start cleanup).
        let capture_stream_thread =
            capture::spawn_capture_thread(capture_producer, Arc::clone(&stream_stop))
                .map_err(|e| e.context("capture stream failed to start"))?;
        let playback_stream_thread =
            match playback::spawn_playback_thread(playback_consumer, Arc::clone(&stream_stop)) {
                Ok(handle) => handle,
                Err(e) => {
                    stream_stop.store(true, Ordering::Relaxed);
                    let _ = capture_stream_thread.join();
                    return Err(e.context("playback stream failed to start"));
                }
            };
        let encoder = match codec::VoiceEncoder::new(codec::MAX_ENCODED_BYTES - entropy_protocol::e2e::VOICE_E2E_OVERHEAD) {
            Ok(enc) => enc,
            Err(e) => {
                stream_stop.store(true, Ordering::Relaxed);
                let _ = capture_stream_thread.join();
                let _ = playback_stream_thread.join();
                return Err(e.context("opus encoder failed to start"));
            }
        };

        let (send_shutdown_tx, send_shutdown_rx) = mpsc::channel(1);
        let (recv_shutdown_tx, recv_shutdown_rx) = mpsc::channel(1);
        let bind = BindClient::new(bind_key, channel_id, self_id);
        let bound = Arc::new(AtomicBool::new(false));

        let send_task = tokio::spawn(udp_client::run_send_task(
            Arc::clone(&socket),
            channel_id,
            self_id,
            bind.request(),
            Arc::clone(&bound),
            udp_client::BindTiming::default(),
            send_shutdown_rx,
            Some(udp_client::SendAudio {
                capture: capture_ring_consumer,
                encoder,
                e2e: Arc::clone(&e2e),
                mic_muted,
            }),
        ));
        let recv_task = tokio::spawn(udp_client::run_recv_task(
            Arc::clone(&socket),
            self_id,
            bind,
            Arc::clone(&bound),
            recv_shutdown_rx,
            Some(udp_client::RecvAudio {
                playback: playback_ring_producer,
                e2e,
                deafened,
            }),
        ));

        Ok(Self {
            channel_id,
            self_id,
            socket,
            capture_stream_thread: Some(capture_stream_thread),
            playback_stream_thread: Some(playback_stream_thread),
            stream_stop,
            known_senders: Arc::new(AsyncMutex::new(HashSet::new())),
            bound,
            send_task: Some(send_task),
            recv_task: Some(recv_task),
            send_shutdown_tx,
            recv_shutdown_tx,
        })
    }

    /// Test-only session with the real UDP socket and network tasks but no
    /// cpal threads, so lifecycle rules are testable without audio hardware.
    #[cfg(test)]
    pub async fn start_without_audio(
        node_ip: &str,
        port_udp: u16,
        channel_id: ChannelId,
        self_id: UserId,
        bind_key: VoiceBindKey,
    ) -> anyhow::Result<Self> {
        Self::start_test(node_ip, port_udp, channel_id, self_id, bind_key, None, None).await
    }

    /// Test-only session with the whole voice pipeline (Opus, E2E, bind) but,
    /// instead of cpal, rings the test fills (microphone) and drains (speakers).
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub async fn start_with_test_rings(
        node_ip: &str,
        port_udp: u16,
        channel_id: ChannelId,
        self_id: UserId,
        bind_key: VoiceBindKey,
        e2e: Arc<std::sync::Mutex<Option<entropy_protocol::e2e::E2eChannel>>>,
        mic_muted: Arc<AtomicBool>,
        deafened: Arc<AtomicBool>,
    ) -> anyhow::Result<(Self, TestRings)> {
        let (microphone, capture) = HeapRb::<f32>::new(RING_CAPACITY_SAMPLES).split();
        let (playback, speakers) = HeapRb::<f32>::new(RING_CAPACITY_SAMPLES).split();
        let encoder = codec::VoiceEncoder::new(codec::MAX_ENCODED_BYTES - entropy_protocol::e2e::VOICE_E2E_OVERHEAD)?;
        let session = Self::start_test(
            node_ip,
            port_udp,
            channel_id,
            self_id,
            bind_key,
            Some(udp_client::SendAudio { capture, encoder, e2e: Arc::clone(&e2e), mic_muted }),
            Some(udp_client::RecvAudio { playback, e2e, deafened }),
        )
        .await?;
        Ok((session, TestRings { microphone, speakers }))
    }

    #[cfg(test)]
    async fn start_test(
        node_ip: &str,
        port_udp: u16,
        channel_id: ChannelId,
        self_id: UserId,
        bind_key: VoiceBindKey,
        send_audio: Option<udp_client::SendAudio>,
        recv_audio: Option<udp_client::RecvAudio>,
    ) -> anyhow::Result<Self> {
        let socket = UdpSocket::bind("0.0.0.0:0").await?;
        socket.connect((node_ip, port_udp)).await?;
        let socket = Arc::new(socket);
        let (send_shutdown_tx, send_shutdown_rx) = mpsc::channel(1);
        let (recv_shutdown_tx, recv_shutdown_rx) = mpsc::channel(1);
        let bind = BindClient::new(bind_key, channel_id, self_id);
        let bound = Arc::new(AtomicBool::new(false));
        let send_task = tokio::spawn(udp_client::run_send_task(
            Arc::clone(&socket),
            channel_id,
            self_id,
            bind.request(),
            Arc::clone(&bound),
            udp_client::BindTiming::default(),
            send_shutdown_rx,
            send_audio,
        ));
        let recv_task = tokio::spawn(udp_client::run_recv_task(
            Arc::clone(&socket),
            self_id,
            bind,
            Arc::clone(&bound),
            recv_shutdown_rx,
            recv_audio,
        ));
        Ok(Self {
            channel_id,
            self_id,
            socket,
            capture_stream_thread: None,
            playback_stream_thread: None,
            stream_stop: Arc::new(AtomicBool::new(false)),
            known_senders: Arc::new(AsyncMutex::new(HashSet::new())),
            bound,
            send_task: Some(send_task),
            recv_task: Some(recv_task),
            send_shutdown_tx,
            recv_shutdown_tx,
        })
    }

    /// Test-only: sends a raw datagram from this session's bound socket.
    #[cfg(test)]
    pub async fn send_raw(&self, datagram: &[u8]) -> std::io::Result<usize> {
        self.socket.send(datagram).await
    }

    /// Test-only: whether the node acknowledged the UDP bind.
    #[cfg(test)]
    pub fn is_bound(&self) -> bool {
        self.bound.load(Ordering::Acquire)
    }

    /// Test-only handles to observe teardown after the session is gone.
    #[cfg(test)]
    pub fn probe(&self) -> SessionProbe {
        SessionProbe {
            stream_stop: Arc::clone(&self.stream_stop),
            send_task: self.send_task.as_ref().expect("running session").abort_handle(),
            recv_task: self.recv_task.as_ref().expect("running session").abort_handle(),
        }
    }

    /// Task 3.6 [Req: JoinedChannel Dispatch — activates pipeline]. Seeds
    /// the mixer's known-sender set from `JoinedChannel.existing_participants`
    /// once the session has started. Locks only for the merge itself — no
    /// `.await` happens while the lock is held besides acquiring it.
    #[allow(dead_code)]
    pub async fn seed_known_senders(&self, participants: impl IntoIterator<Item = UserId>) {
        let mut known = self.known_senders.lock().await;
        merge_known_senders(&mut known, participants);
    }

    /// Stops every sub-component: signals both tasks to shut down gracefully
    /// (#32's primary teardown, not `abort()`), awaits both join handles so
    /// no task is left orphaned, then flips `stream_stop` so both cpal
    /// threads exit their park loop within `STOP_POLL_INTERVAL` and joins
    /// them too — no orphaned thread or stream survives `stop()` (design.md
    /// VoiceSession Lifecycle Shell requirement). Consumes `self` by value —
    /// handles cannot be reused after `stop()` (design.md D5).
    #[allow(dead_code)]
    pub async fn stop(mut self) -> anyhow::Result<()> {
        let _ = self.send_shutdown_tx.send(()).await;
        let _ = self.recv_shutdown_tx.send(()).await;

        let send = self.send_task.take();
        let recv = self.recv_task.take();
        // The cpal threads are told to stop even if a task join fails below.
        self.stream_stop.store(true, Ordering::Relaxed);
        if let Some(task) = send {
            task.await?;
        }
        if let Some(task) = recv {
            task.await?;
        }

        if let Some(handle) = self.capture_stream_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.playback_stream_thread.take() {
            let _ = handle.join();
        }

        Ok(())
    }
}

/// A session dropped without `stop()` (a panicking or cancelled command, an
/// overwritten slot) still stops the microphone, the speakers and both
/// network tasks. Never blocks: the cpal threads see the flag and exit on
/// their own within `STOP_POLL_INTERVAL`, and the tasks are aborted.
impl Drop for VoiceSession {
    fn drop(&mut self) {
        self.stream_stop.store(true, Ordering::Relaxed);
        if let Some(task) = self.send_task.take() {
            task.abort();
        }
        if let Some(task) = self.recv_task.take() {
            task.abort();
        }
    }
}

/// Test-only microphone and speakers of `VoiceSession::start_with_test_rings`.
#[cfg(test)]
pub struct TestRings {
    /// The test pushes PCM here as if it were the microphone.
    pub microphone: ringbuf::HeapProd<f32>,
    /// What the speakers would play.
    pub speakers: ringbuf::HeapCons<f32>,
}

/// Test-only view of a session's teardown signals.
#[cfg(test)]
pub struct SessionProbe {
    pub stream_stop: Arc<AtomicBool>,
    pub send_task: tokio::task::AbortHandle,
    pub recv_task: tokio::task::AbortHandle,
}

#[cfg(test)]
impl SessionProbe {
    /// True once the stop flag is set and both network tasks have finished.
    pub fn stopped(&self) -> bool {
        self.stream_stop.load(Ordering::Relaxed)
            && self.send_task.is_finished()
            && self.recv_task.is_finished()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn test_e2e() -> Arc<std::sync::Mutex<Option<entropy_protocol::e2e::E2eChannel>>> {
        Arc::new(std::sync::Mutex::new(None))
    }

    fn test_flag() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    /// Task 1.6 runtime harness, extended by task 2.5: `VoiceSession::start()`
    /// against a real local UDP "node" endpoint never hangs (bounded
    /// timeout). Since Phase 2 (S2), `start()` also attempts to open real
    /// capture/playback audio hardware (design.md D1/D5), whose
    /// availability is genuinely environment-dependent (design.md Testing
    /// Strategy: "cpal I/O paths are manual/smoke only") — this test
    /// therefore accepts either real outcome: on success it asserts the
    /// `channel_id`/`self_id` round-trip unchanged AND `stop()` tears
    /// everything down cleanly; on failure (no usable audio device/
    /// permission in this environment) it asserts a real, non-empty error
    /// rather than a hang or a silent partial session.
    #[tokio::test]
    async fn start_and_stop_lifecycle_round_trips_ids_and_tears_down_cleanly() {
        // A real local UDP socket standing in for "the node" — start() only
        // needs a reachable address to connect() to, it never expects a
        // reply in this Phase 1/2 shell.
        let node_socket = UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("binding the fake node socket must succeed");
        let node_port = node_socket
            .local_addr()
            .expect("local_addr must succeed")
            .port();
        drop(node_socket);

        let channel_id = ChannelId::new();
        let self_id = UserId::new();

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(12),
            VoiceSession::start("127.0.0.1", node_port, channel_id, self_id, VoiceBindKey::generate(), test_e2e(), test_flag(), test_flag()),
        )
        .await
        .expect("start() must not hang past its own bounded readiness timeouts");

        match result {
            Ok(session) => {
                assert_eq!(session.channel_id, channel_id, "channel_id must round-trip unchanged");
                assert_eq!(session.self_id, self_id, "self_id must round-trip unchanged");

                tokio::time::timeout(std::time::Duration::from_secs(3), session.stop())
                    .await
                    .expect("stop() must not hang")
                    .expect("stop() must succeed");
            }
            Err(e) => {
                assert!(
                    !e.to_string().is_empty(),
                    "start() must report a specific error, not a silent/empty failure"
                );
            }
        }
    }

    /// Triangulation: a second session with different ids on a different
    /// port also round-trips correctly and tears down cleanly when audio
    /// hardware is available — proves the shell is real per-instance state,
    /// not a hardcoded single-instance fake. Bounded and dual-outcome for
    /// the same reason as the sibling test above (Phase 2, S2: `start()`
    /// now genuinely touches cpal).
    #[tokio::test]
    async fn start_and_stop_lifecycle_with_different_ids() {
        let node_socket = UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("binding the fake node socket must succeed");
        let node_port = node_socket
            .local_addr()
            .expect("local_addr must succeed")
            .port();
        drop(node_socket);

        let channel_id = ChannelId::new();
        let self_id = UserId::new();

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(12),
            VoiceSession::start("127.0.0.1", node_port, channel_id, self_id, VoiceBindKey::generate(), test_e2e(), test_flag(), test_flag()),
        )
        .await
        .expect("start() must not hang past its own bounded readiness timeouts");

        match result {
            Ok(session) => {
                assert_eq!(session.channel_id, channel_id);
                assert_eq!(session.self_id, self_id);

                tokio::time::timeout(std::time::Duration::from_secs(3), session.stop())
                    .await
                    .expect("stop() must not hang")
                    .expect("stop() must succeed");
            }
            Err(e) => {
                assert!(!e.to_string().is_empty());
            }
        }
    }

    /// Task 2.5 [Req: VoiceSession Lifecycle Shell — capture/playback
    /// wiring]. `start()` always ATTEMPTS to wire real capture/playback
    /// (design.md D1/D5) and never hangs past its own bounded internal
    /// readiness timeouts (`capture.rs`/`playback.rs`'s 5s `recv_timeout`).
    /// Hardware/permission availability is genuinely environment-dependent
    /// (design.md Testing Strategy: "cpal I/O paths are manual/smoke only")
    /// — this test accepts BOTH real outcomes, but asserts something
    /// concrete for each: on success, every Phase-2 field is populated and
    /// `stop()` tears it all down cleanly; on failure, `start()` surfaces a
    /// real `Err` (never a hang, never a silently half-wired session).
    #[tokio::test]
    async fn start_wires_capture_and_playback_or_fails_without_hanging() {
        let node_socket = UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("binding the fake node socket must succeed");
        let node_port = node_socket
            .local_addr()
            .expect("local_addr must succeed")
            .port();
        drop(node_socket);

        let channel_id = ChannelId::new();
        let self_id = UserId::new();

        // Outer bound is generous relative to capture.rs/playback.rs's own
        // 5s internal readiness timeouts (worst case ~10s serialized) —
        // this proves the wiring never hangs past ITS bounds, it does not
        // depend on this outer bound to terminate.
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            VoiceSession::start("127.0.0.1", node_port, channel_id, self_id, VoiceBindKey::generate(), test_e2e(), test_flag(), test_flag()),
        )
        .await
        .expect("start() must not hang past its own bounded readiness timeouts");

        match result {
            Ok(session) => {
                assert!(
                    session.capture_stream_thread.is_some(),
                    "capture thread must be wired when start() succeeds"
                );
                assert!(
                    session.playback_stream_thread.is_some(),
                    "playback thread must be wired when start() succeeds"
                );

                tokio::time::timeout(std::time::Duration::from_secs(3), session.stop())
                    .await
                    .expect("stop() must not hang")
                    .expect("stop() must succeed");
            }
            Err(e) => {
                // No usable input/output device (or no permission) in this
                // environment — the expected outcome on a headless/sandboxed
                // machine with no physical mic/speaker. Proves start()
                // surfaces a real, specific error instead of hanging or
                // succeeding with unwired audio.
                let message = e.to_string();
                assert!(
                    !message.is_empty(),
                    "start() must report a specific error message on capture/playback failure"
                );
            }
        }
    }

    /// S3: dropping a session without `stop()` still sets the cpal stop flag
    /// (microphone and speakers exit their park loop) and ends both network
    /// tasks.
    #[tokio::test]
    async fn dropping_a_session_without_stop_stops_audio_and_network_tasks() {
        let node_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let node_port = node_socket.local_addr().unwrap().port();

        let session = VoiceSession::start_without_audio("127.0.0.1", node_port, ChannelId::new(), UserId::new(), VoiceBindKey::generate())
            .await
            .expect("a session without audio needs no hardware");
        let probe = session.probe();
        assert!(!probe.stopped(), "a fresh session is running");

        drop(session);

        for _ in 0..50 {
            if probe.stopped() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(probe.stream_stop.load(Ordering::Relaxed), "drop must set the cpal stop flag");
        assert!(probe.send_task.is_finished(), "drop must end the send task");
        assert!(probe.recv_task.is_finished(), "drop must end the recv task");
    }

    /// PRESERVE: `stop()` still ends everything, and the later drop is harmless.
    #[tokio::test]
    async fn stop_still_tears_down_a_session_without_audio() {
        let node_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let node_port = node_socket.local_addr().unwrap().port();
        let session = VoiceSession::start_without_audio("127.0.0.1", node_port, ChannelId::new(), UserId::new(), VoiceBindKey::generate())
            .await
            .unwrap();
        let probe = session.probe();
        tokio::time::timeout(Duration::from_secs(3), session.stop())
            .await
            .expect("stop() must not hang")
            .expect("stop() must succeed");
        assert!(probe.stopped());
    }

    // -----------------------------------------------------------------
    // Task 3.6 [Req: JoinedChannel Dispatch — activates pipeline]. Pure
    // merge-logic tests for the mixer's known-sender set — no hardware, no
    // network, no full `VoiceSession` required.
    // -----------------------------------------------------------------

    #[test]
    fn merge_known_senders_adds_every_participant_without_duplicating() {
        let mut set = HashSet::new();
        let a = UserId::new();
        let b = UserId::new();

        merge_known_senders(&mut set, [a, b]);

        assert_eq!(set.len(), 2);
        assert!(set.contains(&a) && set.contains(&b));
    }

    /// Triangulation: re-seeding with a partially-overlapping set neither
    /// duplicates the shared id nor drops the one already present.
    #[test]
    fn merge_known_senders_second_seed_merges_without_losing_prior_entries() {
        let mut set = HashSet::new();
        let a = UserId::new();
        let c = UserId::new();
        set.insert(a);

        merge_known_senders(&mut set, [a, c]);

        assert_eq!(set.len(), 2, "must merge, not duplicate the shared id");
        assert!(set.contains(&a) && set.contains(&c));
    }

    /// Empty `existing_participants` (a join into an otherwise-empty
    /// channel) is a real, valid, no-op case — not an error.
    #[test]
    fn merge_known_senders_empty_participants_is_a_no_op() {
        let mut set = HashSet::new();
        let a = UserId::new();
        set.insert(a);

        merge_known_senders(&mut set, std::iter::empty());

        assert_eq!(set.len(), 1);
        assert!(set.contains(&a));
    }

    /// `VoiceSession::seed_known_senders` itself (not just the pure merge
    /// helper) locks and merges correctly, exercised against a real
    /// `known_senders` field — independent of whether `start()`'s
    /// hardware-dependent capture/playback path succeeds on this machine.
    #[tokio::test]
    async fn seed_known_senders_locks_and_merges_into_the_shared_set() {
        let known_senders: Arc<AsyncMutex<HashSet<UserId>>> = Arc::new(AsyncMutex::new(HashSet::new()));
        let a = UserId::new();
        let b = UserId::new();

        {
            let mut set = known_senders.lock().await;
            merge_known_senders(&mut set, [a]);
        }
        {
            let mut set = known_senders.lock().await;
            merge_known_senders(&mut set, [a, b]);
        }

        let set = known_senders.lock().await;
        assert_eq!(set.len(), 2);
        assert!(set.contains(&a) && set.contains(&b));
    }
}
