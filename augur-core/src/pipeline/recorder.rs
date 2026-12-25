//! The writing side of a recording: what happens between the queue and the file.

use std::{
    io::{self, Write},
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender, TryRecvError};

use crate::{
    config::CameraConfig, formats::DecodedEventWriter, metadata::SettingsChange,
    priority::raise_this_busy_thread, CameraError,
};

use super::{
    stats::PipelineStatsInner,
    stream_loop::{report_pipeline_error, spawn_vital_worker, DiskChunk, UsbBuffer},
    tally::StreamTally,
    CdEvent, PipelineWarning,
};

/// Longest time that written data stays in the memory of this program. After
/// a crash the file lacks at most this much.
pub(super) const FLUSH_INTERVAL: Duration = Duration::from_secs(1);

/// Pause between two requests to the drive to store what it got so far.
pub(super) const DRIVE_SYNC_INTERVAL: Duration = Duration::from_secs(5);

/// Batches that can wait for the drive in a recording of decoded events.
pub(super) const DECODED_QUEUE_CAPACITY: usize = 256;
/// Bound for the same queue in events (64 MB), because batches have any size.
const DECODED_QUEUE_MAX_EVENTS: usize = 4 * 1024 * 1024;

/// Tells when buffered data has to go to the operating system.
pub(super) struct FlushTimer {
    last: Instant,
    pending: bool,
}

impl FlushTimer {
    pub(super) fn new() -> Self {
        Self {
            last: Instant::now(),
            // The header is already in the buffer.
            pending: true,
        }
    }

    pub(super) fn wrote(&mut self) {
        self.pending = true;
    }

    pub(super) fn is_due(&mut self) -> bool {
        if self.last.elapsed() < FLUSH_INTERVAL {
            return false;
        }
        self.last = Instant::now();
        std::mem::take(&mut self.pending)
    }
}

pub(super) fn write_error_text(err: &io::Error) -> String {
    if err.kind() == io::ErrorKind::StorageFull {
        "the drive is full. Everything up to this point is in the file".into()
    } else {
        err.to_string()
    }
}

fn camera_error_text(err: &CameraError) -> String {
    match err {
        CameraError::Io(err) => write_error_text(err),
        err => err.to_string(),
    }
}

/// Bytes that can still be written to the drive that holds `path`. The path
/// itself does not have to exist yet.
pub fn free_space(path: &Path) -> Option<u64> {
    let folder = path
        .ancestors()
        .find(|folder| !folder.as_os_str().is_empty() && folder.exists())
        .unwrap_or(Path::new("."));
    fs4::available_space(folder).ok()
}

/// How long the recording can go on before the drive is full, at the rate of
/// the last seconds.
pub fn seconds_until_full(free_bytes: u64, mb_per_s: f64) -> Option<f64> {
    (mb_per_s > 0.01).then(|| free_bytes as f64 / (mb_per_s * 1e6))
}

/// Waits until the drive itself holds the file. Finishing a recording only
/// hands the data to the operating system, which writes it out later and has no
/// way to report an error by then. Can take a while after a long recording.
pub fn sync_to_drive(path: &Path) -> io::Result<()> {
    confirm(&std::fs::OpenOptions::new().write(true).open(path)?)
}

fn confirm(file: &std::fs::File) -> io::Result<()> {
    let confirmed = file.sync_all();
    // macOS asks the drive itself, which network drives do not support. The
    // plain request makes sure that the server has the data.
    #[cfg(target_os = "macos")]
    if let Err(err) = &confirmed {
        use std::os::fd::AsRawFd;
        let unknown = err.kind() == io::ErrorKind::Unsupported
            || matches!(err.raw_os_error(), Some(libc::ENOTTY | libc::EINVAL));
        // SAFETY: the descriptor belongs to `file`, which is open.
        if unknown && unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
            return Ok(());
        }
    }
    confirmed
}

/// Moves a growing recording to the drive itself every few seconds. The
/// operating system may keep written data in memory for half a minute and
/// longer, and a power cut would take all of it. Runs on its own thread,
/// because a drive can take long to confirm.
pub(super) struct DriveSync {
    _stop: Sender<()>,
}

impl DriveSync {
    /// Does nothing if the file cannot be opened a second time.
    pub(super) fn start(path: &Path, warnings: Sender<PipelineWarning>) -> Option<Self> {
        let file = std::fs::OpenOptions::new().write(true).open(path).ok()?;
        Some(Self::run(DRIVE_SYNC_INTERVAL, warnings, move || {
            confirm(&file)
        }))
    }

    pub(super) fn run(
        interval: Duration,
        warnings: Sender<PipelineWarning>,
        mut sync: impl FnMut() -> io::Result<()> + Send + 'static,
    ) -> Self {
        let (stop_tx, stop_rx) = bounded::<()>(0);
        thread::spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = stop_rx.recv_timeout(interval) {
                let Err(err) = sync() else { continue };
                // Some network drives have no such command.
                let unknown = matches!(
                    err.kind(),
                    io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
                );
                if !unknown {
                    let _ = warnings.try_send(PipelineWarning::DriveFailed(err.to_string()));
                }
                break;
            }
        });
        Self { _stop: stop_tx }
    }
}

/// Settings that were applied while a recording was running. The sidecar holds
/// the settings from the start, so without this list it would describe the rest
/// of the file wrongly.
#[derive(Clone, Default)]
pub(super) struct SettingsLog(Option<Arc<Mutex<Vec<SettingsChange>>>>);

impl SettingsLog {
    pub(super) fn new(recording: bool) -> Self {
        Self(recording.then(Arc::default))
    }

    pub(super) fn record(&self, stats: &Mutex<PipelineStatsInner>, config: &CameraConfig) {
        let Some(changes) = &self.0 else { return };
        let (elapsed_us, raw_data_offset) = stats
            .lock()
            .map(|stats| stats.recording_anchor(Instant::now()))
            .unwrap_or_default();
        if let Ok(mut changes) = changes.lock() {
            changes.push(SettingsChange {
                elapsed_us,
                raw_data_offset,
                config: config.clone(),
            });
        }
    }

    pub(super) fn take(&self) -> Vec<SettingsChange> {
        self.0
            .as_ref()
            .and_then(|changes| Some(std::mem::take(&mut *changes.lock().ok()?)))
            .unwrap_or_default()
    }
}

/// Writes decoded events on a thread of its own, so a slow drive does not keep
/// the camera waiting.
pub(super) struct DecodedRecorder {
    batches: Sender<Vec<CdEvent>>,
    recycled: Receiver<Vec<CdEvent>>,
    queued_events: Arc<AtomicUsize>,
    buffers: usize,
    thread: thread::JoinHandle<()>,
}

impl DecodedRecorder {
    pub(super) fn spawn(
        mut writer: DecodedEventWriter,
        stats: Arc<Mutex<PipelineStatsInner>>,
        error_tx: Sender<String>,
        stop: Arc<AtomicBool>,
    ) -> Self {
        let (batches, batch_rx) = bounded::<Vec<CdEvent>>(DECODED_QUEUE_CAPACITY);
        let (recycle_tx, recycled) = bounded::<Vec<CdEvent>>(DECODED_QUEUE_CAPACITY);
        let queued_events = Arc::new(AtomicUsize::new(0));
        if let Ok(mut stats) = stats.lock() {
            stats.disk_queue_capacity = DECODED_QUEUE_CAPACITY;
        }
        let queued = Arc::clone(&queued_events);
        let (error_crash, stop_crash) = (error_tx.clone(), Arc::clone(&stop));
        let thread = spawn_vital_worker("disk", &error_crash, &stop_crash, move || {
            raise_this_busy_thread();
            let mut flush = FlushTimer::new();
            let fail = |action: &str, err: &CameraError| {
                report_pipeline_error(
                    &error_tx,
                    &stop,
                    "disk",
                    format!("failed {action}: {}", camera_error_text(err)),
                );
            };
            loop {
                let batch = match batch_rx.recv_timeout(FLUSH_INTERVAL) {
                    Ok(batch) => Some(batch),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                let started = Instant::now();
                let mut written = Ok(WrittenBatch::default());
                if let Some(batch) = &batch {
                    flush.wrote();
                    written = writer.write_batch(batch);
                    queued.fetch_sub(batch.len(), Ordering::Release);
                }
                if written.is_ok() && flush.is_due() {
                    if let Err(err) = writer.flush() {
                        written = Err(err);
                    }
                }
                if let Ok(mut stats) = stats.lock() {
                    stats.record_disk_write_time(started.elapsed());
                    if let Ok(written) = &written {
                        stats.record_written_bytes(started, written.bytes as u64);
                        stats.record_repaired_events(written.outside_sensor, written.moved_in_time);
                    }
                }
                if let Err(err) = written {
                    fail("writing decoded events", &err);
                    return;
                }
                if let Some(batch) = batch {
                    let _ = recycle_tx.try_send(batch);
                }
            }
            let started = Instant::now();
            let finished = writer.flush_and_finish();
            if let Ok(mut stats) = stats.lock() {
                stats.record_disk_write_time(started.elapsed());
                stats.recording_closed = finished.is_ok();
            }
            if let Err(err) = finished {
                fail("flushing decoded output file", &err);
            }
        });
        Self {
            batches,
            recycled,
            queued_events,
            buffers: 0,
            thread,
        }
    }

    /// Queues a batch. Waits only when the drive is so far behind that the
    /// queue is full, and records that wait: the camera cannot deliver during
    /// it. Returns `false` when the writer has given up; it reported the reason.
    pub(super) fn write(&mut self, events: &[CdEvent], stats: &Mutex<PipelineStatsInner>) -> bool {
        if events.is_empty() {
            return !self.thread.is_finished();
        }
        let started = Instant::now();
        let mut waited = false;
        let mut batch = loop {
            let queue_has_room = {
                let queued = self.queued_events.load(Ordering::Acquire);
                queued == 0 || queued + events.len() <= DECODED_QUEUE_MAX_EVENTS
            };
            if queue_has_room {
                match self.recycled.try_recv() {
                    Ok(batch) => break batch,
                    Err(TryRecvError::Empty) if self.buffers < DECODED_QUEUE_CAPACITY => {
                        self.buffers += 1;
                        break Vec::new();
                    }
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => return false,
                }
            }
            if self.thread.is_finished() {
                return false;
            }
            waited = true;
            thread::sleep(Duration::from_millis(1));
        };
        if waited {
            if let Ok(mut stats) = stats.lock() {
                stats.record_raw_pool_starvation(started.elapsed());
            }
        }
        batch.clear();
        batch.extend_from_slice(events);
        self.queued_events.fetch_add(batch.len(), Ordering::AcqRel);
        if self.batches.send(batch).is_err() {
            return false;
        }
        if let Ok(mut stats) = stats.lock() {
            stats.record_disk_queue_depth(self.batches.len());
        }
        true
    }

    /// Writes what is still queued and closes the file.
    pub(super) fn finish(self) {
        drop(self.batches);
        let _ = self.thread.join();
    }
}

/// Result of writing one batch of decoded events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WrittenBatch {
    pub(crate) bytes: usize,
    /// Events left out because their pixel does not exist on the sensor.
    pub(crate) outside_sensor: usize,
    /// Events that were stored with the time of the event before them, because
    /// their own time was earlier.
    pub(crate) moved_in_time: usize,
}

/// Writes raw packets in the order they arrived until the sender is gone.
///
/// Stopping is deliberately not checked: the reader may still hand over its
/// last packets after the stop, and they belong into the file.
pub(super) fn run_raw_writer(
    mut writer: impl Write,
    chunks: &Receiver<DiskChunk>,
    free_buffers: &Sender<UsbBuffer>,
    mut tally: Option<Box<dyn StreamTally>>,
    stats: &Mutex<PipelineStatsInner>,
    error_tx: &Sender<String>,
    stop: &AtomicBool,
) {
    let fail = |action: &str, err: &io::Error| {
        report_pipeline_error(
            error_tx,
            stop,
            "disk",
            format!("failed {action}: {}", write_error_text(err)),
        );
    };
    let mut flush = FlushTimer::new();
    loop {
        let chunk = match chunks.recv_timeout(FLUSH_INTERVAL) {
            Ok(chunk) => Some(chunk),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let started = Instant::now();
        let mut written = Ok(());
        if let Some(chunk) = &chunk {
            flush.wrote();
            written = writer.write_all(&chunk.buf[..chunk.len]);
        }
        if written.is_ok() && flush.is_due() {
            written = writer.flush();
        }
        if let Ok(mut stats) = stats.lock() {
            stats.record_disk_write_time(started.elapsed());
        }
        if let Err(err) = written {
            fail("writing raw data", &err);
            return;
        }
        if let Some(chunk) = chunk {
            count_chunk(&mut tally, &chunk.buf[..chunk.len], stats);
            let _ = free_buffers.send(chunk.buf);
        }
    }

    let started = Instant::now();
    let flushed = writer.flush();
    if let Ok(mut stats) = stats.lock() {
        stats.record_disk_write_time(started.elapsed());
        stats.recording_closed = flushed.is_ok();
    }
    if let Err(err) = flushed {
        fail("flushing output file", &err);
    }
}

/// Counts what is in a chunk. A bug in the counter must not end a recording,
/// so after a panic the preview takes over the counting again.
pub(super) fn count_chunk(
    tally: &mut Option<Box<dyn StreamTally>>,
    bytes: &[u8],
    stats: &Mutex<PipelineStatsInner>,
) {
    let Some(counter) = tally.as_mut() else {
        return;
    };
    let delta = catch_unwind(AssertUnwindSafe(|| counter.feed(bytes)));
    if delta.is_err() {
        *tally = None;
    }
    if let Ok(mut stats) = stats.lock() {
        match delta {
            Ok(delta) => stats.record_tally(Instant::now(), delta),
            Err(_) => stats.tallied = false,
        }
    }
}

pub(super) fn already_exists_hint(path: &Path, err: CameraError) -> CameraError {
    match err {
        CameraError::Io(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            CameraError::Config(format!(
                "{} already exists. Choose another name, so that nothing is overwritten",
                path.display()
            ))
        }
        err => err,
    }
}
