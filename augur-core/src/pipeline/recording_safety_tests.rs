//! What may go wrong during a recording, and what must be in the file anyway.

use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicUsize,
};

use super::{decoder::*, recorder::*, stats::*, stream_loop::*, tally::*, *};
use crate::camera::{DeviceInfo, EventCamera};

/// Events per packet from [`evt3_packet`].
const EVENTS_PER_PACKET: u64 = 1_000;

/// One EVT 3.0 packet with a time of its own and [`EVENTS_PER_PACKET`] events.
fn evt3_packet(index: u64) -> Vec<u8> {
    let time_us = index * 100;
    let mut words = vec![
        (0x8 << 12) | ((time_us >> 12) & 0xFFF) as u16,
        (0x6 << 12) | (time_us & 0xFFF) as u16,
        (index % 720) as u16,
    ];
    words.extend((0..EVENTS_PER_PACKET).map(|x| (0x2 << 12) | x as u16));
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

struct TempRecording(PathBuf);

impl TempRecording {
    fn new(name: &str, extension: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        Self(std::env::temp_dir().join(format!(
            "augur-safety-{name}-{}-{}.{extension}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }

    fn sidecar(&self) -> RecordingSidecar {
        toml::from_str(&std::fs::read_to_string(self.0.with_extension("toml")).unwrap()).unwrap()
    }
}

impl Drop for TempRecording {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("toml"));
    }
}

/// Sends numbered packets, then waits for the stop like an idle camera.
#[derive(Default)]
struct TestCamera {
    packets: u64,
    sent: u64,
    pause: Duration,
    refuse_settings: bool,
    configured: bool,
}

impl EventCamera for TestCamera {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        if self.configured && self.refuse_settings {
            return Err(CameraError::Transport("register write failed".into()));
        }
        self.configured = true;
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }
}

impl PacketStreamCamera for TestCamera {
    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        if self.sent == self.packets {
            thread::sleep(Duration::from_millis(1));
            return Err(CameraError::Timeout("idle".into()));
        }
        thread::sleep(self.pause);
        let packet = evt3_packet(self.sent);
        self.sent += 1;
        buf[..packet.len()].copy_from_slice(&packet);
        Ok(packet.len())
    }
}

fn expected_file(packets: u64) -> Vec<u8> {
    (0..packets).flat_map(evt3_packet).collect()
}

fn record<D: PreviewDecoder>(path: &Path, camera: TestCamera, decoder: D) -> PipelineController {
    let mut options = PipelineOptions::new(path);
    options.write_evt3_header = false;
    spawn_pipeline(camera, decoder, CameraConfig::default(), options).expect("recording starts")
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        thread::sleep(Duration::from_millis(1));
    }
}

fn wait_for_packets(controller: &PipelineController, packets: u64) {
    let bytes = packets * evt3_packet(0).len() as u64;
    wait_until("all packets arrive", || {
        controller.stats_snapshot().bytes_total >= bytes
    });
}

/// A drive that pauses, or fills up.
struct TestDrive {
    written: Arc<Mutex<Vec<u8>>>,
    flushes: Arc<AtomicUsize>,
    /// Packets that the camera has delivered.
    sent: Arc<AtomicUsize>,
    /// Stands still after `.0` bytes until the camera has delivered `.1`
    /// packets, and then a moment longer.
    pause: Option<(usize, usize)>,
    capacity: usize,
}

impl TestDrive {
    fn new() -> Self {
        Self {
            written: Arc::default(),
            flushes: Arc::default(),
            sent: Arc::default(),
            pause: None,
            capacity: usize::MAX,
        }
    }
}

impl Write for TestDrive {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut written = self.written.lock().unwrap();
        if let Some((_, packets)) = self.pause.take_if(|(at, _)| written.len() >= *at) {
            wait_until("the camera delivers", || {
                self.sent.load(Ordering::Relaxed) >= packets
            });
            thread::sleep(Duration::from_millis(100));
        }
        if written.len() + data.len() > self.capacity {
            return Err(io::ErrorKind::StorageFull.into());
        }
        written.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// A camera that delivers full packets without a break.
struct FullSpeedWorker {
    packets: usize,
    sent: Arc<AtomicUsize>,
}

impl StreamWorker for FullSpeedWorker {
    fn start(&mut self) -> std::result::Result<(), String> {
        Ok(())
    }

    fn poll_control(&mut self, _warning_tx: &Sender<PipelineWarning>) {}

    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        if self.sent.load(Ordering::Relaxed) == self.packets {
            return Err(CameraError::Eof);
        }
        buf.fill(self.sent.fetch_add(1, Ordering::Relaxed) as u8);
        Ok(buf.len())
    }

    fn service(&mut self, _budget: Duration) {}

    fn take_buffered_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        Ok(0)
    }

    fn finish(&mut self) -> std::result::Result<(), String> {
        Ok(())
    }
}

/// Runs reader and writer against `drive` and returns the counters, the
/// reported errors and the file content.
fn record_to(drive: TestDrive, packets: usize) -> (PipelineStatsSnapshot, Vec<String>, Vec<u8>) {
    let written = Arc::clone(&drive.written);
    let sent = Arc::clone(&drive.sent);
    let stats = Mutex::new(PipelineStatsInner::new());
    let stop = AtomicBool::new(false);
    let (error_tx, error_rx) = bounded(32);
    let (warning_tx, _warning_rx) = bounded(32);
    let (pool_tx, pool_rx) = bounded(RAW_BUFFER_POOL_CAPACITY);
    let (disk_tx, disk_rx) = bounded(DISK_QUEUE_CAPACITY);
    // No preview: a full queue without a reader counts as a skipped packet.
    let (preview_tx, _preview_rx) = bounded(1);
    let (preview_pool_tx, preview_pool_rx) = bounded(1);
    thread::scope(|scope| {
        let writer_pool = pool_tx.clone();
        let (stats, stop, writer_errors) = (&stats, &stop, error_tx.clone());
        scope.spawn(move || {
            run_raw_writer(
                drive,
                &disk_rx,
                &writer_pool,
                None,
                stats,
                &writer_errors,
                stop,
            )
        });
        let mut pool = RawBufferPool::new(pool_rx, 0, RAW_BUFFER_POOL_CAPACITY);
        run_stream_loop(
            &mut FullSpeedWorker { packets, sent },
            stop,
            stats,
            &warning_tx,
            &error_tx,
            &mut pool,
            &pool_tx,
            &preview_pool_rx,
            &preview_pool_tx,
            &preview_tx,
            Some(&disk_tx),
            None,
        );
        drop(disk_tx);
    });
    let written = written.lock().unwrap().clone();
    let snapshot = pipeline_stats_snapshot(&stats);
    (snapshot, error_rx.try_iter().collect(), written)
}

#[test]
fn a_drive_that_pauses_costs_memory_instead_of_events() {
    // 50 MB arrive while the drive stands still.
    let packets = 1_000;
    let mut drive = TestDrive::new();
    drive.pause = Some((BUF_SIZE, 800));

    let (stats, errors, file) = record_to(drive, packets);

    assert_eq!(errors, Vec::<String>::new());
    assert!(!stats.recording_may_have_gaps(), "{stats:?}");
    assert!(stats.recording_closed);
    assert!(stats.disk_queue_high_water > 256, "{stats:?}");
    assert_eq!(file.len(), packets * BUF_SIZE);
    for (index, packet) in file.chunks(BUF_SIZE).enumerate() {
        assert!(packet.iter().all(|byte| *byte == index as u8), "{index}");
    }
}

#[test]
fn a_drive_that_pauses_too_long_is_reported_as_a_possible_gap() {
    let packets = RAW_BUFFER_POOL_CAPACITY + 200;
    let mut drive = TestDrive::new();
    drive.pause = Some((BUF_SIZE, RAW_BUFFER_POOL_CAPACITY));

    let (stats, errors, file) = record_to(drive, packets);

    assert_eq!(errors, Vec::<String>::new());
    // The test camera waits, a real one would have dropped events.
    assert!(stats.recording_may_have_gaps());
    assert_eq!(file.len(), packets * BUF_SIZE);
}

#[test]
fn a_full_drive_ends_the_recording_with_the_reason() {
    let mut drive = TestDrive::new();
    drive.capacity = 20 * BUF_SIZE;

    let (stats, errors, file) = record_to(drive, 1_000);

    assert!(errors[0].contains("the drive is full"), "{errors:?}");
    assert!(!stats.recording_closed);
    assert_eq!(file.len(), 20 * BUF_SIZE);
}

#[test]
fn a_quiet_recording_still_reaches_the_operating_system() {
    let drive = TestDrive::new();
    let flushes = Arc::clone(&drive.flushes);
    let (chunk_tx, chunk_rx) = bounded(4);
    let (pool_tx, _pool_rx) = bounded(4);
    let stats = Mutex::new(PipelineStatsInner::new());
    let (error_tx, _error_rx) = bounded(1);
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            run_raw_writer(drive, &chunk_rx, &pool_tx, None, &stats, &error_tx, &stop);
        });
        let buf = Box::new([0_u8; BUF_SIZE]);
        chunk_tx.send(DiskChunk { buf, len: 8 }).unwrap();
        // Nothing else arrives, and the recording does not stop either.
        wait_until("the packet is flushed", || {
            flushes.load(Ordering::Relaxed) > 0
        });
        drop(chunk_tx);
    });
}

#[test]
fn refused_settings_do_not_end_a_recording() {
    let file = TempRecording::new("refused", "raw");
    let camera = TestCamera {
        packets: 200,
        pause: Duration::from_millis(1),
        refuse_settings: true,
        ..TestCamera::default()
    };
    let controller = record(&file.0, camera, Evt3CorePreviewDecoder::default());
    controller
        .try_apply_settings(CameraConfig::default())
        .unwrap();

    let mut warning = None;
    wait_until("the refusal is reported", || {
        warning = warning.take().or_else(|| controller.try_recv_warning());
        warning.is_some()
    });
    assert!(
        matches!(warning, Some(PipelineWarning::SettingsRefused(reason)) if reason.contains("register write failed"))
    );
    wait_for_packets(&controller, 200);
    assert_eq!(controller.try_recv_error(), None);
    controller.shutdown().expect("clean stop");

    assert_eq!(std::fs::read(&file.0).unwrap(), expected_file(200));
    let metadata = file.sidecar().metadata;
    assert_eq!(metadata.finished, Some(true));
    assert!(metadata.settings_changes.is_empty());
}

#[test]
fn settings_that_change_during_a_recording_are_in_the_sidecar() {
    let file = TempRecording::new("settings", "raw");
    let camera = TestCamera {
        packets: 10,
        ..TestCamera::default()
    };
    let controller = record(&file.0, camera, Evt3CorePreviewDecoder::default());
    wait_for_packets(&controller, 10);
    let mut changed = CameraConfig::default();
    changed.biases.diff_on = 25;
    controller.try_apply_settings(changed.clone()).unwrap();
    thread::sleep(Duration::from_millis(50));
    controller.shutdown().expect("clean stop");

    let sidecar = file.sidecar();
    assert_eq!(sidecar.config, CameraConfig::default());
    let changes = sidecar.metadata.settings_changes;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].config, changed);
    assert_eq!(changes[0].raw_data_offset, expected_file(10).len() as u64);
}

/// Shows events until `after` packets, then fails in the given way.
struct FailingDecoder {
    inner: Evt3CorePreviewDecoder,
    after: usize,
    panics: bool,
}

impl PreviewDecoder for FailingDecoder {
    fn decode_bytes(&mut self, bytes: &[u8], out: &mut Vec<CdEvent>) -> Result<()> {
        if self.after == 0 {
            assert!(!self.panics, "test: the preview crashes");
            return Err(CameraError::Other("test: undecodable".into()));
        }
        self.after -= 1;
        self.inner.decode_bytes(bytes, out)
    }

    fn stream_tally(&self) -> Option<Box<dyn StreamTally>> {
        self.inner.stream_tally()
    }
}

#[test]
fn a_failing_preview_does_not_touch_the_recording() {
    for panics in [false, true] {
        let file = TempRecording::new("preview", "raw");
        let camera = TestCamera {
            packets: 300,
            pause: Duration::from_micros(200),
            ..TestCamera::default()
        };
        let decoder = FailingDecoder {
            inner: Evt3CorePreviewDecoder::default(),
            after: 5,
            panics,
        };
        let controller = record(&file.0, camera, decoder);
        wait_for_packets(&controller, 300);
        assert_eq!(controller.try_recv_error(), None);
        let stopped = controller.shutdown();
        if panics {
            let error = stopped.unwrap_err().to_string();
            assert!(error.contains("recording is complete"), "{error}");
        } else {
            stopped.expect("clean stop");
        }

        assert_eq!(std::fs::read(&file.0).unwrap(), expected_file(300));
        let metadata = file.sidecar().metadata;
        assert_eq!(metadata.finished, Some(true));
        assert_eq!(metadata.total_events, Some(300 * EVENTS_PER_PACKET));
    }
}

/// A camera driver with a bug.
struct CrashingCamera(TestCamera);

impl EventCamera for CrashingCamera {
    fn configure(&mut self, config: &CameraConfig) -> Result<()> {
        self.0.configure(config)
    }

    fn start_streaming(&mut self) -> Result<()> {
        self.0.start_streaming()
    }

    fn stop_streaming(&mut self) -> Result<()> {
        self.0.stop_streaming()
    }

    fn device_info(&self) -> DeviceInfo {
        self.0.device_info()
    }
}

impl PacketStreamCamera for CrashingCamera {
    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        assert!(self.0.sent < self.0.packets, "test: the driver crashes");
        self.0.read_packet(buf)
    }
}

#[test]
fn a_crash_of_the_reader_ends_the_recording_with_a_message() {
    let file = TempRecording::new("crash", "raw");
    let camera = CrashingCamera(TestCamera {
        packets: 200,
        ..TestCamera::default()
    });
    let mut options = PipelineOptions::new(&file.0);
    options.write_evt3_header = false;
    let controller = spawn_pipeline(
        camera,
        Evt3CorePreviewDecoder::default(),
        CameraConfig::default(),
        options,
    )
    .expect("recording starts");
    let mut error = None;
    wait_until("the crash is reported", || {
        error = controller.try_recv_error();
        error.is_some()
    });
    let error = error.unwrap();
    assert!(error.contains("the driver crashes"), "{error}");
    // The message comes first, so whoever sees the stop finds the reason.
    wait_until("the recording stops", || controller.is_stopped());
    let (stats, _) = controller.shutdown_with_report();
    assert!(stats.recording_closed);
    assert_eq!(std::fs::read(&file.0).unwrap(), expected_file(200));
}

/// Too slow to show every packet.
struct SlowDecoder(Evt3CorePreviewDecoder);

impl PreviewDecoder for SlowDecoder {
    fn decode_bytes(&mut self, bytes: &[u8], out: &mut Vec<CdEvent>) -> Result<()> {
        thread::sleep(Duration::from_millis(10));
        self.0.decode_bytes(bytes, out)
    }

    fn stream_tally(&self) -> Option<Box<dyn StreamTally>> {
        self.0.stream_tally()
    }
}

#[test]
fn skipped_preview_packets_are_still_counted() {
    let file = TempRecording::new("count", "raw");
    let camera = TestCamera {
        packets: 500,
        ..TestCamera::default()
    };
    let decoder = SlowDecoder(Evt3CorePreviewDecoder::default());
    let controller = record(&file.0, camera, decoder);
    wait_for_packets(&controller, 500);
    let stats = controller.shutdown_with_stats().expect("clean stop");

    assert!(stats.preview_packet_drops > 0, "the preview kept up");
    assert_eq!(stats.events_total, 500 * EVENTS_PER_PACKET);
    let metadata = file.sidecar().metadata;
    assert_eq!(metadata.total_events, Some(500 * EVENTS_PER_PACKET));
    assert_eq!(metadata.recording_duration_us, Some(499 * 100));
}

struct BrokenTally;

impl StreamTally for BrokenTally {
    fn feed(&mut self, _bytes: &[u8]) -> TallyDelta {
        panic!("test: the counter crashes");
    }
}

struct BrokenTallyDecoder(Evt3CorePreviewDecoder);

impl PreviewDecoder for BrokenTallyDecoder {
    fn decode_bytes(&mut self, bytes: &[u8], out: &mut Vec<CdEvent>) -> Result<()> {
        self.0.decode_bytes(bytes, out)
    }

    fn stream_tally(&self) -> Option<Box<dyn StreamTally>> {
        Some(Box::new(BrokenTally))
    }
}

#[test]
fn a_failing_counter_does_not_touch_the_recording() {
    let file = TempRecording::new("counter", "raw");
    let camera = TestCamera {
        packets: 50,
        ..TestCamera::default()
    };
    let decoder = BrokenTallyDecoder(Evt3CorePreviewDecoder::default());
    let controller = record(&file.0, camera, decoder);
    wait_for_packets(&controller, 50);
    controller.shutdown().expect("clean stop");
    assert_eq!(std::fs::read(&file.0).unwrap(), expected_file(50));
}

#[test]
fn an_existing_sidecar_is_never_overwritten() {
    let file = TempRecording::new("existing", "raw");
    let sidecar = file.0.with_extension("toml");
    std::fs::write(&sidecar, "belongs to someone else").unwrap();

    let started = spawn_pipeline(
        TestCamera::default(),
        Evt3CorePreviewDecoder::default(),
        CameraConfig::default(),
        PipelineOptions::new(&file.0),
    );

    let error = started.err().expect("must be refused").to_string();
    assert!(error.contains("already exists"), "{error}");
    assert!(!file.0.exists(), "no half-started recording stays behind");
    assert_eq!(
        std::fs::read_to_string(sidecar).unwrap(),
        "belongs to someone else"
    );
}

#[test]
fn a_dropped_controller_still_finishes_the_recording() {
    let file = TempRecording::new("dropped", "raw");
    let camera = TestCamera {
        packets: 400,
        ..TestCamera::default()
    };
    let controller = record(&file.0, camera, Evt3CorePreviewDecoder::default());
    wait_for_packets(&controller, 400);
    drop(controller);

    assert_eq!(std::fs::read(&file.0).unwrap(), expected_file(400));
    assert_eq!(file.sidecar().metadata.finished, Some(true));
}

struct Batches(Vec<Vec<CompactEvent>>);

impl EventBatchReader for Batches {
    fn read_batch(&mut self, out: &mut EventBatch) -> Result<bool> {
        if self.0.is_empty() {
            return Ok(false);
        }
        out.events = self.0.remove(0);
        Ok(true)
    }
}

#[test]
fn odd_events_from_a_camera_are_counted_and_do_not_end_a_recording() {
    for extension in ["es", "dat"] {
        let file = TempRecording::new("odd", extension);
        let controller = spawn_batch_pipeline(
            Batches(vec![
                vec![CompactEvent::new(1, 1, 100, 1)],
                // Outside the sensor, then back in time.
                vec![
                    CompactEvent::new(700, 1, 150, 1),
                    CompactEvent::new(2, 2, 90, 0),
                ],
                vec![CompactEvent::new(3, 3, 200, 1)],
            ]),
            CameraConfig::default(),
            PipelineOptions::for_recording(
                &file.0,
                augur_event_types::SensorGeometry::new(640, 480),
            ),
        )
        .expect("recording starts");
        wait_until("all batches are read", || controller.is_stopped());
        let stats = controller.shutdown_with_stats().expect("clean stop");

        assert_eq!(stats.events_outside_sensor, 1, "{extension}");
        assert_eq!(stats.events_moved_in_time, 1, "{extension}");
        assert_eq!(stats.recording_warnings().len(), 2, "{extension}");
        let metadata = file.sidecar().metadata;
        assert_eq!(metadata.finished, Some(true));
        assert_eq!(metadata.events_outside_sensor, Some(1));
        assert_eq!(metadata.events_moved_in_time, Some(1));
    }
}

const CRASH_TARGET: &str = "AUGUR_TEST_CRASH_TARGET";

/// Not a test of its own: the program that the next test kills.
#[test]
#[ignore = "started by a_killed_program_loses_at_most_the_last_second"]
fn record_until_killed() {
    let Some(path) = std::env::var_os(CRASH_TARGET) else {
        return;
    };
    let camera = TestCamera {
        packets: u64::MAX,
        // At most 1 MB in the test, far below the 4 MB write buffer.
        pause: Duration::from_millis(5),
        ..TestCamera::default()
    };
    let _controller = record(Path::new(&path), camera, Evt3CorePreviewDecoder::default());
    thread::sleep(Duration::from_secs(60));
}

#[test]
fn a_killed_program_loses_at_most_the_last_second() {
    let file = TempRecording::new("killed", "raw");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["record_until_killed", "--ignored"])
        .env(CRASH_TARGET, &file.0)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the recording starts", || file.0.exists());
    let started = Instant::now();
    thread::sleep(FLUSH_INTERVAL * 2 + Duration::from_millis(500));
    child.kill().unwrap();
    child.wait().unwrap();
    let ran = started.elapsed();

    let written = std::fs::read(&file.0).unwrap();
    let packet = evt3_packet(0).len();
    let complete = written.len() / packet;
    assert!(complete > 0, "nothing reached the file in {ran:?}");
    assert_eq!(
        written[..complete * packet],
        expected_file(complete as u64)[..]
    );
    let sidecar = file.sidecar();
    assert_eq!(sidecar.metadata.finished, Some(false));
}

/// Set `AUGUR_TALLY_RAW` to a recording for real data.
#[test]
#[ignore = "release measurement; run with --release --ignored --nocapture"]
fn performance_exact_event_count() {
    let bytes = match std::env::var_os("AUGUR_TALLY_RAW") {
        Some(path) => {
            let mut bytes = std::fs::read(path).unwrap();
            // The text header has any length and would shift the words.
            while bytes.starts_with(b"%") {
                let line = bytes.iter().position(|byte| *byte == b'\n').unwrap();
                bytes.drain(..=line);
            }
            bytes
        }
        None => expected_file(100_000),
    };
    for _ in 0..3 {
        let mut decoder = Evt3CorePreviewDecoder::default();
        let mut decoded = Vec::new();
        let started = Instant::now();
        for part in bytes.chunks(BUF_SIZE) {
            decoder.decode_bytes(part, &mut decoded).unwrap();
        }
        let decoding = started.elapsed().as_secs_f64();
        let mut tally = decoder.stream_tally().unwrap();
        let started = Instant::now();
        let events: u64 = bytes
            .chunks(BUF_SIZE)
            .map(|part| tally.feed(part).events)
            .sum();
        let seconds = started.elapsed().as_secs_f64();
        eprintln!(
            "exact_count bytes={} events={events} mb_per_s={:.0} mev_per_s={:.0} decoder_mb_per_s={:.0}",
            bytes.len(),
            bytes.len() as f64 / 1e6 / seconds,
            events as f64 / 1e6 / seconds,
            bytes.len() as f64 / 1e6 / decoding,
        );
    }
}

/// A camera that sends at a fixed rate and, like the real one, cannot wait: it
/// loses what does not fit into the USB transfers that are queued for it.
struct PeakRateCamera {
    template: Vec<u8>,
    bytes_per_s: f64,
    packets: u64,
    sent: u64,
    started: Option<Instant>,
    lost: Arc<AtomicUsize>,
    /// Longest time that data waited for the reader.
    behind_us: Arc<AtomicUsize>,
}

/// As many bytes as the EVK4 driver keeps queued.
const QUEUED_USB_BYTES: f64 = (64 * BUF_SIZE) as f64;

impl PeakRateCamera {
    /// Numbered packets of 64 KiB, so a missing one is noticed.
    fn packet(template: &mut [u8], index: u64) -> &[u8] {
        let time_us = index * 300;
        for (at, word) in [
            (0, (0x8 << 12) | ((time_us >> 12) & 0xFFF) as u16),
            (2, (0x6 << 12) | (time_us & 0xFFF) as u16),
            (4, (index % 720) as u16),
        ] {
            template[at..at + 2].copy_from_slice(&word.to_le_bytes());
        }
        template
    }

    fn template() -> Vec<u8> {
        (0..BUF_SIZE / 2)
            .flat_map(|x| ((0x2 << 12) | (x % 1_280) as u16).to_le_bytes())
            .collect()
    }
}

impl EventCamera for PeakRateCamera {
    fn configure(&mut self, _config: &CameraConfig) -> Result<()> {
        Ok(())
    }

    fn start_streaming(&mut self) -> Result<()> {
        self.started = Some(Instant::now());
        Ok(())
    }

    fn stop_streaming(&mut self) -> Result<()> {
        Ok(())
    }

    fn device_info(&self) -> DeviceInfo {
        DeviceInfo::default()
    }
}

impl PacketStreamCamera for PeakRateCamera {
    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        let elapsed = self.started.expect("streaming").elapsed().as_secs_f64();
        let waiting = elapsed * self.bytes_per_s - self.sent as f64 * BUF_SIZE as f64;
        if self.sent == self.packets || waiting < BUF_SIZE as f64 {
            thread::sleep(Duration::from_micros(100));
            return Err(CameraError::Timeout("nothing yet".into()));
        }
        if waiting > QUEUED_USB_BYTES {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
        self.behind_us.fetch_max(
            (waiting / self.bytes_per_s * 1e6) as usize,
            Ordering::Relaxed,
        );
        buf[..BUF_SIZE].copy_from_slice(Self::packet(&mut self.template, self.sent));
        self.sent += 1;
        Ok(BUF_SIZE)
    }
}

/// `AUGUR_STRESS_SECONDS` and `AUGUR_STRESS_MB_PER_S` change length and rate.
#[test]
#[ignore = "writes gigabytes; run with --release --ignored --nocapture"]
fn performance_recording_at_peak_rate_has_no_gaps() {
    let setting = |name: &str, default: f64| {
        std::env::var(name).map_or(default, |value| value.parse().expect("a number"))
    };
    let bytes_per_s = setting("AUGUR_STRESS_MB_PER_S", 200.0) * 1e6;
    let packets =
        (setting("AUGUR_STRESS_SECONDS", 10.0) * bytes_per_s / BUF_SIZE as f64).ceil() as u64;
    let file = TempRecording::new("peak-rate", "raw");
    let lost = Arc::new(AtomicUsize::new(0));
    let behind_us = Arc::new(AtomicUsize::new(0));
    let camera = PeakRateCamera {
        template: PeakRateCamera::template(),
        bytes_per_s,
        packets,
        sent: 0,
        started: None,
        lost: Arc::clone(&lost),
        behind_us: Arc::clone(&behind_us),
    };
    let mut options = PipelineOptions::new(&file.0);
    options.write_evt3_header = false;
    let controller = spawn_pipeline(
        camera,
        Evt3CorePreviewDecoder::default(),
        CameraConfig::default(),
        options,
    )
    .expect("recording starts");
    while controller.stats_snapshot().bytes_total < packets * BUF_SIZE as u64 {
        assert!(!controller.is_stopped(), "the recording ended early");
        thread::sleep(Duration::from_millis(20));
    }
    let (stats, stopped) = controller.shutdown_with_report();
    stopped.expect("a clean end");
    eprintln!(
        "peak_rate mb_per_s={:.0} gb={:.2} events={} late_reads={} reader_behind_ms={:.1} buffer_high_water={}/{} \
         stalls={} longest_write_ms={:.1} preview_packets_skipped={}",
        bytes_per_s / 1e6,
        stats.bytes_total as f64 / 1e9,
        stats.events_total,
        lost.load(Ordering::Relaxed),
        behind_us.load(Ordering::Relaxed) as f64 / 1e3,
        stats.disk_queue_high_water,
        stats.disk_queue_capacity,
        stats.raw_pool_starvation_events,
        stats.disk_write_max_us as f64 / 1e3,
        stats.preview_packet_drops,
    );

    let mut written = std::io::BufReader::new(std::fs::File::open(&file.0).unwrap());
    let (mut template, mut part) = (PeakRateCamera::template(), vec![0; BUF_SIZE]);
    for index in 0..packets {
        io::Read::read_exact(&mut written, &mut part).expect("every packet is in the file");
        assert!(
            part == PeakRateCamera::packet(&mut template, index),
            "packet {index} differs"
        );
    }
    assert_eq!(io::Read::read(&mut written, &mut part).unwrap(), 0);
    assert_eq!(stats.events_total, packets * (BUF_SIZE as u64 / 2 - 3));
    assert!(!stats.recording_may_have_gaps());
    assert_eq!(lost.load(Ordering::Relaxed), 0, "the camera had to wait");
}

#[test]
fn a_drive_that_fails_later_is_reported_once() {
    let (warning_tx, warning_rx) = bounded(4);
    let mut calls = 0;
    let _sync = DriveSync::run(Duration::from_millis(1), warning_tx, move || {
        calls += 1;
        if calls < 3 {
            return Ok(());
        }
        Err(io::Error::other("input/output error"))
    });
    let warning = warning_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        matches!(&warning, PipelineWarning::DriveFailed(reason) if reason.contains("input/output")),
        "{warning}"
    );
    assert!(warning_rx.recv_timeout(Duration::from_millis(50)).is_err());
}

#[test]
fn a_drive_without_that_command_is_no_problem() {
    let (warning_tx, warning_rx) = bounded(4);
    let _sync = DriveSync::run(Duration::from_millis(1), warning_tx, || {
        Err(io::ErrorKind::Unsupported.into())
    });
    assert!(warning_rx.recv_timeout(Duration::from_secs(5)).is_err());
}
