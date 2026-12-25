use std::{
    fs::{File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use crossbeam_channel::{
    select, Receiver, RecvTimeoutError, SendTimeoutError, Sender, TryRecvError, TrySendError,
};

use super::{
    stats::{record_source_loss, PipelineStatsInner, SourceLossPoll},
    telemetry::{record_applied_configuration, SensorMonitoringState},
    CameraSettingsUpdate, BUF_SIZE,
};
use crate::{
    camera::{PacketStreamCamera, PacketStreamReader},
    config::CameraConfig,
    metadata::RecordingMetadata,
    CameraError, Result,
};

/// How long the stream loop waits for a free raw buffer before rechecking the
/// stop flag and the control queue.
pub(super) const POOL_WAIT_WINDOW: Duration = Duration::from_millis(10);
/// Slice the stream loop parks on the buffer pool between transport service
/// calls while the pool is empty.
pub(super) const POOL_WAIT_SERVICE_SLICE: Duration = Duration::from_millis(1);
/// How long the post-stop drain waits for a raw buffer to move data the reader
/// already received into. Generous on purpose: this runs once per recording and
/// the alternative is losing the recording's tail.
pub(super) const STOP_DRAIN_POOL_WAIT: Duration = Duration::from_millis(200);
/// Hard bounds on the post-stop drain. The camera is not guaranteed to have
/// stopped streaming yet (the control thread stops it on its own tick), so a
/// reader that keeps re-arming its transfers can keep producing packets. The
/// drain exists to flush what the host already held, not to keep recording, so
/// it must terminate on its own.
pub(super) const STOP_DRAIN_DEADLINE: Duration = Duration::from_millis(500);
/// Packet cap for the same reason. Comfortably above any reader's in-flight
/// plus buffered transfer count (EVK4: 8 queued + 8 spare).
pub(super) const STOP_DRAIN_MAX_PACKETS: u64 = 64;

pub(super) type UsbBuffer = Box<[u8; BUF_SIZE]>;

pub(super) struct DiskChunk {
    pub(super) buf: UsbBuffer,
    pub(super) len: usize,
}

pub(super) struct PreviewChunk {
    pub(super) buf: UsbBuffer,
    pub(super) len: usize,
}

/// Waits without a timer while capture is idle. Shutdown drains packets already
/// queued for preview; producer disconnection handles EOF and upstream errors.
pub(super) fn receive_preview_chunk(
    packets: &Receiver<PreviewChunk>,
    shutdown: &Receiver<()>,
    shutdown_requested: &mut bool,
) -> Option<PreviewChunk> {
    if *shutdown_requested {
        return packets.try_recv().ok();
    }
    select! {
        recv(packets) -> packet => packet.ok(),
        recv(shutdown) -> _ => {
            *shutdown_requested = true;
            packets.try_recv().ok()
        }
    }
}

/// The stream thread's packet source. Inline mode owns the camera and pumps
/// runtime reconfiguration between reads; split mode reads from a detached
/// stream reader while a dedicated control thread owns the camera, so
/// reconfiguration never pauses stream reads.
pub(super) trait StreamWorker: Send {
    fn start(&mut self) -> std::result::Result<(), String>;
    fn poll_control(&mut self, error_tx: &Sender<String>);
    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize>;
    /// Keeps the transport serviced while the loop has no buffer to read into.
    /// See [`PacketStreamReader::service`].
    fn service(&mut self, budget: Duration);
    /// Drains data the reader already received once the loop has stopped.
    /// See [`PacketStreamReader::take_buffered_packet`].
    fn take_buffered_packet(&mut self, buf: &mut [u8]) -> Result<usize>;
    /// The driver's loss count when this worker owns the camera. In split mode
    /// the control thread reports it instead.
    fn dropped_packets(&mut self) -> Option<u64> {
        None
    }
    fn finish(&mut self) -> std::result::Result<(), String>;
}

pub(super) struct InlineCameraWorker<C: PacketStreamCamera> {
    pub(super) camera: C,
    pub(super) initial_config: CameraConfig,
    pub(super) settings_rx: Receiver<CameraConfig>,
    pub(super) tracked_settings_rx: Receiver<CameraSettingsUpdate>,
    pub(super) monitoring_state: Arc<Mutex<Option<SensorMonitoringState>>>,
    pub(super) configuration_generation_counter: Arc<AtomicU64>,
}

impl<C: PacketStreamCamera> StreamWorker for InlineCameraWorker<C> {
    fn start(&mut self) -> std::result::Result<(), String> {
        self.camera
            .configure(&self.initial_config)
            .map_err(|e| format!("initial camera configure failed: {e}"))?;
        record_applied_configuration(self.monitoring_state.as_ref(), 0);
        self.camera
            .start_streaming()
            .map_err(|e| format!("camera start_streaming failed: {e}"))
    }

    fn poll_control(&mut self, error_tx: &Sender<String>) {
        while let Ok(update) = self.tracked_settings_rx.try_recv() {
            match self.camera.configure(&update.config) {
                Ok(()) => {
                    record_applied_configuration(self.monitoring_state.as_ref(), update.generation)
                }
                Err(e) => {
                    let _ = error_tx.try_send(format!("usb: runtime reconfigure failed: {e}"));
                }
            }
        }
        while let Ok(config) = self.settings_rx.try_recv() {
            match self.camera.configure(&config) {
                Ok(()) => {
                    let generation = self
                        .configuration_generation_counter
                        .fetch_add(1, Ordering::Relaxed)
                        .wrapping_add(1);
                    record_applied_configuration(self.monitoring_state.as_ref(), generation);
                }
                Err(e) => {
                    let _ = error_tx.try_send(format!("usb: runtime reconfigure failed: {e}"));
                }
            }
        }
    }

    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.camera.read_packet(buf)
    }

    // Inline cameras read synchronously: nothing is queued in the transport
    // that could go stale while the pipeline waits for a buffer.
    fn service(&mut self, _budget: Duration) {}

    fn take_buffered_packet(&mut self, _buf: &mut [u8]) -> Result<usize> {
        Ok(0)
    }

    fn dropped_packets(&mut self) -> Option<u64> {
        self.camera.dropped_packets()
    }

    fn finish(&mut self) -> std::result::Result<(), String> {
        self.camera
            .stop_streaming()
            .map_err(|e| format!("camera stop_streaming failed: {e}"))
    }
}

pub(super) struct SplitStreamWorker {
    pub(super) reader: Box<dyn PacketStreamReader>,
}

impl StreamWorker for SplitStreamWorker {
    fn start(&mut self) -> std::result::Result<(), String> {
        Ok(())
    }

    fn poll_control(&mut self, _error_tx: &Sender<String>) {}

    fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.reader.read_packet(buf)
    }

    fn service(&mut self, budget: Duration) {
        self.reader.service(budget);
    }

    fn take_buffered_packet(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.reader.take_buffered_packet(buf)
    }

    fn finish(&mut self) -> std::result::Result<(), String> {
        Ok(())
    }
}

pub(super) enum RawBufferWait {
    Buffer(UsbBuffer),
    Timeout,
    Disconnected,
}

/// Takes a free raw buffer, keeping the transport serviced while none is
/// available.
///
/// The buffer pool is the pipeline's backpressure: while it is empty the
/// recording path cannot accept data. Blocking here without servicing the
/// transport would let its queued transfers go stale, so the device endpoint
/// runs dry and the camera FIFO overflows — turning a short downstream hiccup
/// into a much longer, unrecoverable gap. Every wait is recorded, because a
/// recording that hit this path may be incomplete.
pub(super) fn acquire_raw_buffer(
    worker: &mut dyn StreamWorker,
    stop: &AtomicBool,
    stats: &Mutex<PipelineStatsInner>,
    pool_rx: &Receiver<UsbBuffer>,
) -> RawBufferWait {
    match pool_rx.try_recv() {
        Ok(buf) => return RawBufferWait::Buffer(buf),
        Err(TryRecvError::Disconnected) => return RawBufferWait::Disconnected,
        Err(TryRecvError::Empty) => {}
    }

    let started = Instant::now();
    let outcome = loop {
        // Zero budget: reap and re-arm whatever the transport already
        // completed without blocking, then park on the pool for a slice.
        worker.service(Duration::ZERO);
        match pool_rx.recv_timeout(POOL_WAIT_SERVICE_SLICE) {
            Ok(buf) => break RawBufferWait::Buffer(buf),
            Err(RecvTimeoutError::Disconnected) => break RawBufferWait::Disconnected,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if stop.load(Ordering::Relaxed) || started.elapsed() >= POOL_WAIT_WINDOW {
            break RawBufferWait::Timeout;
        }
    };
    if let Ok(mut s) = stats.lock() {
        s.record_raw_pool_starvation(started.elapsed());
    }
    outcome
}

/// Moves packets the reader already received into the recording after the
/// stream loop stopped.
///
/// The transport keeps several transfers in flight, so at stop time the host
/// usually already holds data the device sent. Tearing the reader down without
/// draining it truncates the tail of every recording.
pub(super) fn drain_reader_after_stop(
    worker: &mut dyn StreamWorker,
    stats: &Mutex<PipelineStatsInner>,
    pool_rx: &Receiver<UsbBuffer>,
    pool_return_tx: &Sender<UsbBuffer>,
    disk_tx: &Sender<DiskChunk>,
) {
    let deadline = Instant::now() + STOP_DRAIN_DEADLINE;
    let mut drained = 0_u64;
    while drained < STOP_DRAIN_MAX_PACKETS && Instant::now() < deadline {
        let Ok(mut buf) = pool_rx.recv_timeout(STOP_DRAIN_POOL_WAIT) else {
            return;
        };
        let taken = worker.take_buffered_packet(&mut buf[..]);
        match taken {
            Ok(len) if len > 0 => {
                let disk_send_started = Instant::now();
                if disk_tx.send(DiskChunk { buf, len }).is_err() {
                    return;
                }
                drained += 1;
                if let Ok(mut s) = stats.lock() {
                    s.record_packet(Instant::now(), len as u64, 0);
                    s.record_stop_drain_packet();
                    s.record_disk_queue_depth(disk_tx.len());
                    s.record_disk_send_wait(disk_send_started.elapsed());
                }
            }
            _ => {
                let _ = pool_return_tx.send(buf);
                return;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_stream_loop(
    worker: &mut dyn StreamWorker,
    stop: &AtomicBool,
    stats: &Mutex<PipelineStatsInner>,
    error_tx: &Sender<String>,
    pool_rx: &Receiver<UsbBuffer>,
    pool_return_tx: &Sender<UsbBuffer>,
    preview_pool_rx: &Receiver<UsbBuffer>,
    preview_pool_return_tx: &Sender<UsbBuffer>,
    preview_tx: &Sender<PreviewChunk>,
    disk_tx: Option<&Sender<DiskChunk>>,
) {
    let mut loss_poll = SourceLossPoll::new();
    while !stop.load(Ordering::Relaxed) {
        worker.poll_control(error_tx);
        if loss_poll.is_due() {
            record_source_loss(stats, worker.dropped_packets());
        }

        let mut buf = match acquire_raw_buffer(worker, stop, stats, pool_rx) {
            RawBufferWait::Buffer(buf) => buf,
            RawBufferWait::Timeout => continue,
            RawBufferWait::Disconnected => break,
        };

        let len = match worker.read_packet(&mut buf[..]) {
            Ok(n) => n,
            Err(CameraError::Timeout(_)) => {
                let _ = pool_return_tx.send(buf);
                continue;
            }
            Err(CameraError::Eof) => {
                let _ = pool_return_tx.send(buf);
                stop.store(true, Ordering::Relaxed);
                break;
            }
            Err(e) => {
                report_pipeline_error(error_tx, stop, "usb", format!("stream read failed: {e}"));
                let _ = pool_return_tx.send(buf);
                break;
            }
        };

        if len == 0 {
            let _ = pool_return_tx.send(buf);
            continue;
        }

        if let Ok(mut s) = stats.lock() {
            let now = Instant::now();
            s.record_packet(now, len as u64, 0);
        }

        if !preview_tx.is_full() {
            match preview_pool_rx.try_recv() {
                Ok(mut preview_buf) => {
                    preview_buf[..len].copy_from_slice(&buf[..len]);
                    match preview_tx.try_send(PreviewChunk {
                        buf: preview_buf,
                        len,
                    }) {
                        Ok(()) => {
                            if let Ok(mut s) = stats.lock() {
                                s.record_preview_packet_queue_depth(preview_tx.len());
                            }
                        }
                        Err(TrySendError::Full(chunk)) | Err(TrySendError::Disconnected(chunk)) => {
                            if let Ok(mut s) = stats.lock() {
                                s.record_preview_packet_drop();
                            }
                            let _ = preview_pool_return_tx.try_send(chunk.buf);
                        }
                    }
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => {
                    if let Ok(mut s) = stats.lock() {
                        s.record_preview_packet_drop();
                    }
                }
            }
        } else if let Ok(mut s) = stats.lock() {
            s.record_preview_packet_drop();
        }

        if let Some(disk_tx) = disk_tx {
            let disk_send_started = Instant::now();
            match disk_tx.send_timeout(DiskChunk { buf, len }, Duration::from_millis(50)) {
                Ok(_) => {
                    if let Ok(mut s) = stats.lock() {
                        s.record_disk_send_wait(disk_send_started.elapsed());
                        s.record_disk_queue_depth(disk_tx.len());
                    }
                }
                Err(SendTimeoutError::Timeout(chunk)) => match disk_tx.send(chunk) {
                    Ok(_) => {
                        if let Ok(mut s) = stats.lock() {
                            s.record_disk_send_wait(disk_send_started.elapsed());
                            s.record_disk_queue_depth(disk_tx.len());
                        }
                    }
                    Err(e) => {
                        if let Ok(mut s) = stats.lock() {
                            s.record_disk_send_wait(disk_send_started.elapsed());
                        }
                        report_pipeline_error(
                            error_tx,
                            stop,
                            "usb",
                            format!("disk channel send failed: {e}"),
                        );
                        break;
                    }
                },
                Err(SendTimeoutError::Disconnected(chunk)) => {
                    if let Ok(mut s) = stats.lock() {
                        s.record_disk_send_wait(disk_send_started.elapsed());
                    }
                    let _ = pool_return_tx.send(chunk.buf);
                    report_pipeline_error(
                        error_tx,
                        stop,
                        "usb",
                        "disk channel disconnected".to_string(),
                    );
                    break;
                }
            }
        } else {
            let _ = pool_return_tx.send(buf);
        }
    }

    if let Some(disk_tx) = disk_tx {
        drain_reader_after_stop(worker, stats, pool_rx, pool_return_tx, disk_tx);
    }
}

pub(super) fn write_evt3_header_lines(
    mut writer: impl Write,
    width: u16,
    height: u16,
    metadata: Option<&RecordingMetadata>,
) -> Result<()> {
    writeln!(writer, "% format EVT3;width={};height={}", width, height)?;
    writeln!(writer, "% geometry {}x{}", width, height)?;
    writeln!(writer, "% evt 3.0")?;
    if let Some(metadata) = metadata {
        for line in metadata.to_header_lines() {
            writeln!(writer, "{line}")?;
        }
    }
    writeln!(writer, "% end")?;
    Ok(())
}

pub(super) fn prepare_output_writer(
    output_path: &Path,
    write_evt3_header: bool,
    width: u16,
    height: u16,
    disk_writer_buffer_bytes: usize,
    metadata: Option<&RecordingMetadata>,
) -> Result<BufWriter<File>> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output_path)?;
    let mut writer = BufWriter::with_capacity(disk_writer_buffer_bytes.max(1), file);
    if write_evt3_header {
        write_evt3_header_lines(&mut writer, width, height, metadata)?;
    }
    Ok(writer)
}

pub(super) fn recording_config_path(raw_path: &Path) -> Option<PathBuf> {
    let stem = raw_path.file_stem()?.to_string_lossy();
    let parent = raw_path.parent().unwrap_or_else(|| Path::new("."));
    Some(parent.join(format!("{stem}.toml")))
}

pub(super) fn report_pipeline_error(
    error_tx: &Sender<String>,
    stop: &AtomicBool,
    worker: &str,
    message: String,
) {
    let _ = error_tx.try_send(format!("{worker}: {message}"));
    stop.store(true, Ordering::Relaxed);
}
