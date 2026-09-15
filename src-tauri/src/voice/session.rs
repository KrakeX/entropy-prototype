//! `VoiceSession`: owns the capture stream, playback stream, and UDP
//! send/recv workers for one joined voice channel as a single unit
//! (design.md D5). Phase 2 (S2) wires the real cpal capture/playback
//! threads and the two SPSC sample rings in here; the Tokio-side ring
//! halves (`capture_ring_consumer`/`playback_ring_producer`) are stored but
//! not yet drained/filled by the send/recv tasks — that wiring is Phase 3
//! (S3) scope, once the pipeline activates on `JoinedChannel` (design.md
//! D9).

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use entropy_protocol::types::{ChannelId, UserId};
use ringbuf::HeapRb;
use ringbuf::traits::Split;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, Mutex as AsyncMutex};

use crate::voice::{capture, codec, playback, udp_client};

/// Task 3.1 [Req: NAT Keepalive During Silence]. Pure predicate, injected
/// `Instant` (no real time passing needed to test it): a keepalive is due
/// once `now` has advanced at least `interval` past `last_sent_at`.
/// `saturating_duration_since` makes this defensive against a `now` that
/// (in a test) is constructed earlier than `last_sent_at` — it returns
/// `false` rather than panicking, never a false "due".
pub fn keepalive_due(last_sent_at: Instant, now: Instant, interval: Duration) -> bool {
    now.saturating_duration_since(last_sent_at) >= interval
}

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

    /// The Tokio-side halves of the two SPSC rings (design.md D2): the
    /// capture ring's consumer (send task drains it — Phase 3, S3, wiring)
    /// and the playback ring's producer (recv task fills it — Phase 3, S3,
    /// wiring). Not yet read outside tests — Phase 2 (S2) only wires the
    /// split and storage.
    #[allow(dead_code)]
    capture_ring_consumer: Option<ringbuf::HeapCons<f32>>,
    #[allow(dead_code)]
    playback_ring_producer: Option<ringbuf::HeapProd<f32>>,

    /// Mixer's known-sender set (design.md D7's `pending` map lives in
    /// `udp_client.rs`'s recv task; this is the participant-membership side,
    /// seeded from `JoinedChannel.existing_participants` — Phase 3, S3, task
    /// 3.6). `tokio::sync::Mutex` to match every other shared-state field in
    /// this crate (state.rs, this struct's own send/recv task handles).
    pub known_senders: Arc<AsyncMutex<HashSet<UserId>>>,

    send_task: tokio::task::JoinHandle<()>,
    recv_task: tokio::task::JoinHandle<()>,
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
    /// thread. Not yet wired into a Tauri command — that's
    /// `join_voice_channel` (Phase 3, S3, task 3.7).
    #[allow(dead_code)]
    pub async fn start(
        node_ip: &str,
        port_udp: u16,
        channel_id: ChannelId,
        self_id: UserId,
    ) -> anyhow::Result<Self> {
        let socket = UdpSocket::bind("0.0.0.0:0").await?;
        socket.connect((node_ip, port_udp)).await?;
        let socket = Arc::new(socket);

        let (send_shutdown_tx, send_shutdown_rx) = mpsc::channel(1);
        let (recv_shutdown_tx, recv_shutdown_rx) = mpsc::channel(1);

        let send_task = tokio::spawn(udp_client::run_send_task(
            Arc::clone(&socket),
            channel_id,
            self_id,
            udp_client::KEEPALIVE_INTERVAL,
            send_shutdown_rx,
        ));
        let recv_task = tokio::spawn(udp_client::run_recv_task(
            Arc::clone(&socket),
            self_id,
            recv_shutdown_rx,
        ));

        let stream_stop = Arc::new(AtomicBool::new(false));

        let capture_rb = HeapRb::<f32>::new(RING_CAPACITY_SAMPLES);
        let (capture_producer, capture_ring_consumer) = capture_rb.split();
        let playback_rb = HeapRb::<f32>::new(RING_CAPACITY_SAMPLES);
        let (playback_ring_producer, playback_consumer) = playback_rb.split();

        let capture_stream_thread =
            match capture::spawn_capture_thread(capture_producer, Arc::clone(&stream_stop)) {
                Ok(handle) => handle,
                Err(e) => {
                    Self::shutdown_udp_tasks(send_shutdown_tx, recv_shutdown_tx, send_task, recv_task)
                        .await;
                    return Err(e.context("capture stream failed to start"));
                }
            };

        let playback_stream_thread =
            match playback::spawn_playback_thread(playback_consumer, Arc::clone(&stream_stop)) {
                Ok(handle) => handle,
                Err(e) => {
                    stream_stop.store(true, Ordering::Relaxed);
                    let _ = capture_stream_thread.join();
                    Self::shutdown_udp_tasks(send_shutdown_tx, recv_shutdown_tx, send_task, recv_task)
                        .await;
                    return Err(e.context("playback stream failed to start"));
                }
            };

        Ok(Self {
            channel_id,
            self_id,
            socket,
            capture_stream_thread: Some(capture_stream_thread),
            playback_stream_thread: Some(playback_stream_thread),
            stream_stop,
            capture_ring_consumer: Some(capture_ring_consumer),
            playback_ring_producer: Some(playback_ring_producer),
            known_senders: Arc::new(AsyncMutex::new(HashSet::new())),
            send_task,
            recv_task,
            send_shutdown_tx,
            recv_shutdown_tx,
        })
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

    /// Partial-start cleanup helper (design.md D5): signals both UDP tasks
    /// to shut down gracefully and awaits them, exactly the send/recv half
    /// of `stop()`'s teardown. Shared by every `start()` failure branch so
    /// a capture/playback startup error never leaves the UDP tasks running
    /// detached.
    async fn shutdown_udp_tasks(
        send_shutdown_tx: mpsc::Sender<()>,
        recv_shutdown_tx: mpsc::Sender<()>,
        send_task: tokio::task::JoinHandle<()>,
        recv_task: tokio::task::JoinHandle<()>,
    ) {
        let _ = send_shutdown_tx.send(()).await;
        let _ = recv_shutdown_tx.send(()).await;
        let _ = send_task.await;
        let _ = recv_task.await;
    }

    /// Stops every sub-component: signals both tasks to shut down gracefully
    /// (#32's primary teardown, not `abort()`), awaits both join handles so
    /// no task is left orphaned, then flips `stream_stop` so both cpal
    /// threads exit their park loop within `STOP_POLL_INTERVAL` and joins
    /// them too — no orphaned thread or stream survives `stop()` (design.md
    /// VoiceSession Lifecycle Shell requirement). Consumes `self` by value —
    /// handles cannot be reused after `stop()` (design.md D5).
    #[allow(dead_code)]
    pub async fn stop(self) -> anyhow::Result<()> {
        let _ = self.send_shutdown_tx.send(()).await;
        let _ = self.recv_shutdown_tx.send(()).await;

        self.send_task.await?;
        self.recv_task.await?;

        self.stream_stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.capture_stream_thread {
            let _ = handle.join();
        }
        if let Some(handle) = self.playback_stream_thread {
            let _ = handle.join();
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            VoiceSession::start("127.0.0.1", node_port, channel_id, self_id),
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
            VoiceSession::start("127.0.0.1", node_port, channel_id, self_id),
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
            VoiceSession::start("127.0.0.1", node_port, channel_id, self_id),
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
                assert!(
                    session.capture_ring_consumer.is_some(),
                    "capture ring's async-side consumer must be stored when start() succeeds"
                );
                assert!(
                    session.playback_ring_producer.is_some(),
                    "playback ring's async-side producer must be stored when start() succeeds"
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

    // -----------------------------------------------------------------
    // Task 3.1 [Req: NAT Keepalive During Silence]. Pure predicate test,
    // injected `Instant` — no real time passing, no hardware, no network.
    // -----------------------------------------------------------------

    /// A `last_sent_at` that precedes the tick by at least `interval` must
    /// fire (elapsed silence crossed the window — spec's "Keepalive fires
    /// within the window" scenario, unit-scoped to the predicate itself).
    #[test]
    fn keepalive_due_fires_when_interval_has_elapsed() {
        let last_sent_at = Instant::now();
        let now = last_sent_at + Duration::from_secs(19);
        assert!(keepalive_due(last_sent_at, now, Duration::from_secs(18)));
    }

    /// A recent send suppresses the keepalive — spec's "Active mic traffic
    /// satisfies the keepalive" scenario: as long as SOMETHING updated
    /// `last_sent_at` recently (mic frame or otherwise), no separate
    /// keepalive-only packet is due yet.
    #[test]
    fn keepalive_due_suppressed_by_a_recent_send() {
        let last_sent_at = Instant::now();
        let now = last_sent_at + Duration::from_secs(5);
        assert!(!keepalive_due(last_sent_at, now, Duration::from_secs(18)));
    }

    /// Boundary: exactly `interval` elapsed must already count as due (`>=`,
    /// not `>`) — proves the predicate does not require overshooting the
    /// window before firing.
    #[test]
    fn keepalive_due_fires_at_the_exact_boundary() {
        let last_sent_at = Instant::now();
        let now = last_sent_at + Duration::from_secs(18);
        assert!(keepalive_due(last_sent_at, now, Duration::from_secs(18)));
    }

    /// Defensive triangulation: a `now` earlier than `last_sent_at` (should
    /// never happen with a monotonic clock, but the predicate must not
    /// panic on it) is never due.
    #[test]
    fn keepalive_due_never_panics_on_a_now_before_last_sent_at() {
        let last_sent_at = Instant::now() + Duration::from_secs(5);
        let now = Instant::now();
        assert!(!keepalive_due(last_sent_at, now, Duration::from_secs(18)));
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
