//! Bounded decoded storage. Responses own their requested range; cache storage is
//! bounded independently of recording duration and of response lifetimes.
use std::{
    collections::VecDeque,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use augur_event_types::{CompactEvent, EventChunk, FetchError};

use super::*;

const EAGER_FILE_BYTES: u64 = 8 * 1024 * 1024;
const EAGER_ONLY_REPLAY_FILE_BYTES: u64 = 256 * 1024 * 1024;
const PAGE_EVENTS: usize = 16 * 1024;
const CACHE_EVENTS: usize = 512 * 1024;
const MAX_INDEX_ENTRIES: usize = 4096;

#[derive(Clone, Debug)]
pub struct DecodedEventData {
    storage: Storage,
}

#[derive(Clone, Debug)]
enum Storage {
    Eager(Arc<Vec<CdEvent>>),
    File(Arc<FileData>),
}

#[derive(Debug)]
struct FileData {
    len: usize,
    first: Option<CdEvent>,
    last: Option<CdEvent>,
    index: Vec<IndexEntry>,
    page_events: usize,
    state: Mutex<Cache>,
}

#[derive(Clone, Copy, Debug)]
struct IndexEntry {
    event: usize,
    timestamp: u64,
    byte: u64,
}

#[derive(Debug)]
struct Cache {
    backend: Backend,
    pages: VecDeque<(usize, Vec<CdEvent>)>,
    stats: DecodedReplayCacheStats,
}

/// Counters include opening/index reads and exclude caller-owned range results.
#[derive(Clone, Copy, Debug, Default)]
pub struct DecodedReplayCacheStats {
    pub resident_events: usize,
    pub resident_bytes: usize,
    pub capacity_bytes: usize,
    pub cache_hits: u64,
    pub chunk_reads: u64,
    pub source_read_calls: u64,
    pub source_read_bytes: u64,
    pub index_entries: usize,
}

#[derive(Debug)]
enum Backend {
    Fixed {
        reader: BufReader<CountedFile>,
        offset: u64,
        npy: bool,
        encoded_scratch: Vec<u8>,
    },
    Csv {
        reader: BufReader<CountedFile>,
        index: Vec<IndexEntry>,
        path: PathBuf,
    },
    #[cfg(feature = "hdf5")]
    Hdf5 {
        dataset: hdf5::Dataset,
        path: PathBuf,
        reads: u64,
        bytes: u64,
    },
    #[cfg(feature = "hdf5")]
    Hdf5Columnar {
        t: hdf5::Dataset,
        x: hdf5::Dataset,
        y: hdf5::Dataset,
        p: hdf5::Dataset,
        t_offset: i64,
        path: PathBuf,
        reads: u64,
        bytes: u64,
    },
}

#[derive(Debug)]
struct CountedFile {
    file: File,
    reads: u64,
    bytes: u64,
}

impl Read for CountedFile {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        self.reads += 1;
        let n = self.file.read(out)?;
        self.bytes += n as u64;
        Ok(n)
    }
}

impl Seek for CountedFile {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(position)
    }
}

impl From<Arc<Vec<CdEvent>>> for DecodedEventData {
    fn from(events: Arc<Vec<CdEvent>>) -> Self {
        Self {
            storage: Storage::Eager(events),
        }
    }
}

impl From<Vec<CdEvent>> for DecodedEventData {
    fn from(events: Vec<CdEvent>) -> Self {
        Arc::new(events).into()
    }
}

impl DecodedEventData {
    pub fn len(&self) -> usize {
        match &self.storage {
            Storage::Eager(events) => events.len(),
            Storage::File(data) => data.len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_file_backed(&self) -> bool {
        matches!(self.storage, Storage::File(_))
    }

    pub fn first(&self) -> Option<CdEvent> {
        match &self.storage {
            Storage::Eager(events) => events.first().copied(),
            Storage::File(data) => data.first,
        }
    }

    pub fn last(&self) -> Option<CdEvent> {
        match &self.storage {
            Storage::Eager(events) => events.last().copied(),
            Storage::File(data) => data.last,
        }
    }

    /// The position of the first event at or after `timestamp_us`.
    pub(crate) fn first_index_at(&self, timestamp_us: u64) -> Result<usize> {
        self.partition_timestamp(timestamp_us, false, &AtomicBool::new(false))
    }

    pub fn event_at(&self, index: usize) -> Result<Option<CdEvent>> {
        if index >= self.len() {
            return Ok(None);
        }
        let mut result = None;
        self.visit(index, index + 1, &AtomicBool::new(false), |events| {
            result = events.first().copied()
        })?;
        Ok(result)
    }

    pub fn read_events(&self, start: usize, end: usize) -> Result<Vec<CdEvent>> {
        self.read_events_with_cancel(start, end, &AtomicBool::new(false))
    }

    pub fn read_events_with_cancel(
        &self,
        start: usize,
        end: usize,
        cancelled: &AtomicBool,
    ) -> Result<Vec<CdEvent>> {
        if start > end || end > self.len() {
            return Err(CameraError::Config(
                "decoded replay event range exceeds the recording".into(),
            ));
        }
        let mut events = Vec::new();
        self.visit(start, end, cancelled, |chunk| {
            events.extend_from_slice(chunk)
        })?;
        Ok(events)
    }

    /// Resident decoded cache and source I/O, excluding OS and HDF5 caches.
    pub fn cache_stats(&self) -> DecodedReplayCacheStats {
        match &self.storage {
            Storage::Eager(events) => DecodedReplayCacheStats {
                resident_events: events.len(),
                resident_bytes: events.len() * std::mem::size_of::<CdEvent>(),
                capacity_bytes: events.len() * std::mem::size_of::<CdEvent>(),
                ..Default::default()
            },
            Storage::File(data) => {
                let state = data
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut stats = state.stats;
                (stats.source_read_calls, stats.source_read_bytes) = state.backend.io_stats();
                stats.index_entries = data.index.len();
                stats
            }
        }
    }

    pub(crate) fn visit_events(
        &self,
        start: usize,
        end: usize,
        consume: impl FnMut(&[CdEvent]),
    ) -> Result<()> {
        self.visit(start, end, &AtomicBool::new(false), consume)
    }

    fn visit(
        &self,
        start: usize,
        end: usize,
        cancelled: &AtomicBool,
        mut consume: impl FnMut(&[CdEvent]),
    ) -> Result<()> {
        check_cancel(cancelled)?;
        match &self.storage {
            Storage::Eager(events) => {
                for chunk in events[start..end].chunks(PAGE_EVENTS) {
                    check_cancel(cancelled)?;
                    consume(chunk);
                }
            }
            Storage::File(data) => {
                let mut cursor = start;
                while cursor < end {
                    check_cancel(cancelled)?;
                    let page = cursor / data.page_events;
                    let page_start = page * data.page_events;
                    let mut state = data.state.lock().map_err(|_| {
                        CameraError::Config("decoded replay cache lock poisoned".into())
                    })?;
                    let cached = state.pages.iter().position(|(number, _)| *number == page);
                    let events = if let Some(position) = cached {
                        state.stats.cache_hits += 1;
                        state.pages.remove(position).expect("located cached page").1
                    } else {
                        let page_len = data.page_events.min(data.len - page_start);
                        while state.stats.resident_events + page_len > CACHE_EVENTS {
                            if let Some((_, removed)) = state.pages.pop_front() {
                                state.stats.resident_events -= removed.len();
                            } else {
                                break;
                            }
                        }
                        let events = state.backend.read_events(
                            page_start,
                            page_start + page_len,
                            cancelled,
                        )?;
                        state.stats.chunk_reads += 1;
                        state.stats.resident_events += events.len();
                        events
                    };
                    let take_end = end.min(page_start + events.len());
                    consume(&events[cursor - page_start..take_end - page_start]);
                    cursor = take_end;
                    state.pages.push_back((page, events));
                    state.stats.resident_bytes =
                        state.stats.resident_events * std::mem::size_of::<CdEvent>();
                }
            }
        }
        Ok(())
    }

    fn partition_timestamp(
        &self,
        timestamp: u64,
        inclusive: bool,
        cancelled: &AtomicBool,
    ) -> Result<usize> {
        let precedes = |value: u64| {
            if inclusive {
                value <= timestamp
            } else {
                value < timestamp
            }
        };
        match &self.storage {
            Storage::Eager(events) => Ok(events.partition_point(|event| precedes(event.timestamp))),
            Storage::File(data) => {
                let split = data
                    .index
                    .partition_point(|entry| precedes(entry.timestamp));
                let mut low = split.checked_sub(1).map_or(0, |i| data.index[i].event);
                let mut high = data
                    .index
                    .get(split)
                    .map_or(data.len, |entry| (entry.event + 1).min(data.len));
                // HDF5 index timestamps are bucket hints. Verify their bracket
                // against actual events before using it for an exact search.
                if (low > 0 && !precedes(self.event_at(low)?.expect("index within file").timestamp))
                    || (high < data.len
                        && precedes(
                            self.event_at(high - 1)?
                                .expect("index within file")
                                .timestamp,
                        ))
                {
                    low = 0;
                    high = data.len;
                }
                while low < high {
                    check_cancel(cancelled)?;
                    let middle = low + (high - low) / 2;
                    let event = self.event_at(middle)?.expect("search within file");
                    if precedes(event.timestamp) {
                        low = middle + 1;
                    } else {
                        high = middle;
                    }
                }
                Ok(low)
            }
        }
    }

    pub(super) fn fetch_range(
        &self,
        start_us: u64,
        end_us: u64,
        cancelled: &AtomicBool,
    ) -> std::result::Result<EventChunk, FetchError> {
        if cancelled.load(Ordering::Relaxed) {
            return Err(FetchError::Cancelled);
        }
        if start_us > end_us {
            return Err(FetchError::OutOfTimeline);
        }
        let map_error = |error: CameraError| {
            if cancelled.load(Ordering::Relaxed) {
                FetchError::Cancelled
            } else {
                match error {
                    CameraError::Io(error) => FetchError::Io(error),
                    other => FetchError::Decode(other.to_string()),
                }
            }
        };
        let start = self
            .partition_timestamp(start_us, false, cancelled)
            .map_err(map_error)?;
        let end = self
            .partition_timestamp(end_us, true, cancelled)
            .map_err(map_error)?;
        if start >= end {
            return Err(FetchError::OutOfTimeline);
        }
        let mut events = Vec::new();
        self.visit(start, end, cancelled, |chunk| {
            events.extend(chunk.iter().copied().map(CompactEvent::from))
        })
        .map_err(map_error)?;
        Ok(EventChunk {
            events,
            triggers: Vec::new(),
            start_us,
            end_us,
        })
    }
}

fn check_cancel(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(CameraError::Config(
            "decoded replay operation cancelled".into(),
        ))
    } else {
        Ok(())
    }
}

impl Backend {
    fn io_stats(&self) -> (u64, u64) {
        match self {
            Self::Fixed { reader, .. } | Self::Csv { reader, .. } => {
                (reader.get_ref().reads, reader.get_ref().bytes)
            }
            #[cfg(feature = "hdf5")]
            Self::Hdf5 { reads, bytes, .. } | Self::Hdf5Columnar { reads, bytes, .. } => {
                (*reads, *bytes)
            }
        }
    }

    fn probe_event(&mut self, index: usize, cancelled: &AtomicBool) -> Result<CdEvent> {
        check_cancel(cancelled)?;
        if let Self::Fixed {
            reader,
            offset,
            npy,
            ..
        } = self
        {
            let record_bytes = if *npy {
                NPY_RECORD_BYTES
            } else {
                PACKED_EVENT_RECORD_BYTES
            };
            // Random index probes do not benefit from prefetching 64 KiB. Seek
            // first to discard buffered bytes, then read only this record.
            reader.seek(SeekFrom::Start(
                *offset + index as u64 * record_bytes as u64,
            ))?;
            let mut record = [0_u8; NPY_RECORD_BYTES];
            reader.get_mut().read_exact(&mut record[..record_bytes])?;
            return if *npy {
                decode_npy_record(&record)
            } else {
                Ok(decode_packed_event(&record))
            };
        }
        Ok(self.read_events(index, index + 1, cancelled)?[0])
    }

    fn read_events(
        &mut self,
        start: usize,
        end: usize,
        cancelled: &AtomicBool,
    ) -> Result<Vec<CdEvent>> {
        check_cancel(cancelled)?;
        let mut events = Vec::with_capacity(end - start);
        match self {
            Self::Fixed {
                reader,
                offset,
                npy,
                encoded_scratch,
            } => {
                let record_bytes = if *npy {
                    NPY_RECORD_BYTES
                } else {
                    PACKED_EVENT_RECORD_BYTES
                };
                let target = *offset + start as u64 * record_bytes as u64;
                if reader.stream_position()? != target {
                    reader.seek(SeekFrom::Start(target))?;
                }
                let byte_count = (end - start) * record_bytes;
                if encoded_scratch.len() < byte_count {
                    encoded_scratch.resize(byte_count, 0);
                }
                reader.read_exact(&mut encoded_scratch[..byte_count])?;
                check_cancel(cancelled)?;
                for record in encoded_scratch[..byte_count].chunks_exact(record_bytes) {
                    let event = if *npy {
                        decode_npy_record(record)?
                    } else {
                        decode_packed_event(record)
                    };
                    events.push(event);
                }
            }
            Self::Csv {
                reader,
                index,
                path,
            } => {
                let entry = index[index
                    .partition_point(|entry| entry.event <= start)
                    .saturating_sub(1)];
                reader.seek(SeekFrom::Start(entry.byte))?;
                let mut event_index = entry.event;
                let mut line = String::new();
                while event_index < end {
                    check_cancel(cancelled)?;
                    line.clear();
                    if read_csv_line(reader, &mut line)? == 0 {
                        return Err(CameraError::Config(
                            "csv replay ended before indexed event".into(),
                        ));
                    }
                    if let Some(event) = parse_csv_line(&line, event_index + 1, path)? {
                        if event_index >= start {
                            events.push(event);
                        }
                        event_index += 1;
                    }
                }
            }
            #[cfg(feature = "hdf5")]
            Self::Hdf5 {
                dataset,
                path,
                reads,
                bytes,
            } => {
                let raw = dataset
                    .read_slice_1d::<RawHdf5CdEvent, _>(start..end)
                    .map_err(|error| {
                        CameraError::Config(format!(
                            "hdf5 replay file {} failed to read CD/events (compressed input needs its filter in HDF5_PLUGIN_PATH): {error}",
                            path.display()
                        ))
                    })?;
                *reads += 1;
                *bytes += (raw.len() * std::mem::size_of::<RawHdf5CdEvent>()) as u64;
                for event in raw {
                    events.push(decode_hdf5_event(event, path)?);
                }
            }
            #[cfg(feature = "hdf5")]
            Self::Hdf5Columnar {
                t,
                x,
                y,
                p,
                t_offset,
                path,
                reads,
                bytes,
            } => {
                let ts = t.read_slice_1d::<i64, _>(start..end).map_err(|error| {
                    CameraError::Config(format!(
                        "hdf5 replay file {} failed to read events/t: {error}",
                        path.display()
                    ))
                })?;
                let xs = x.read_slice_1d::<u16, _>(start..end).map_err(|error| {
                    CameraError::Config(format!(
                        "hdf5 replay file {} failed to read events/x: {error}",
                        path.display()
                    ))
                })?;
                let ys = y.read_slice_1d::<u16, _>(start..end).map_err(|error| {
                    CameraError::Config(format!(
                        "hdf5 replay file {} failed to read events/y: {error}",
                        path.display()
                    ))
                })?;
                let ps = p.read_slice_1d::<i8, _>(start..end).map_err(|error| {
                    CameraError::Config(format!(
                        "hdf5 replay file {} failed to read events/p: {error}",
                        path.display()
                    ))
                })?;
                *reads += 4;
                *bytes += (ts.len() * std::mem::size_of::<i64>()
                    + xs.len() * std::mem::size_of::<u16>()
                    + ys.len() * std::mem::size_of::<u16>()
                    + ps.len() * std::mem::size_of::<i8>()) as u64;
                for (((raw_t, raw_x), raw_y), raw_p) in ts.into_iter().zip(xs).zip(ys).zip(ps) {
                    let shifted = i128::from(raw_t) + i128::from(*t_offset);
                    let timestamp = u64::try_from(shifted).map_err(|_| {
                        CameraError::Config(format!(
                            "hdf5 replay file {} contains negative shifted timestamp {shifted}",
                            path.display()
                        ))
                    })?;
                    events.push(CdEvent {
                        x: raw_x,
                        y: raw_y,
                        polarity: raw_p > 0,
                        timestamp,
                    });
                }
            }
        }
        if events
            .windows(2)
            .any(|pair| pair[0].timestamp > pair[1].timestamp)
        {
            return Err(CameraError::Config(
                "decoded replay timestamps must be in nondecreasing order".into(),
            ));
        }
        Ok(events)
    }
}

fn validate_chunk_boundary(previous: Option<CdEvent>, next: Option<CdEvent>) -> Result<()> {
    if previous
        .zip(next)
        .is_some_and(|(previous, next)| previous.timestamp > next.timestamp)
    {
        return Err(CameraError::Config(
            "decoded replay timestamps must be in nondecreasing order".into(),
        ));
    }
    Ok(())
}

fn decode_npy_record(record: &[u8]) -> Result<CdEvent> {
    Ok(CdEvent {
        x: u16::from_le_bytes([record[0], record[1]]),
        y: u16::from_le_bytes([record[2], record[3]]),
        polarity: i16::from_le_bytes([record[4], record[5]]) > 0,
        timestamp: u64::try_from(i64::from_le_bytes(
            record[8..16].try_into().expect("timestamp bytes"),
        ))
        .map_err(|_| CameraError::Config("npy replay contains a negative timestamp".into()))?,
    })
}

fn read_csv_line(reader: &mut impl BufRead, line: &mut String) -> Result<usize> {
    const MAX_LINE_BYTES: u64 = 1024 * 1024;
    let read = reader.take(MAX_LINE_BYTES + 1).read_line(line)?;
    if read as u64 > MAX_LINE_BYTES {
        return Err(CameraError::Config("csv replay line exceeds 1 MiB".into()));
    }
    Ok(read)
}

fn parse_csv_line(line: &str, line_number: usize, path: &Path) -> Result<Option<CdEvent>> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('%') {
        return Ok(None);
    }
    let mut fields = line.split(',');
    let event = CdEvent {
        x: parse_csv_u16(fields.next(), "x", line_number, path)?,
        y: parse_csv_u16(fields.next(), "y", line_number, path)?,
        polarity: parse_csv_i16(fields.next(), "polarity", line_number, path)? > 0,
        timestamp: parse_csv_u64(fields.next(), "timestamp", line_number, path)?,
    };
    if fields.next().is_some() {
        return Err(CameraError::Config(format!(
            "csv replay file {} line {line_number} has more than 4 columns",
            path.display()
        )));
    }
    Ok(Some(event))
}

pub(super) fn open(path: &Path, cancelled: &AtomicBool) -> Result<(DecodedEventData, u16, u16)> {
    open_with_limit(path, cancelled, EAGER_FILE_BYTES)
}

fn open_with_limit(
    path: &Path,
    cancelled: &AtomicBool,
    eager_bytes: u64,
) -> Result<(DecodedEventData, u16, u16)> {
    open_with_limits(path, cancelled, eager_bytes, EAGER_ONLY_REPLAY_FILE_BYTES)
}

fn open_with_limits(
    path: &Path,
    cancelled: &AtomicBool,
    eager_bytes: u64,
    eager_only_file_bytes: u64,
) -> Result<(DecodedEventData, u16, u16)> {
    check_cancel(cancelled)?;
    let extension = replay_extension(path)?;
    #[cfg(feature = "hdf5")]
    if matches!(extension.as_str(), "h5" | "hdf5") {
        return open_hdf5(path, cancelled, eager_bytes);
    }
    #[cfg(not(feature = "hdf5"))]
    if matches!(extension.as_str(), "h5" | "hdf5") {
        return Err(CameraError::Config(
            "HDF5 replay support is not compiled in; rebuild with `--features hdf5`".into(),
        ));
    }
    if matches!(extension.as_str(), "dat" | "es" | "aedat4") {
        let size = path.metadata()?.len();
        if size > eager_only_file_bytes {
            return Err(CameraError::Config(format!(
                "{} replay file {} is {size} bytes, exceeding the eager replay limit of {eager_only_file_bytes} bytes (256 MiB in production); use a smaller or chunked input file until streaming replay is available",
                extension.to_ascii_uppercase(),
                path.display()
            )));
        }
    }
    match extension.as_str() {
        "dat" => {
            let (events, width, height) = crate::formats::dat::parse_dat(path, cancelled)?;
            return Ok((events.into(), width, height));
        }
        "es" => {
            let (events, width, height) = crate::formats::es::parse_es(path, cancelled)?;
            return Ok((events.into(), width, height));
        }
        "aedat4" => {
            let (events, width, height) = crate::formats::aedat4::parse_aedat4(path, cancelled)?;
            return Ok((events.into(), width, height));
        }
        _ => {}
    }
    let size = path.metadata()?.len();
    if size <= eager_bytes {
        let (events, width, height) = match extension.as_str() {
            "csv" => parse_csv(path)?,
            "bin" => parse_bin(path)?,
            "npy" => parse_npy(path)?,
            ext => {
                return Err(CameraError::Config(format!(
                    "unsupported decoded replay extension: .{ext}"
                )))
            }
        };
        check_cancel(cancelled)?;
        return Ok((events.into(), width, height));
    }
    if extension == "csv" {
        return open_csv(path, cancelled);
    }
    open_fixed(path, &extension, cancelled)
}

fn file_reader(path: &Path) -> Result<BufReader<CountedFile>> {
    Ok(BufReader::with_capacity(
        FILE_READ_BUFFER_BYTES,
        CountedFile {
            file: File::open(path)?,
            reads: 0,
            bytes: 0,
        },
    ))
}

fn finish_open(
    backend: Backend,
    len: usize,
    first: Option<CdEvent>,
    last: Option<CdEvent>,
    index: Vec<IndexEntry>,
    page_events: usize,
) -> DecodedEventData {
    DecodedEventData {
        storage: Storage::File(Arc::new(FileData {
            len,
            first,
            last,
            index,
            page_events,
            state: Mutex::new(Cache {
                backend,
                pages: VecDeque::new(),
                stats: DecodedReplayCacheStats {
                    capacity_bytes: CACHE_EVENTS * std::mem::size_of::<CdEvent>(),
                    ..Default::default()
                },
            }),
        })),
    }
}

fn open_fixed(
    path: &Path,
    extension: &str,
    cancelled: &AtomicBool,
) -> Result<(DecodedEventData, u16, u16)> {
    let mut reader = file_reader(path)?;
    let size = reader.get_ref().file.metadata()?.len();
    let (len, offset, mut geometry, npy) = match extension {
        "bin" => {
            let (count, width, height) = read_bin_layout(path, &mut reader, size)?;
            (count, BIN_HEADER_BYTES as u64, (width, height), false)
        }
        "npy" => {
            let (count, offset) = read_npy_layout(path, &mut reader, size)?;
            (count, offset, (1, 1), true)
        }
        ext => {
            return Err(CameraError::Config(format!(
                "unsupported decoded replay extension: .{ext}"
            )))
        }
    };
    let mut backend = Backend::Fixed {
        reader,
        offset,
        npy,
        encoded_scratch: Vec::new(),
    };
    let stride = len.div_ceil(MAX_INDEX_ENTRIES).max(PAGE_EVENTS);
    let mut index = Vec::new();
    let mut first = None;
    let mut last: Option<CdEvent> = None;
    if npy {
        // NPY has no geometry header. Scan with bounded storage to retain exact
        // geometry inference and reject negative timestamps anywhere in input.
        let mut max_x = 0_u32;
        let mut max_y = 0_u32;
        for start in (0..len).step_by(PAGE_EVENTS) {
            let events = backend.read_events(start, (start + PAGE_EVENTS).min(len), cancelled)?;
            validate_chunk_boundary(last, events.first().copied())?;
            for (local, event) in events.into_iter().enumerate() {
                let position = start + local;
                if position.is_multiple_of(stride) {
                    index.push(IndexEntry {
                        event: position,
                        timestamp: event.timestamp,
                        byte: 0,
                    });
                }
                first.get_or_insert(event);
                last = Some(event);
                max_x = max_x.max(event.x as u32);
                max_y = max_y.max(event.y as u32);
            }
        }
        geometry = (
            parse_geometry_u16("width", max_x.saturating_add(1).max(1), path)?,
            parse_geometry_u16("height", max_y.saturating_add(1).max(1), path)?,
        );
    } else {
        for position in (0..len).step_by(stride) {
            check_cancel(cancelled)?;
            let event = backend.probe_event(position, cancelled)?;
            first.get_or_insert(event);
            index.push(IndexEntry {
                event: position,
                timestamp: event.timestamp,
                byte: 0,
            });
        }
        if len > 0 {
            last = Some(backend.probe_event(len - 1, cancelled)?);
        }
    }
    if index
        .windows(2)
        .any(|pair| pair[0].timestamp > pair[1].timestamp)
    {
        return Err(CameraError::Config(
            "decoded replay timestamps must be in nondecreasing order".into(),
        ));
    }
    Ok((
        finish_open(backend, len, first, last, index, PAGE_EVENTS),
        geometry.0,
        geometry.1,
    ))
}

fn open_csv(path: &Path, cancelled: &AtomicBool) -> Result<(DecodedEventData, u16, u16)> {
    let mut reader = file_reader(path)?;
    let mut geometry = None;
    let mut index = Vec::new();
    let mut stride = PAGE_EVENTS;
    let mut len: usize = 0;
    let mut first = None;
    let mut last: Option<CdEvent> = None;
    let mut line = String::new();
    let mut line_number = 0;
    let mut byte_position = 0_u64;
    loop {
        check_cancel(cancelled)?;
        let byte = byte_position;
        line.clear();
        let read = read_csv_line(&mut reader, &mut line)?;
        if read == 0 {
            break;
        }
        byte_position += read as u64;
        line_number += 1;
        if let Some(raw) = line.trim().strip_prefix("%geometry:") {
            geometry = Some(parse_csv_geometry(raw, path)?);
        }
        if let Some(event) = parse_csv_line(&line, line_number, path)? {
            if last.is_some_and(|last| last.timestamp > event.timestamp) {
                return Err(CameraError::Config(
                    "decoded replay timestamps must be in nondecreasing order".into(),
                ));
            }
            if len.is_multiple_of(stride) {
                index.push(IndexEntry {
                    event: len,
                    timestamp: event.timestamp,
                    byte,
                });
                if index.len() > MAX_INDEX_ENTRIES {
                    stride *= 2;
                    index.retain(|entry| entry.event.is_multiple_of(stride));
                }
            }
            first.get_or_insert(event);
            last = Some(event);
            len += 1;
        }
    }
    let (width, height) = geometry.ok_or_else(|| {
        CameraError::Config(format!(
            "csv replay file {} is missing the required %geometry:W,H header",
            path.display()
        ))
    })?;
    let backend = Backend::Csv {
        reader,
        index: index.clone(),
        path: path.to_owned(),
    };
    Ok((
        finish_open(backend, len, first, last, index, PAGE_EVENTS),
        width,
        height,
    ))
}

#[cfg(feature = "hdf5")]
#[derive(hdf5::H5Type, Clone)]
#[repr(C)]
struct Hdf5Index {
    id: u64,
    ts: i64,
}

#[cfg(feature = "hdf5")]
fn decode_hdf5_event(raw: RawHdf5CdEvent, path: &Path) -> Result<CdEvent> {
    Ok(CdEvent {
        x: raw.x,
        y: raw.y,
        polarity: raw.p > 0,
        timestamp: u64::try_from(raw.t).map_err(|_| {
            CameraError::Config(format!(
                "hdf5 replay file {} contains a negative timestamp {}",
                path.display(),
                raw.t
            ))
        })?,
    })
}

#[cfg(feature = "hdf5")]
fn parse_hdf5_columnar_dims(file: &hdf5::File) -> Option<(u32, u32)> {
    let read_pair = |container: &hdf5::Location| -> Option<(u32, u32)> {
        if let (Ok(w), Ok(h)) = (
            container.attr("width").and_then(|a| a.read_scalar::<u32>()),
            container
                .attr("height")
                .and_then(|a| a.read_scalar::<u32>()),
        ) {
            return Some((w, h));
        }
        None
    };
    read_pair(file).or_else(|| file.group("events").ok().and_then(|g| read_pair(&g)))
}

#[cfg(feature = "hdf5")]
fn read_hdf5_t_offset(file: &hdf5::File) -> i64 {
    if let Ok(ds) = file.dataset("t_offset") {
        if let Ok(val) = ds.read_scalar::<i64>() {
            return val;
        }
    }
    if let Ok(attr) = file.attr("t_offset") {
        if let Ok(val) = attr.read_scalar::<i64>() {
            return val;
        }
    }
    if let Ok(group) = file.group("events") {
        if let Ok(attr) = group.attr("t_offset") {
            if let Ok(val) = attr.read_scalar::<i64>() {
                return val;
            }
        }
    }
    0
}

#[cfg(feature = "hdf5")]
fn open_hdf5(
    path: &Path,
    cancelled: &AtomicBool,
    eager_bytes: u64,
) -> Result<(DecodedEventData, u16, u16)> {
    let file = hdf5::File::open(path).map_err(|error| {
        CameraError::Config(format!(
            "hdf5 replay file {} could not be opened: {error}",
            path.display()
        ))
    })?;
    let geometry = parse_hdf5_geometry(&file, path)?.or_else(|| parse_hdf5_columnar_dims(&file));
    let (mut backend, len, native_chunk, is_compound) =
        if let Ok(dataset) = file.dataset("CD/events") {
            if dataset.ndim() != 1 {
                return Err(CameraError::Config(
                    "hdf5 CD/events must be one dimensional".into(),
                ));
            }
            let len = dataset.size();
            let native_chunk = dataset
                .chunk()
                .and_then(|shape| shape.first().copied())
                .unwrap_or(PAGE_EVENTS);
            (
                Backend::Hdf5 {
                    dataset,
                    path: path.to_owned(),
                    reads: 0,
                    bytes: 0,
                },
                len,
                native_chunk,
                true,
            )
        } else if let (Ok(t), Ok(x), Ok(y), Ok(p)) = (
            file.dataset("events/t"),
            file.dataset("events/x"),
            file.dataset("events/y"),
            file.dataset("events/p"),
        ) {
            if t.ndim() != 1 || x.ndim() != 1 || y.ndim() != 1 || p.ndim() != 1 {
                return Err(CameraError::Config(format!(
                    "hdf5 replay file {} events/{{t,x,y,p}} datasets must be one dimensional",
                    path.display()
                )));
            }
            let len = t.size();
            if x.size() != len || y.size() != len || p.size() != len {
                return Err(CameraError::Config(format!(
                    "hdf5 replay file {} events/{{t,x,y,p}} datasets must have equal length",
                    path.display()
                )));
            }
            let native_chunk = t
                .chunk()
                .and_then(|shape| shape.first().copied())
                .unwrap_or(PAGE_EVENTS);
            let t_offset = read_hdf5_t_offset(&file);
            (
                Backend::Hdf5Columnar {
                    t,
                    x,
                    y,
                    p,
                    t_offset,
                    path: path.to_owned(),
                    reads: 0,
                    bytes: 0,
                },
                len,
                native_chunk,
                false,
            )
        } else {
            return Err(CameraError::Config(format!(
                "hdf5 replay file {} must contain either CD/events or events/{{t,x,y,p}}",
                path.display()
            )));
        };
    // Match compressed native chunks when they fit the decoded cache budget.
    let page_events = if native_chunk > 0 && native_chunk <= CACHE_EVENTS {
        PAGE_EVENTS
            .div_ceil(native_chunk)
            .saturating_mul(native_chunk)
            .min(CACHE_EVENTS)
    } else {
        PAGE_EVENTS
    };
    let eager = len as u64 <= eager_bytes / std::mem::size_of::<CdEvent>() as u64;
    let mut events = Vec::new();
    let mut first = None;
    let mut last: Option<CdEvent> = None;
    let mut max_x = 0_u32;
    let mut max_y = 0_u32;
    let mut index = Vec::new();
    let stride = len.div_ceil(MAX_INDEX_ENTRIES).max(page_events);
    if eager || geometry.is_none() {
        for start in (0..len).step_by(page_events) {
            let chunk = backend.read_events(start, (start + page_events).min(len), cancelled)?;
            validate_chunk_boundary(last, chunk.first().copied())?;
            for (local, event) in chunk.into_iter().enumerate() {
                if (start + local).is_multiple_of(stride) {
                    index.push(IndexEntry {
                        event: start + local,
                        timestamp: event.timestamp,
                        byte: 0,
                    });
                }
                first.get_or_insert(event);
                last = Some(event);
                max_x = max_x.max(event.x as u32);
                max_y = max_y.max(event.y as u32);
                if eager {
                    events.push(event);
                }
            }
        }
    } else {
        if len > 0 {
            first = Some(backend.probe_event(0, cancelled)?);
            last = Some(backend.probe_event(len - 1, cancelled)?);
        }
        if is_compound {
            if let Ok(indexes) = file.dataset("CD/indexes") {
                if indexes.ndim() != 1 {
                    return Err(CameraError::Config(
                        "hdf5 CD/indexes must be one dimensional".into(),
                    ));
                }
                let offset = match indexes.attr("offset") {
                    Ok(attr) => attr.read_scalar::<i64>().map_err(|error| {
                        CameraError::Config(format!("hdf5 index offset is unreadable: {error}"))
                    })?,
                    Err(_) => 0,
                };
                let index_stride = indexes.size().div_ceil(MAX_INDEX_ENTRIES).max(1);
                for position in (0..indexes.size()).step_by(index_stride) {
                    check_cancel(cancelled)?;
                    let raw = indexes
                        .read_slice_1d::<Hdf5Index, _>(position..position + 1)
                        .map_err(|error| {
                            CameraError::Config(format!("hdf5 CD/indexes read failed: {error}"))
                        })?;
                    let raw = &raw[0];
                    let timestamp = i128::from(raw.ts) - i128::from(offset);
                    if let (Ok(event), Ok(timestamp)) =
                        (usize::try_from(raw.id), u64::try_from(timestamp))
                    {
                        if event < len
                            && index.last().is_none_or(|entry: &IndexEntry| {
                                entry.event < event && entry.timestamp <= timestamp
                            })
                        {
                            index.push(IndexEntry {
                                event,
                                timestamp,
                                byte: 0,
                            });
                        }
                    }
                }
            }
        } else if let Ok(ms_to_idx) = file.dataset("ms_to_idx") {
            if ms_to_idx.ndim() == 1 && ms_to_idx.size() > 0 {
                let stride = ms_to_idx.size().div_ceil(MAX_INDEX_ENTRIES).max(1);
                for ms in (0..ms_to_idx.size()).step_by(stride) {
                    check_cancel(cancelled)?;
                    let raw = ms_to_idx
                        .read_slice_1d::<u64, _>(ms..ms + 1)
                        .map_err(|error| {
                            CameraError::Config(format!("hdf5 ms_to_idx read failed: {error}"))
                        })?;
                    let event = raw[0] as usize;
                    if event < len && index.last().is_none_or(|entry| entry.event < event) {
                        let timestamp = backend.probe_event(event, cancelled)?.timestamp;
                        if index
                            .last()
                            .is_none_or(|entry| entry.timestamp <= timestamp)
                        {
                            index.push(IndexEntry {
                                event,
                                timestamp,
                                byte: 0,
                            });
                        }
                    }
                }
            }
        }
        // Missing indexes remain fully usable: bounded binary search locates
        // timestamps directly in the dataset, without an eager whole-file read.
    }
    let width = parse_geometry_u16(
        "width",
        geometry.map_or_else(|| max_x.saturating_add(1).max(1), |g| g.0),
        path,
    )?;
    let height = parse_geometry_u16(
        "height",
        geometry.map_or_else(|| max_y.saturating_add(1).max(1), |g| g.1),
        path,
    )?;
    if eager {
        Ok((events.into(), width, height))
    } else {
        Ok((
            finish_open(backend, len, first, last, index, page_events),
            width,
            height,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{temp_path, write_bin, write_csv, write_npy};
    use super::*;

    fn events(count: usize) -> Vec<CdEvent> {
        (0..count)
            .map(|i| CdEvent {
                x: (i % 300) as u16,
                y: (i % 200) as u16,
                polarity: i % 2 == 0,
                timestamp: 9000 + (i / 3) as u64,
            })
            .collect()
    }

    fn force_open(path: &Path) -> DecodedEventData {
        open_with_limit(path, &AtomicBool::new(false), 0).unwrap().0
    }

    #[test]
    fn binary_numpy_and_csv_file_backing_match_all_events_and_exact_ranges() {
        let expected = events(PAGE_EVENTS * 3 + 5);
        for extension in ["bin", "npy", "csv"] {
            let path = temp_path(extension);
            match extension {
                "bin" => write_bin(&path, 320, 240, &expected),
                "npy" => write_npy(&path, &expected),
                _ => write_csv(&path, 320, 240, &expected),
            }
            let data = force_open(&path);
            assert!(data.is_file_backed());
            assert_eq!(data.first(), expected.first().copied());
            assert_eq!(data.last(), expected.last().copied());
            assert_eq!(data.read_events(0, data.len()).unwrap(), expected);
            for (start, end) in [
                (0, 1),
                (9000, 9000),
                (9001, 9002),
                (14460, 14462),
                (9000, 999_999),
                (999_998, 999_999),
                (9002, 9001),
            ] {
                let actual = data.fetch_range(start, end, &AtomicBool::new(false));
                let eager = DecodedEventData::from(expected.clone()).fetch_range(
                    start,
                    end,
                    &AtomicBool::new(false),
                );
                match (actual, eager) {
                    (Ok(actual), Ok(eager)) => {
                        assert_eq!(actual.events, eager.events, "{extension}: {start}..={end}")
                    }
                    (Err(FetchError::OutOfTimeline), Err(FetchError::OutOfTimeline)) => {}
                    other => panic!("range mismatch: {other:?}"),
                }
            }
            assert_eq!(data.event_at(data.len()).unwrap(), None);
            assert!(data.read_events(1, data.len() + 1).is_err());
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn small_files_retain_the_eager_path() {
        let path = temp_path("bin");
        write_bin(&path, 320, 240, &events(4));
        let (data, _, _) = open(&path, &AtomicBool::new(false)).unwrap();
        assert!(!data.is_file_backed());
        assert_eq!(data.cache_stats().resident_events, 4);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn file_backed_csv_and_npy_map_minus_one_polarity_to_off() {
        let csv_path = temp_path("csv");
        std::fs::write(
            &csv_path,
            "%geometry:16,16\n1,2,-1,100\n3,4,0,200\n5,6,1,300\n",
        )
        .unwrap();
        let csv_data = force_open(&csv_path);
        let loaded_csv = csv_data.read_events(0, 3).unwrap();
        assert!(!loaded_csv[0].polarity);
        assert!(!loaded_csv[1].polarity);
        assert!(loaded_csv[2].polarity);
        std::fs::remove_file(csv_path).unwrap();

        let npy_path = temp_path("npy");
        let raw_header = "{'descr': [('x', '<u2'), ('y', '<u2'), ('p', '<i2'), ('', '|V2'), ('t', '<i8')], 'fortran_order': False, 'shape': (3,), }";
        let mut header = raw_header.as_bytes().to_vec();
        let preamble_len = NPY_MAGIC.len() + 2 + 2;
        while !(preamble_len + header.len() + 1).is_multiple_of(16) {
            header.push(b' ');
        }
        header.push(b'\n');
        let mut bytes = Vec::new();
        bytes.extend_from_slice(NPY_MAGIC);
        bytes.push(1);
        bytes.push(0);
        bytes.extend_from_slice(&(header.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&header);
        for (x, y, p, t) in [
            (1_u16, 2_u16, -1_i16, 100_i64),
            (3, 4, 0, 200),
            (5, 6, 1, 300),
        ] {
            bytes.extend_from_slice(&x.to_le_bytes());
            bytes.extend_from_slice(&y.to_le_bytes());
            bytes.extend_from_slice(&p.to_le_bytes());
            bytes.extend_from_slice(&[0, 0]);
            bytes.extend_from_slice(&t.to_le_bytes());
        }
        std::fs::write(&npy_path, bytes).unwrap();
        let (npy_data, width, height) =
            open_with_limit(&npy_path, &AtomicBool::new(false), 0).unwrap();
        assert_eq!((width, height), (6, 7));
        let loaded_npy = npy_data.read_events(0, 3).unwrap();
        assert!(!loaded_npy[0].polarity);
        assert!(!loaded_npy[1].polarity);
        assert!(loaded_npy[2].polarity);
        std::fs::remove_file(npy_path).unwrap();
    }

    #[test]
    fn fixed_pages_use_one_bulk_read_and_reuse_bounded_encoded_storage() {
        let expected = events(PAGE_EVENTS * 2 + 3);
        for extension in ["bin", "npy"] {
            let path = temp_path(extension);
            if extension == "bin" {
                write_bin(&path, 320, 240, &expected);
            } else {
                write_npy(&path, &expected);
            }
            let data = force_open(&path);
            let before = data.cache_stats().source_read_calls;
            let mut first_scratch = None;
            for start in [0, PAGE_EVENTS] {
                assert_eq!(
                    data.read_events(start, start + PAGE_EVENTS).unwrap(),
                    expected[start..start + PAGE_EVENTS]
                );
                let Storage::File(file) = &data.storage else {
                    panic!("file-backed fixture")
                };
                let state = file.state.lock().unwrap();
                let Backend::Fixed {
                    encoded_scratch, ..
                } = &state.backend
                else {
                    panic!("fixed record storage")
                };
                assert!(encoded_scratch.len() <= PAGE_EVENTS * NPY_RECORD_BYTES);
                let pointer = encoded_scratch.as_ptr();
                assert_eq!(*first_scratch.get_or_insert(pointer), pointer);
            }
            assert_eq!(data.cache_stats().source_read_calls - before, 2);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn cache_eviction_is_bounded_and_rereads_evicted_pages() {
        let path = temp_path("bin");
        let expected = events(CACHE_EVENTS + PAGE_EVENTS * 2 + 3);
        write_bin(&path, 320, 240, &expected);
        let data = force_open(&path);
        let initial = data.cache_stats();
        assert_eq!(data.event_at(0).unwrap(), Some(expected[0]));
        assert_eq!(data.event_at(0).unwrap(), Some(expected[0]));
        assert!(data.cache_stats().cache_hits > initial.cache_hits);
        for start in (0..data.len()).step_by(PAGE_EVENTS) {
            assert_eq!(data.event_at(start).unwrap(), Some(expected[start]));
            let stats = data.cache_stats();
            assert!(stats.resident_events <= CACHE_EVENTS);
            assert!(stats.resident_bytes <= stats.capacity_bytes);
            assert!(stats.index_entries <= MAX_INDEX_ENTRIES);
        }
        let before = data.cache_stats();
        assert_eq!(data.event_at(0).unwrap(), Some(expected[0]));
        assert_eq!(data.cache_stats().chunk_reads, before.chunk_reads + 1);
        assert_eq!(
            data.read_events(PAGE_EVENTS - 1, PAGE_EVENTS + 2).unwrap(),
            expected[PAGE_EVENTS - 1..PAGE_EVENTS + 2]
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn file_backed_camera_stream_and_byte_seek_match_eager_packets() {
        let path = temp_path("bin");
        let expected = events(PAGE_EVENTS + 7);
        write_bin(&path, 320, 240, &expected);
        let data = force_open(&path);
        let (_, _, info, _) = DecodedEventFileCamera::open(&path).unwrap();
        let (mut camera, controls) =
            DecodedEventFileCamera::open_at(data, &info, 17 * PACKED_EVENT_RECORD_BYTES as u64 + 3)
                .unwrap();
        controls
            .speed_bits
            .store(0_f32.to_bits(), Ordering::Relaxed);
        let mut buffer = vec![0_u8; PACKED_EVENT_RECORD_BYTES * 127 + 3];
        let mut decoded = Vec::new();
        loop {
            match camera.read_packet(&mut buffer) {
                Ok(n) => decoded.extend(
                    buffer[..n]
                        .chunks_exact(PACKED_EVENT_RECORD_BYTES)
                        .map(decode_packed_event),
                ),
                Err(CameraError::Eof) => break,
                other => panic!("unexpected read: {other:?}"),
            }
        }
        assert_eq!(decoded, expected[17..]);
        assert_eq!(
            controls.bytes_read.load(Ordering::Relaxed),
            expected.len() as u64 * PACKED_EVENT_RECORD_BYTES as u64
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn cancellation_covers_open_fetch_and_cached_event_reads() {
        let path = temp_path("npy");
        write_npy(&path, &events(PAGE_EVENTS + 3));
        let cancelled = AtomicBool::new(true);
        assert!(open(&path, &cancelled)
            .unwrap_err()
            .to_string()
            .contains("cancelled"));
        let data = force_open(&path);
        assert!(matches!(
            data.fetch_range(0, u64::MAX, &cancelled),
            Err(FetchError::Cancelled)
        ));
        assert!(data
            .read_events_with_cancel(0, 1, &cancelled)
            .unwrap_err()
            .to_string()
            .contains("cancelled"));
        cancelled.store(false, Ordering::Relaxed);
        assert!(data.fetch_range(0, u64::MAX, &cancelled).is_ok());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn file_backed_empty_imports_have_no_events() {
        for extension in ["bin", "npy", "csv"] {
            let path = temp_path(extension);
            match extension {
                "bin" => write_bin(&path, 320, 240, &[]),
                "npy" => write_npy(&path, &[]),
                _ => write_csv(&path, 320, 240, &[]),
            }
            let data = force_open(&path);
            assert!(data.is_empty());
            assert!(data.first().is_none());
            assert!(data.last().is_none());
            assert!(data.read_events(0, 0).unwrap().is_empty());
            assert!(matches!(
                data.fetch_range(0, 10, &AtomicBool::new(false)),
                Err(FetchError::OutOfTimeline)
            ));
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn fixed_file_headers_and_truncations_fail_on_both_paths() {
        let path = temp_path("bin");
        write_bin(&path, 320, 240, &events(4));
        let valid = std::fs::read(&path).unwrap();
        let mut cases = Vec::new();
        let mut bad_magic = valid.clone();
        bad_magic[0] = 0;
        cases.push(bad_magic);
        let mut bad_version = valid.clone();
        bad_version[8..12].copy_from_slice(&2_u32.to_le_bytes());
        cases.push(bad_version);
        let mut bad_size = valid.clone();
        bad_size.pop();
        cases.push(bad_size);
        let mut too_many = valid.clone();
        too_many[20..28].copy_from_slice(&u64::MAX.to_le_bytes());
        cases.push(too_many);
        let mut overflow_geometry = valid.clone();
        overflow_geometry[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        cases.push(overflow_geometry);
        for bytes in cases {
            std::fs::write(&path, bytes).unwrap();
            let eager = open_with_limit(&path, &AtomicBool::new(false), u64::MAX)
                .unwrap_err()
                .to_string();
            let backed = open_with_limit(&path, &AtomicBool::new(false), 0)
                .unwrap_err()
                .to_string();
            assert_eq!(eager.split(" has ").next(), backed.split(" has ").next());
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn numpy_geometry_and_negative_timestamps_are_checked_during_scan() {
        let path = temp_path("npy");
        let mut input = events(10);
        input[9].x = 2000;
        input[9].y = 1000;
        write_npy(&path, &input);
        let (_, width, height) = open_with_limit(&path, &AtomicBool::new(false), 0).unwrap();
        assert_eq!((width, height), (2001, 1001));
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len();
        bytes[last - 8..].copy_from_slice(&(-1_i64).to_le_bytes());
        std::fs::write(&path, bytes).unwrap();
        for limit in [0, u64::MAX] {
            assert!(open_with_limit(&path, &AtomicBool::new(false), limit)
                .unwrap_err()
                .to_string()
                .contains("negative timestamp"));
        }
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(feature = "hdf5")]
    pub(super) fn hdf5_fixture(
        path: &Path,
        geometry: bool,
        indexed: bool,
        ecf: bool,
    ) -> Vec<CdEvent> {
        hdf5_fixture_count(path, geometry, indexed, ecf, PAGE_EVENTS * 3 + 17)
    }

    #[cfg(feature = "hdf5")]
    pub(super) fn hdf5_fixture_count(
        path: &Path,
        geometry: bool,
        indexed: bool,
        ecf: bool,
        count: usize,
    ) -> Vec<CdEvent> {
        use std::str::FromStr;
        let expected = events(count);
        let file = hdf5::File::create(path).unwrap();
        if geometry {
            file.new_attr::<VarLenUnicode>()
                .shape(())
                .create("geometry")
                .unwrap()
                .write_scalar(&VarLenUnicode::from_str("320x240").unwrap())
                .unwrap();
        }
        let group = file.create_group("CD").unwrap();
        let raw: Vec<_> = expected
            .iter()
            .map(|event| RawHdf5CdEvent {
                x: event.x,
                y: event.y,
                p: i16::from(event.polarity),
                t: event.timestamp as i64,
            })
            .collect();
        let builder = group.new_dataset_builder().with_data(&raw).chunk((4096,));
        let builder = if ecf {
            builder.add_filter(0x8ecf, &[])
        } else {
            builder.deflate(1)
        };
        builder.create("events").unwrap();
        if indexed {
            let offset = -8500_i64;
            let mut indexes = vec![Hdf5Index { id: 0, ts: -1 }, Hdf5Index { id: 0, ts: 0 }];
            indexes.extend((0..expected.len()).step_by(6000).map(|i| Hdf5Index {
                id: i as u64,
                ts: expected[i].timestamp as i64 + offset,
            }));
            let dataset = group
                .new_dataset_builder()
                .with_data(&indexes)
                .create("indexes")
                .unwrap();
            dataset
                .new_attr::<i64>()
                .shape(())
                .create("offset")
                .unwrap()
                .write_scalar(&offset)
                .unwrap();
        }
        expected
    }

    #[cfg(feature = "hdf5")]
    #[test]
    fn compressed_hdf5_with_offset_indexes_and_without_indexes_has_exact_ranges() {
        for (geometry, indexed) in [(true, true), (true, false), (false, false)] {
            let path = temp_path("h5");
            let expected = hdf5_fixture(&path, geometry, indexed, false);
            let data = force_open(&path);
            assert_eq!(data.read_events(0, data.len()).unwrap(), expected);
            assert!(data.cache_stats().resident_events <= CACHE_EVENTS);
            if indexed {
                assert!(data.cache_stats().index_entries > 0);
            }
            for start in [0, 9000, 9001, 11000, 14461, 24999, 999999] {
                let end = start + 7;
                let expected: Vec<_> = expected
                    .iter()
                    .copied()
                    .filter(|event| event.timestamp >= start && event.timestamp <= end)
                    .map(CompactEvent::from)
                    .collect();
                match data.fetch_range(start, end, &AtomicBool::new(false)) {
                    Ok(chunk) => assert_eq!(chunk.events, expected),
                    Err(FetchError::OutOfTimeline) => assert!(expected.is_empty()),
                    Err(error) => panic!("unexpected HDF5 failure: {error}"),
                }
            }
            std::fs::remove_file(path).unwrap();
        }
    }

    #[cfg(feature = "hdf5")]
    #[test]
    fn columnar_dsec_hdf5_with_t_offset_and_ms_to_idx_opens_and_seeks() {
        let path = temp_path("h5");
        let expected = events(PAGE_EVENTS * 2 + 13);
        let t_offset = 500_i64;
        let ts_raw: Vec<i64> = expected
            .iter()
            .map(|e| e.timestamp as i64 - t_offset)
            .collect();
        let xs: Vec<u16> = expected.iter().map(|e| e.x).collect();
        let ys: Vec<u16> = expected.iter().map(|e| e.y).collect();
        let ps: Vec<i8> = expected
            .iter()
            .map(|e| if e.polarity { 1 } else { -1 })
            .collect();

        let file = hdf5::File::create(&path).unwrap();
        file.new_attr::<u32>()
            .shape(())
            .create("width")
            .unwrap()
            .write_scalar(&320_u32)
            .unwrap();
        file.new_attr::<u32>()
            .shape(())
            .create("height")
            .unwrap()
            .write_scalar(&240_u32)
            .unwrap();
        file.new_dataset::<i64>()
            .shape(())
            .create("t_offset")
            .unwrap()
            .write_scalar(&t_offset)
            .unwrap();
        let group = file.create_group("events").unwrap();
        group
            .new_dataset_builder()
            .with_data(&ts_raw)
            .chunk((2048,))
            .deflate(1)
            .create("t")
            .unwrap();
        group
            .new_dataset_builder()
            .with_data(&xs)
            .chunk((2048,))
            .deflate(1)
            .create("x")
            .unwrap();
        group
            .new_dataset_builder()
            .with_data(&ys)
            .chunk((2048,))
            .deflate(1)
            .create("y")
            .unwrap();
        group
            .new_dataset_builder()
            .with_data(&ps)
            .chunk((2048,))
            .deflate(1)
            .create("p")
            .unwrap();
        let ms_to_idx: Vec<u64> = vec![0, (expected.len() / 2) as u64];
        file.new_dataset_builder()
            .with_data(&ms_to_idx)
            .create("ms_to_idx")
            .unwrap();
        drop(file);

        let (data, width, height) = open_with_limit(&path, &AtomicBool::new(false), 0).unwrap();
        assert_eq!((width, height), (320, 240));
        assert!(data.is_file_backed());
        assert!(data.cache_stats().index_entries > 0);
        assert_eq!(data.read_events(0, data.len()).unwrap(), expected);
        let mid_ts = expected[expected.len() / 2].timestamp;
        let chunk = data
            .fetch_range(mid_ts, mid_ts + 5, &AtomicBool::new(false))
            .unwrap();
        assert!(!chunk.events.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(feature = "hdf5")]
    #[test]
    #[ignore = "requires HDF5_PLUGIN_PATH with the Prophesee ECF plugin"]
    fn ecf_compressed_hdf5_file_backing_preserves_events_and_seeks() {
        let path = temp_path("h5");
        let expected = hdf5_fixture(&path, true, true, true);
        let data = force_open(&path);
        assert_eq!(data.read_events(0, data.len()).unwrap(), expected);
        assert_eq!(data.read_events(6000, 6010).unwrap(), expected[6000..6010]);
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod error_tests {
    use super::super::tests::{sample_events, temp_path, write_npy};
    use super::*;

    #[test]
    fn numpy_versions_two_and_three_preserve_events() {
        let path = temp_path("npy");
        let expected = sample_events();
        write_npy(&path, &expected);
        let original = std::fs::read(&path).unwrap();
        let header_len = u16::from_le_bytes(original[8..10].try_into().unwrap()) as u32;
        for version in [2, 3] {
            let mut bytes = original[..6].to_vec();
            bytes.extend([version, 0]);
            bytes.extend(header_len.to_le_bytes());
            bytes.extend_from_slice(&original[10..]);
            std::fs::write(&path, bytes).unwrap();
            for limit in [0, u64::MAX] {
                let (data, _, _) = open_with_limit(&path, &AtomicBool::new(false), limit).unwrap();
                assert_eq!(data.read_events(0, data.len()).unwrap(), expected);
            }
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn malformed_numpy_inputs_have_identical_errors_on_both_paths() {
        let path = temp_path("npy");
        write_npy(&path, &sample_events());
        let original = std::fs::read(&path).unwrap();
        let mut cases = Vec::new();
        let mut bytes = original.clone();
        bytes[0] = 0;
        cases.push(bytes);
        let mut bytes = original.clone();
        bytes[6] = 9;
        cases.push(bytes);
        let mut bytes = original.clone();
        bytes[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
        cases.push(bytes);
        let mut bytes = original.clone();
        bytes.pop();
        cases.push(bytes);
        for (old, new) in [("False", "True "), ("<u2", "<i2"), ("'shape':", "'other':")] {
            let mut bytes = original.clone();
            let offset = bytes
                .windows(old.len())
                .position(|part| part == old.as_bytes())
                .unwrap();
            bytes[offset..offset + old.len()].copy_from_slice(new.as_bytes());
            cases.push(bytes);
        }
        for bytes in cases {
            std::fs::write(&path, bytes).unwrap();
            let eager = open_with_limit(&path, &AtomicBool::new(false), u64::MAX)
                .unwrap_err()
                .to_string();
            let backed = open_with_limit(&path, &AtomicBool::new(false), 0)
                .unwrap_err()
                .to_string();
            assert_eq!(eager, backed);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn eager_only_formats_reject_files_above_the_configured_replay_limit() {
        for extension in ["dat", "es", "aedat4"] {
            let path = temp_path(extension);
            std::fs::write(&path, [0_u8; 5]).unwrap();
            let error = open_with_limits(&path, &AtomicBool::new(false), u64::MAX, 4)
                .expect_err("five bytes exceed the four-byte test threshold");
            assert!(matches!(&error, CameraError::Config(_)));
            let message = error.to_string();
            assert!(message.contains("eager replay limit"), "{message}");
            assert!(message.contains("smaller or chunked input"), "{message}");
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn oversized_csv_lines_are_rejected_with_bounded_storage() {
        let path = temp_path("csv");
        std::fs::write(&path, vec![b'9'; 1024 * 1024 + 1]).unwrap();
        assert!(open_with_limit(&path, &AtomicBool::new(false), 0)
            .unwrap_err()
            .to_string()
            .contains("line exceeds 1 MiB"));
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(feature = "hdf5")]
    #[test]
    #[ignore = "requires ECF plugin to write fixture; verifies a new process without it"]
    fn missing_ecf_filter_reports_read_error() {
        const CHILD_FIXTURE: &str = "AUGUR_ECF_MISSING_FILTER_FIXTURE";
        if let Some(path) = std::env::var_os(CHILD_FIXTURE) {
            let error = open_with_limit(Path::new(&path), &AtomicBool::new(false), 0)
                .unwrap_err()
                .to_string();
            assert!(error.contains("failed to read CD/events"), "{error}");
            assert!(error.contains("HDF5_PLUGIN_PATH"), "{error}");
            return;
        }
        let path = temp_path("h5");
        super::tests::hdf5_fixture(&path, true, true, true);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "decoded_replay::storage::error_tests::missing_ecf_filter_reports_read_error",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD_FIXTURE, &path)
            .env("HDF5_PLUGIN_PATH", temp_path("missing-plugin-directory"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod measurements {
    use super::super::tests::{temp_path, write_bin, write_npy};
    use super::*;
    use std::time::Instant;

    #[test]
    fn buffering_preserves_parser_outputs_and_reduces_underlying_reads() {
        let events: Vec<_> = (0..10000)
            .map(|i| CdEvent {
                x: (i % 320) as u16,
                y: (i % 240) as u16,
                polarity: i % 2 == 0,
                timestamp: i,
            })
            .collect();
        for extension in ["bin", "npy"] {
            let path = temp_path(extension);
            if extension == "bin" {
                write_bin(&path, 320, 240, &events);
            } else {
                write_npy(&path, &events);
            }
            let size = path.metadata().unwrap().len();
            let mut direct = CountedFile {
                file: File::open(&path).unwrap(),
                reads: 0,
                bytes: 0,
            };
            let parse = |reader: &mut dyn Read| {
                if extension == "bin" {
                    parse_bin_reader(&path, reader, size)
                } else {
                    parse_npy_reader(&path, reader, size)
                }
            };
            let direct_events = parse(&mut direct).unwrap();
            assert!(direct.reads >= events.len() as u64);
            for capacity in [8192, FILE_READ_BUFFER_BYTES, 256 * 1024] {
                let counted = CountedFile {
                    file: File::open(&path).unwrap(),
                    reads: 0,
                    bytes: 0,
                };
                let mut buffered = BufReader::with_capacity(capacity, counted);
                let buffered_events = parse(&mut buffered).unwrap();
                assert_eq!(buffered_events, direct_events);
                assert!(buffered.get_ref().reads < direct.reads / 100);
                assert_eq!(buffered.get_ref().bytes, size);
            }
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    #[ignore = "release performance measurement; run with --release --ignored --nocapture"]
    fn measure_decoded_read_buffering_and_file_backing() {
        let count = 1_000_000_usize;
        let events: Vec<_> = (0..count)
            .map(|i| CdEvent {
                x: (i % 320) as u16,
                y: (i % 240) as u16,
                polarity: i % 2 == 0,
                timestamp: i as u64,
            })
            .collect();
        for extension in ["bin", "npy"] {
            let path = temp_path(extension);
            if extension == "bin" {
                write_bin(&path, 320, 240, &events);
            } else {
                write_npy(&path, &events);
            }
            let size = path.metadata().unwrap().len();
            for capacity in [0, 8192, FILE_READ_BUFFER_BYTES, 256 * 1024] {
                let mut elapsed = Vec::new();
                let mut reads = 0;
                for _ in 0..5 {
                    let counted = CountedFile {
                        file: File::open(&path).unwrap(),
                        reads: 0,
                        bytes: 0,
                    };
                    let started = Instant::now();
                    let output = if capacity == 0 {
                        let mut input = counted;
                        let output = if extension == "bin" {
                            parse_bin_reader(&path, &mut input, size)
                        } else {
                            parse_npy_reader(&path, &mut input, size)
                        }
                        .unwrap();
                        reads = input.reads;
                        output
                    } else {
                        let mut input = BufReader::with_capacity(capacity, counted);
                        let output = if extension == "bin" {
                            parse_bin_reader(&path, &mut input, size)
                        } else {
                            parse_npy_reader(&path, &mut input, size)
                        }
                        .unwrap();
                        reads = input.get_ref().reads;
                        output
                    };
                    elapsed.push(started.elapsed().as_secs_f64() * 1000.0);
                    assert_eq!(output.0, events);
                }
                elapsed.sort_by(f64::total_cmp);
                eprintln!("decoded_buffer,{extension},capacity={capacity},events={count},reads={reads},warm_ms_min={:.3},median={:.3},max={:.3}", elapsed[0], elapsed[2], elapsed[4]);
            }
            for backing in [false, true] {
                let mut first_times = Vec::new();
                let mut seek_times = Vec::new();
                let mut sequential_times = Vec::new();
                let mut final_stats = DecodedReplayCacheStats::default();
                for _ in 0..5 {
                    let started = Instant::now();
                    let (data, _, _) = open_with_limit(
                        &path,
                        &AtomicBool::new(false),
                        if backing { 0 } else { u64::MAX },
                    )
                    .unwrap();
                    assert_eq!(data.read_events(0, 1000).unwrap(), events[..1000]);
                    first_times.push(started.elapsed().as_secs_f64() * 1000.0);
                    let started = Instant::now();
                    for start in (0..count).step_by(PAGE_EVENTS) {
                        let chunk = data
                            .read_events(start, (start + PAGE_EVENTS).min(count))
                            .unwrap();
                        assert_eq!(chunk, events[start..(start + PAGE_EVENTS).min(count)]);
                    }
                    sequential_times.push(started.elapsed().as_secs_f64() * 1000.0);
                    for i in 0..100 {
                        let start = (i * 17_761) % (count - 1000);
                        let started = Instant::now();
                        let chunk = data
                            .fetch_range(
                                start as u64,
                                (start + 999) as u64,
                                &AtomicBool::new(false),
                            )
                            .unwrap();
                        seek_times.push(started.elapsed().as_secs_f64() * 1000.0);
                        assert_eq!(chunk.events.len(), 1000);
                    }
                    final_stats = data.cache_stats();
                }
                first_times.sort_by(f64::total_cmp);
                sequential_times.sort_by(f64::total_cmp);
                seek_times.sort_by(f64::total_cmp);
                eprintln!("decoded_backing,{extension},file_backed={backing},first_frame_ms_min={:.3},median={:.3},max={:.3},sequential_ms_median={:.3},seek_p95_ms={:.3},seek_p99_ms={:.3},resident_bytes={},index_entries={},source_reads={},source_bytes={}", first_times[0], first_times[2], first_times[4], sequential_times[2], seek_times[seek_times.len()*95/100], seek_times[seek_times.len()*99/100], final_stats.resident_bytes, final_stats.index_entries, final_stats.source_read_calls, final_stats.source_read_bytes);
            }
            std::fs::remove_file(path).unwrap();
        }
    }
}

#[cfg(test)]
mod memory_measurements {
    use super::super::tests::temp_path;
    use super::*;
    use std::{
        io::{BufWriter, Write},
        time::Instant,
    };

    /// Run the test binary itself under `/usr/bin/time -l` in separate processes
    /// with AUGUR_DECODED_MEMORY_MODE=eager/backed to compare peak process RSS.
    #[test]
    #[ignore = "release peak-memory probe; set AUGUR_DECODED_MEMORY_MODE=eager or backed"]
    fn measure_decoded_peak_memory() {
        let mode = std::env::var("AUGUR_DECODED_MEMORY_MODE").unwrap_or_else(|_| "backed".into());
        assert!(matches!(mode.as_str(), "eager" | "backed"));
        let count = 10_000_000_u64;
        let path = temp_path("bin");
        let mut writer = BufWriter::new(File::create(&path).unwrap());
        writer.write_all(BIN_MAGIC).unwrap();
        writer.write_all(&1_u32.to_le_bytes()).unwrap();
        writer.write_all(&320_u32.to_le_bytes()).unwrap();
        writer.write_all(&240_u32.to_le_bytes()).unwrap();
        writer.write_all(&count.to_le_bytes()).unwrap();
        let mut record = [0_u8; PACKED_EVENT_RECORD_BYTES];
        for i in 0..count {
            encode_packed_event(
                CdEvent {
                    x: (i % 320) as u16,
                    y: (i % 240) as u16,
                    polarity: i % 2 == 0,
                    timestamp: i,
                },
                &mut record,
            );
            writer.write_all(&record).unwrap();
        }
        writer.flush().unwrap();
        drop(writer);
        let start = Instant::now();
        let (data, _, _) = open_with_limit(
            &path,
            &AtomicBool::new(false),
            if mode == "backed" { 0 } else { u64::MAX },
        )
        .unwrap();
        assert_eq!(data.event_at(0).unwrap().unwrap().timestamp, 0);
        let first_ms = start.elapsed().as_secs_f64() * 1000.0;
        let start = Instant::now();
        for start in (0..count as usize).step_by(PAGE_EVENTS) {
            let end = (start + PAGE_EVENTS).min(count as usize);
            let events = data.read_events(start, end).unwrap();
            assert_eq!(events.len(), end - start);
            assert_eq!(events.last().unwrap().timestamp, (end - 1) as u64);
        }
        let stats = data.cache_stats();
        eprintln!("decoded_memory,mode={mode},events={count},first_ms={first_ms:.3},sequential_ms={:.3},resident_bytes={},index_entries={}", start.elapsed().as_secs_f64()*1000.0, stats.resident_bytes, stats.index_entries);
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(all(test, feature = "hdf5"))]
mod hdf5_measurements {
    use super::super::tests::temp_path;
    use super::*;
    use std::time::Instant;

    #[test]
    #[ignore = "release HDF5 measurement; AUGUR_HDF5_BENCH_CODEC=ecf requires plugin"]
    fn measure_hdf5_file_backing() {
        let codec = std::env::var("AUGUR_HDF5_BENCH_CODEC").unwrap_or_else(|_| "deflate".into());
        assert!(matches!(codec.as_str(), "deflate" | "ecf"));
        let count = 1_000_000_usize;
        for indexed in [true, false] {
            let path = temp_path("h5");
            let expected =
                super::tests::hdf5_fixture_count(&path, true, indexed, codec == "ecf", count);
            for backing in [false, true] {
                let mut first_times = Vec::new();
                let mut sequential_times = Vec::new();
                let mut seek_times = Vec::new();
                let mut stats = DecodedReplayCacheStats::default();
                for _ in 0..5 {
                    let started = Instant::now();
                    let (data, _, _) = open_with_limit(
                        &path,
                        &AtomicBool::new(false),
                        if backing { 0 } else { u64::MAX },
                    )
                    .unwrap();
                    assert_eq!(data.read_events(0, 1000).unwrap(), expected[..1000]);
                    first_times.push(started.elapsed().as_secs_f64() * 1000.0);
                    let started = Instant::now();
                    for start in (0..count).step_by(PAGE_EVENTS) {
                        let end = (start + PAGE_EVENTS).min(count);
                        assert_eq!(data.read_events(start, end).unwrap(), expected[start..end]);
                    }
                    sequential_times.push(started.elapsed().as_secs_f64() * 1000.0);
                    for i in 0..100 {
                        let target = expected[(i * 17_761) % (count - 1000)].timestamp;
                        let started = Instant::now();
                        let chunk = data
                            .fetch_range(target, target + 99, &AtomicBool::new(false))
                            .unwrap();
                        seek_times.push(started.elapsed().as_secs_f64() * 1000.0);
                        assert_eq!(chunk.events.len(), 300);
                    }
                    stats = data.cache_stats();
                }
                first_times.sort_by(f64::total_cmp);
                sequential_times.sort_by(f64::total_cmp);
                seek_times.sort_by(f64::total_cmp);
                eprintln!("decoded_hdf5,codec={codec},indexed={indexed},backed={backing},events={count},first_ms_min={:.3},median={:.3},max={:.3},sequential_ms_median={:.3},seek_p95_ms={:.3},seek_p99_ms={:.3},resident_bytes={},logical_read_calls={},logical_read_bytes={}", first_times[0], first_times[2], first_times[4], sequential_times[2], seek_times[seek_times.len()*95/100], seek_times[seek_times.len()*99/100], stats.resident_bytes, stats.source_read_calls, stats.source_read_bytes);
            }
            std::fs::remove_file(path).unwrap();
        }
    }
}
