use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
    sync::atomic::AtomicBool,
};

use crate::{pipeline::CdEvent, CameraError, Result};

use super::{check_cancel, infer_geometry};

pub(crate) const AEDAT4_MAGIC: &[u8; 14] = b"#!AER-DAT4.0\r\n";
const MAX_IO_HEADER_BYTES: usize = 64 * 1024 * 1024;
const MAX_PACKET_BYTES: usize = 256 * 1024 * 1024;
const MAX_ACCUMULATED_DECODED_BYTES: usize = 256 * 1024 * 1024;
const MAX_ACCUMULATED_EVENTS: usize =
    MAX_ACCUMULATED_DECODED_BYTES / std::mem::size_of::<CdEvent>();
const AEDAT4_EVENT_STRUCT_BYTES: usize = 16;

const LZ4_FRAME_MAGIC: u32 = 0x184D_2204;
const LZ4_SKIPPABLE_MAGIC_MIN: u32 = 0x184D_2A50;
const LZ4_SKIPPABLE_MAGIC_MAX: u32 = 0x184D_2A5F;

pub(crate) fn probe_aedat4(header_bytes: &[u8]) -> bool {
    header_bytes.starts_with(AEDAT4_MAGIC) || header_bytes.starts_with(b"#!AER-DAT4.0")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Aedat4Compression {
    None,
    Lz4,
}

#[derive(Debug, Clone, Default)]
struct EvtsStreamMetadata {
    stream_id: Option<i32>,
    size_x: Option<u32>,
    size_y: Option<u32>,
}

pub(crate) fn parse_aedat4(
    path: &Path,
    cancelled: &AtomicBool,
) -> Result<(Vec<CdEvent>, u16, u16)> {
    parse_aedat4_with_limits(
        path,
        cancelled,
        MAX_ACCUMULATED_DECODED_BYTES,
        MAX_ACCUMULATED_EVENTS,
    )
}

fn parse_aedat4_with_limits(
    path: &Path,
    cancelled: &AtomicBool,
    max_decoded_bytes: usize,
    max_events: usize,
) -> Result<(Vec<CdEvent>, u16, u16)> {
    check_cancel(cancelled)?;
    let file = File::open(path)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);

    let mut magic = [0_u8; AEDAT4_MAGIC.len()];
    reader.read_exact(&mut magic).map_err(|err| {
        CameraError::Config(format!(
            "aedat4 replay file {} has an incomplete header: {err}",
            path.display()
        ))
    })?;
    if &magic != AEDAT4_MAGIC {
        return Err(CameraError::Config(format!(
            "aedat4 replay file {} does not begin with \"#!AER-DAT4.0\\r\\n\"",
            path.display()
        )));
    }

    let mut len_buf = [0_u8; 4];
    reader.read_exact(&mut len_buf).map_err(|err| {
        CameraError::Config(format!(
            "aedat4 replay file {} is missing IOHeader length: {err}",
            path.display()
        ))
    })?;
    let io_header_len = u32::from_le_bytes(len_buf) as usize;
    if io_header_len == 0 || io_header_len > MAX_IO_HEADER_BYTES {
        return Err(CameraError::Config(format!(
            "aedat4 replay file {} has invalid IOHeader length {io_header_len}",
            path.display()
        )));
    }
    let mut io_header_bytes = vec![0_u8; io_header_len];
    reader.read_exact(&mut io_header_bytes).map_err(|err| {
        CameraError::Config(format!(
            "aedat4 replay file {} truncated inside IOHeader: {err}",
            path.display()
        ))
    })?;

    let io_header = decode_io_header(&io_header_bytes, path)?;
    let evts_meta = io_header
        .info_node
        .as_deref()
        .and_then(parse_evts_metadata_from_xml)
        .unwrap_or_default();

    let mut events = Vec::new();
    let mut packet_buf = Vec::new();
    let mut decoded_bytes = 0_usize;
    let mut iteration: usize = 0;

    loop {
        if iteration.is_multiple_of(128) {
            check_cancel(cancelled)?;
        }
        iteration = iteration.wrapping_add(1);

        if io_header.data_table_position >= 0 {
            let pos = reader.stream_position()?;
            if pos >= io_header.data_table_position as u64 {
                break;
            }
        }

        let mut pkt_header = [0_u8; 8];
        match reader.read_exact(&mut pkt_header) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err.into()),
        }
        let stream_id =
            i32::from_le_bytes([pkt_header[0], pkt_header[1], pkt_header[2], pkt_header[3]]);
        let packet_size_raw =
            i32::from_le_bytes([pkt_header[4], pkt_header[5], pkt_header[6], pkt_header[7]]);
        if packet_size_raw <= 0 || (packet_size_raw as usize) > MAX_PACKET_BYTES {
            return Err(CameraError::Config(format!(
                "aedat4 replay file {} has invalid packet size {packet_size_raw}",
                path.display()
            )));
        }
        let packet_size = packet_size_raw as usize;

        if evts_meta
            .stream_id
            .is_some_and(|expected_id| expected_id != stream_id)
        {
            reader.seek(SeekFrom::Current(packet_size as i64))?;
            continue;
        }

        let remaining_decoded_bytes = max_decoded_bytes.saturating_sub(decoded_bytes);
        if io_header.compression == Aedat4Compression::None && packet_size > remaining_decoded_bytes
        {
            return Err(CameraError::Config(format!(
                "aedat4 replay file {} exceeds the cumulative {max_decoded_bytes}-byte decoded eager replay limit",
                path.display()
            )));
        }
        packet_buf.resize(packet_size, 0);
        reader.read_exact(&mut packet_buf).map_err(|err| {
            CameraError::Config(format!(
                "aedat4 replay file {} truncated inside data packet: {err}",
                path.display()
            ))
        })?;

        let decompressed;
        let payload = match io_header.compression {
            Aedat4Compression::None => packet_buf.as_slice(),
            Aedat4Compression::Lz4 => {
                decompressed = decompress_lz4_frame_with_limit(
                    &packet_buf,
                    path,
                    remaining_decoded_bytes.min(MAX_PACKET_BYTES),
                )?;
                decompressed.as_slice()
            }
        };
        decoded_bytes = decoded_bytes.saturating_add(payload.len());
        if decoded_bytes > max_decoded_bytes {
            return Err(CameraError::Config(format!(
                "aedat4 replay file {} exceeds the cumulative {max_decoded_bytes}-byte decoded eager replay limit",
                path.display()
            )));
        }

        let fb_slice = unwrap_packet_flatbuffer(payload);
        // When XML metadata didn't explicitly identify an EVTS stream, inspect
        // the FlatBuffer identifier so non-event packets (APS frames, IMU, etc.)
        // are safely skipped.
        if evts_meta.stream_id.is_none()
            && fb_slice.len() >= 8
            && fb_slice[4..8].iter().all(|b| b.is_ascii_alphanumeric())
            && &fb_slice[4..8] != b"EVTS"
        {
            continue;
        }

        decode_event_packet(fb_slice, &mut events, path, max_events)?;
    }

    let (width, height) = infer_geometry(
        &events,
        evts_meta.size_x,
        evts_meta.size_y,
        path,
        "aedat4 replay",
    )?;
    Ok((events, width, height))
}

struct DecodedIoHeader {
    compression: Aedat4Compression,
    data_table_position: i64,
    info_node: Option<String>,
}

fn decode_io_header(buf: &[u8], path: &Path) -> Result<DecodedIoHeader> {
    let root = fb_table_root(buf, path, "IOHeader")?;
    let compression_code = match fb_field_offset(buf, root, 0, path, "IOHeader")? {
        Some(pos) => fb_read_i32(buf, pos, path, "IOHeader.compression")?,
        None => 0,
    };
    let compression = match compression_code {
        0 => Aedat4Compression::None,
        1 | 2 => Aedat4Compression::Lz4,
        3 | 4 => {
            return Err(CameraError::Config(format!(
                "aedat4 replay file {} uses ZSTD compression, which is not yet supported; re-encode with NONE or LZ4 compression",
                path.display()
            )))
        }
        other => {
            return Err(CameraError::Config(format!(
                "aedat4 replay file {} uses unknown compression type {other}",
                path.display()
            )))
        }
    };

    let data_table_position = match fb_field_offset(buf, root, 1, path, "IOHeader")? {
        Some(pos) => fb_read_i64(buf, pos, path, "IOHeader.dataTablePosition")?,
        None => -1,
    };

    let info_node = match fb_field_offset(buf, root, 2, path, "IOHeader")? {
        Some(pos) => Some(fb_read_string(buf, pos, path, "IOHeader.infoNode")?),
        None => None,
    };

    Ok(DecodedIoHeader {
        compression,
        data_table_position,
        info_node,
    })
}

fn unwrap_packet_flatbuffer(payload: &[u8]) -> &[u8] {
    if payload.len() >= 12 && &payload[8..12] == b"EVTS" {
        return &payload[4..];
    }
    if payload.len() >= 8 && &payload[4..8] == b"EVTS" {
        return payload;
    }
    if payload.len() >= 4 {
        let size_prefix =
            u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
        if size_prefix + 4 == payload.len() {
            return &payload[4..];
        }
    }
    payload
}

fn reserve_exact_within<T>(
    out: &mut Vec<T>,
    additional: usize,
    max: usize,
    path: &Path,
    what: &str,
) -> Result<()> {
    let required = out.len().checked_add(additional).ok_or_else(|| {
        CameraError::Config(format!(
            "aedat4 replay file {} overflows the {what} length",
            path.display()
        ))
    })?;
    if required > max || out.capacity() > max {
        return Err(CameraError::Config(format!(
            "aedat4 replay file {} {what} length/capacity exceeds the configured {max}-item limit (length {}, capacity {})",
            path.display(),
            out.len(),
            out.capacity()
        )));
    }
    out.try_reserve_exact(additional).map_err(|error| {
        CameraError::Config(format!(
            "aedat4 replay file {} could not reserve {additional} {what} items within the configured {max}-item limit: {error}",
            path.display()
        ))
    })?;
    if out.capacity() > max {
        return Err(CameraError::Config(format!(
            "aedat4 replay file {} allocator returned {what} capacity {} above the configured {max}-item limit",
            path.display(),
            out.capacity()
        )));
    }
    Ok(())
}

fn decode_event_packet(
    buf: &[u8],
    out: &mut Vec<CdEvent>,
    path: &Path,
    max_events: usize,
) -> Result<()> {
    let root = fb_table_root(buf, path, "EventPacket")?;
    let Some(vec_field) = fb_field_offset(buf, root, 0, path, "EventPacket")? else {
        return Ok(());
    };
    let (count, data) = fb_read_struct_vector(
        buf,
        vec_field,
        AEDAT4_EVENT_STRUCT_BYTES,
        path,
        "EventPacket.elements",
    )?;
    let event_count = out.len().checked_add(count).ok_or_else(|| {
        CameraError::Config(format!(
            "aedat4 replay file {} overflows the cumulative event count",
            path.display()
        ))
    })?;
    if event_count > max_events {
        return Err(CameraError::Config(format!(
            "aedat4 replay file {} exceeds the cumulative {max_events}-event eager replay allocation limit",
            path.display()
        )));
    }
    // The exact vector length is checked above, so the append loop cannot
    // exceed this reservation or the cumulative allocation bound.
    reserve_exact_within(out, count, max_events, path, "event output")?;
    for rec in data.chunks_exact(AEDAT4_EVENT_STRUCT_BYTES) {
        let raw_t = i64::from_le_bytes([
            rec[0], rec[1], rec[2], rec[3], rec[4], rec[5], rec[6], rec[7],
        ]);
        let timestamp = u64::try_from(raw_t).map_err(|_| {
            CameraError::Config(format!(
                "aedat4 replay file {} contains negative event timestamp {raw_t}",
                path.display()
            ))
        })?;
        let raw_x = i16::from_le_bytes([rec[8], rec[9]]);
        let raw_y = i16::from_le_bytes([rec[10], rec[11]]);
        let x = u16::try_from(raw_x).map_err(|_| {
            CameraError::Config(format!(
                "aedat4 replay file {} contains negative event x {raw_x}",
                path.display()
            ))
        })?;
        let y = u16::try_from(raw_y).map_err(|_| {
            CameraError::Config(format!(
                "aedat4 replay file {} contains negative event y {raw_y}",
                path.display()
            ))
        })?;
        let polarity = rec[12] != 0;
        out.push(CdEvent {
            x,
            y,
            polarity,
            timestamp,
        });
    }
    Ok(())
}

fn fb_table_root(buf: &[u8], path: &Path, label: &str) -> Result<usize> {
    if buf.len() < 4 {
        return Err(CameraError::Config(format!(
            "aedat4 replay file {} truncated before {label} root offset",
            path.display()
        )));
    }
    let root = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if root >= buf.len() || root + 4 > buf.len() {
        return Err(CameraError::Config(format!(
            "aedat4 replay file {} has out-of-bounds {label} root offset {root}",
            path.display()
        )));
    }
    Ok(root)
}

fn fb_field_offset(
    buf: &[u8],
    table_pos: usize,
    field_idx: usize,
    path: &Path,
    label: &str,
) -> Result<Option<usize>> {
    let soff = fb_read_i32(buf, table_pos, path, label)?;
    let vtable_signed = table_pos as isize - soff as isize;
    if vtable_signed < 0 {
        return Err(CameraError::Config(format!(
            "aedat4 replay file {} has negative {label} vtable position",
            path.display()
        )));
    }
    let vtable_pos = vtable_signed as usize;
    if vtable_pos + 4 > buf.len() {
        return Err(CameraError::Config(format!(
            "aedat4 replay file {} has truncated {label} vtable",
            path.display()
        )));
    }
    let vtable_len = usize::from(u16::from_le_bytes([buf[vtable_pos], buf[vtable_pos + 1]]));
    if vtable_len < 4 || vtable_pos + vtable_len > buf.len() {
        return Err(CameraError::Config(format!(
            "aedat4 replay file {} has invalid {label} vtable length {vtable_len}",
            path.display()
        )));
    }
    let slot = 4 + field_idx * 2;
    if slot + 2 > vtable_len {
        return Ok(None);
    }
    let field_rel = usize::from(u16::from_le_bytes([
        buf[vtable_pos + slot],
        buf[vtable_pos + slot + 1],
    ]));
    if field_rel == 0 {
        return Ok(None);
    }
    let field_pos = table_pos + field_rel;
    if field_pos >= buf.len() {
        return Err(CameraError::Config(format!(
            "aedat4 replay file {} has out-of-bounds {label} field offset",
            path.display()
        )));
    }
    Ok(Some(field_pos))
}

fn fb_read_i32(buf: &[u8], pos: usize, path: &Path, label: &str) -> Result<i32> {
    let slice = buf.get(pos..pos + 4).ok_or_else(|| {
        CameraError::Config(format!(
            "aedat4 replay file {} truncated reading {label}",
            path.display()
        ))
    })?;
    Ok(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn fb_read_u32(buf: &[u8], pos: usize, path: &Path, label: &str) -> Result<u32> {
    let slice = buf.get(pos..pos + 4).ok_or_else(|| {
        CameraError::Config(format!(
            "aedat4 replay file {} truncated reading {label}",
            path.display()
        ))
    })?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn fb_read_i64(buf: &[u8], pos: usize, path: &Path, label: &str) -> Result<i64> {
    let slice = buf.get(pos..pos + 8).ok_or_else(|| {
        CameraError::Config(format!(
            "aedat4 replay file {} truncated reading {label}",
            path.display()
        ))
    })?;
    Ok(i64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn fb_read_string(buf: &[u8], pos: usize, path: &Path, label: &str) -> Result<String> {
    let rel = fb_read_u32(buf, pos, path, label)? as usize;
    let str_pos = pos + rel;
    let len = fb_read_u32(buf, str_pos, path, label)? as usize;
    let bytes = buf.get(str_pos + 4..str_pos + 4 + len).ok_or_else(|| {
        CameraError::Config(format!(
            "aedat4 replay file {} truncated reading string {label}",
            path.display()
        ))
    })?;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn fb_read_struct_vector<'a>(
    buf: &'a [u8],
    pos: usize,
    elem_size: usize,
    path: &Path,
    label: &str,
) -> Result<(usize, &'a [u8])> {
    let rel = fb_read_u32(buf, pos, path, label)? as usize;
    let vec_pos = pos + rel;
    let count = fb_read_u32(buf, vec_pos, path, label)? as usize;
    let byte_len = count.checked_mul(elem_size).ok_or_else(|| {
        CameraError::Config(format!(
            "aedat4 replay file {} overflows vector size in {label}",
            path.display()
        ))
    })?;
    let data = buf
        .get(vec_pos + 4..vec_pos + 4 + byte_len)
        .ok_or_else(|| {
            CameraError::Config(format!(
                "aedat4 replay file {} truncated reading vector {label}",
                path.display()
            ))
        })?;
    Ok((count, data))
}

fn parse_evts_metadata_from_xml(xml: &str) -> Option<EvtsStreamMetadata> {
    #[derive(Default)]
    struct NodeInfo {
        name: String,
        type_id: Option<String>,
        size_x: Option<u32>,
        size_y: Option<u32>,
    }

    let mut stack: Vec<NodeInfo> = Vec::new();
    let mut best: Option<EvtsStreamMetadata> = None;
    let mut rest = xml;

    while let Some(open_idx) = rest.find('<') {
        rest = &rest[open_idx + 1..];
        let Some(close_idx) = rest.find('>') else {
            break;
        };
        let tag = rest[..close_idx].trim();
        rest = &rest[close_idx + 1..];

        if tag.starts_with("!--") || tag.starts_with('?') {
            continue;
        }
        if let Some(closing) = tag.strip_prefix('/') {
            let tag_name = closing.trim();
            if tag_name.eq_ignore_ascii_case("node") {
                if let Some(finished) = stack.pop() {
                    if finished.type_id.as_deref() == Some("EVTS") {
                        if let Ok(stream_id) = finished.name.parse::<i32>() {
                            best.get_or_insert(EvtsStreamMetadata {
                                stream_id: Some(stream_id),
                                size_x: finished.size_x,
                                size_y: finished.size_y,
                            });
                        }
                    } else if let Some(parent) = stack.last_mut() {
                        // Dimensions often sit under a nested `<node name="info">` child.
                        parent.size_x = parent.size_x.or(finished.size_x);
                        parent.size_y = parent.size_y.or(finished.size_y);
                    }
                }
            }
            continue;
        }

        let self_closing = tag.ends_with('/');
        let tag_body = tag.trim_end_matches('/').trim();
        let tag_name = tag_body.split_whitespace().next().unwrap_or("");
        if tag_name.eq_ignore_ascii_case("node") {
            let name = xml_attr(tag_body, "name").unwrap_or_default().to_owned();
            if !self_closing {
                stack.push(NodeInfo {
                    name,
                    ..Default::default()
                });
            }
        } else if tag_name.eq_ignore_ascii_case("attr") && !self_closing {
            let key = xml_attr(tag_body, "key").unwrap_or("");
            if let Some(end_attr) = rest.find("</attr>") {
                let value = rest[..end_attr].trim();
                rest = &rest[end_attr + "</attr>".len()..];
                if let Some(top) = stack.last_mut() {
                    if key == "typeIdentifier" {
                        top.type_id = Some(value.to_owned());
                    } else if key == "sizeX" {
                        top.size_x = value.parse::<u32>().ok();
                    } else if key == "sizeY" {
                        top.size_y = value.parse::<u32>().ok();
                    }
                }
            }
        }
    }

    best
}

fn xml_attr<'a>(tag_body: &'a str, attr: &str) -> Option<&'a str> {
    for quote in ['"', '\''] {
        let needle = format!("{attr}={quote}");
        if let Some(start) = tag_body.find(&needle) {
            let value_start = start + needle.len();
            if let Some(end) = tag_body[value_start..].find(quote) {
                return Some(&tag_body[value_start..value_start + end]);
            }
        }
    }
    None
}

#[cfg(test)]
fn decompress_lz4_frame(input: &[u8], path: &Path) -> Result<Vec<u8>> {
    decompress_lz4_frame_with_limit(input, path, MAX_PACKET_BYTES)
}

fn decompress_lz4_frame_with_limit(
    input: &[u8],
    path: &Path,
    max_decoded_bytes: usize,
) -> Result<Vec<u8>> {
    let mut pos = 0_usize;
    let mut out = Vec::new();

    while pos < input.len() {
        let magic = read_u32_le(input, &mut pos, path, "LZ4 frame magic")?;
        if (LZ4_SKIPPABLE_MAGIC_MIN..=LZ4_SKIPPABLE_MAGIC_MAX).contains(&magic) {
            let skip = read_u32_le(input, &mut pos, path, "LZ4 skippable size")? as usize;
            pos = pos
                .checked_add(skip)
                .filter(|&end| end <= input.len())
                .ok_or_else(|| {
                    CameraError::Config(format!(
                        "aedat4 replay file {} truncated inside LZ4 skippable frame",
                        path.display()
                    ))
                })?;
            continue;
        }
        if magic != LZ4_FRAME_MAGIC {
            return Err(CameraError::Config(format!(
                "aedat4 replay file {} has unexpected LZ4 frame magic 0x{magic:08x}",
                path.display()
            )));
        }

        let flg = read_u8(input, &mut pos, path, "LZ4 FLG")?;
        let version = (flg >> 6) & 0b11;
        if version != 0b01 {
            return Err(CameraError::Config(format!(
                "aedat4 replay file {} uses unsupported LZ4 frame version {version}",
                path.display()
            )));
        }
        if (flg & 0x02) != 0 {
            return Err(CameraError::Config(format!(
                "aedat4 replay file {} sets reserved LZ4 FLG bit",
                path.display()
            )));
        }
        let block_checksum = (flg & 0x10) != 0;
        let has_content_size = (flg & 0x08) != 0;
        let content_checksum = (flg & 0x04) != 0;
        let has_dict_id = (flg & 0x01) != 0;

        let _bd = read_u8(input, &mut pos, path, "LZ4 BD")?;
        if has_content_size {
            let size_bytes = read_slice(input, &mut pos, 8, path, "LZ4 content size")?;
            let content_size = u64::from_le_bytes([
                size_bytes[0],
                size_bytes[1],
                size_bytes[2],
                size_bytes[3],
                size_bytes[4],
                size_bytes[5],
                size_bytes[6],
                size_bytes[7],
            ]);
            let reserve = usize::try_from(content_size).map_err(|_| {
                CameraError::Config(format!(
                    "aedat4 replay file {} declares LZ4 content larger than this platform's decoded output limit",
                    path.display()
                ))
            })?;
            if out.len().saturating_add(reserve) > max_decoded_bytes {
                return Err(CameraError::Config(format!(
                    "aedat4 replay file {} declares LZ4 content exceeding the {max_decoded_bytes}-byte decoded output limit",
                    path.display()
                )));
            }
            reserve_exact_within(&mut out, reserve, max_decoded_bytes, path, "LZ4 output")?;
        }
        if has_dict_id {
            let dict_id = read_u32_le(input, &mut pos, path, "LZ4 dict ID")?;
            if dict_id != 0 {
                return Err(CameraError::Config(format!(
                    "aedat4 replay file {} uses external LZ4 dictionary ID {dict_id}, which is unsupported",
                    path.display()
                )));
            }
        }
        let _hc = read_u8(input, &mut pos, path, "LZ4 header checksum")?;

        loop {
            let block_raw = read_u32_le(input, &mut pos, path, "LZ4 block size")?;
            if block_raw == 0 {
                break;
            }
            let uncompressed = (block_raw & 0x8000_0000) != 0;
            let block_len = (block_raw & 0x7FFF_FFFF) as usize;
            let block = read_slice(input, &mut pos, block_len, path, "LZ4 block data")?;
            if uncompressed {
                if out.len().saturating_add(block.len()) > max_decoded_bytes {
                    return Err(CameraError::Config(format!(
                        "aedat4 replay file {} decompressed data exceeds the {max_decoded_bytes}-byte decoded output limit",
                        path.display()
                    )));
                }
                reserve_exact_within(&mut out, block.len(), max_decoded_bytes, path, "LZ4 output")?;
                out.extend_from_slice(block);
            } else {
                decompress_lz4_block(block, &mut out, path, max_decoded_bytes)?;
            }
            if block_checksum {
                let _ = read_slice(input, &mut pos, 4, path, "LZ4 block checksum")?;
            }
        }

        if content_checksum {
            let _ = read_slice(input, &mut pos, 4, path, "LZ4 content checksum")?;
        }
    }

    Ok(out)
}

fn decompress_lz4_block(
    block: &[u8],
    out: &mut Vec<u8>,
    path: &Path,
    max_decoded_bytes: usize,
) -> Result<()> {
    let mut bpos = 0_usize;
    while bpos < block.len() {
        let token = block[bpos];
        bpos += 1;

        let mut lit_len = usize::from(token >> 4);
        if lit_len == 15 {
            loop {
                let ext = *block.get(bpos).ok_or_else(|| {
                    CameraError::Config(format!(
                        "aedat4 replay file {} truncated in LZ4 literal length",
                        path.display()
                    ))
                })?;
                bpos += 1;
                lit_len = lit_len.saturating_add(usize::from(ext));
                if ext != 255 {
                    break;
                }
            }
        }

        let literals = block.get(bpos..bpos + lit_len).ok_or_else(|| {
            CameraError::Config(format!(
                "aedat4 replay file {} truncated in LZ4 literals",
                path.display()
            ))
        })?;
        bpos += lit_len;
        if out.len().saturating_add(literals.len()) > max_decoded_bytes {
            return Err(CameraError::Config(format!(
                "aedat4 replay file {} decompressed data exceeds the {max_decoded_bytes}-byte decoded output limit",
                path.display()
            )));
        }
        reserve_exact_within(out, literals.len(), max_decoded_bytes, path, "LZ4 output")?;
        out.extend_from_slice(literals);

        if bpos == block.len() {
            break;
        }

        let off_bytes = block.get(bpos..bpos + 2).ok_or_else(|| {
            CameraError::Config(format!(
                "aedat4 replay file {} truncated in LZ4 match offset",
                path.display()
            ))
        })?;
        bpos += 2;
        let offset = usize::from(u16::from_le_bytes([off_bytes[0], off_bytes[1]]));
        if offset == 0 || offset > out.len() {
            return Err(CameraError::Config(format!(
                "aedat4 replay file {} has invalid LZ4 match offset {offset} (output len {})",
                path.display(),
                out.len()
            )));
        }

        let mut match_len = usize::from(token & 0x0F) + 4;
        if (token & 0x0F) == 15 {
            loop {
                let ext = *block.get(bpos).ok_or_else(|| {
                    CameraError::Config(format!(
                        "aedat4 replay file {} truncated in LZ4 match length",
                        path.display()
                    ))
                })?;
                bpos += 1;
                match_len = match_len.saturating_add(usize::from(ext));
                if ext != 255 {
                    break;
                }
            }
        }

        if out.len().saturating_add(match_len) > max_decoded_bytes {
            return Err(CameraError::Config(format!(
                "aedat4 replay file {} decompressed data exceeds the {max_decoded_bytes}-byte decoded output limit",
                path.display()
            )));
        }
        reserve_exact_within(out, match_len, max_decoded_bytes, path, "LZ4 output")?;
        let copy_start = out.len() - offset;
        for i in 0..match_len {
            let byte = out[copy_start + i];
            out.push(byte);
        }
    }
    Ok(())
}

fn read_u8(input: &[u8], pos: &mut usize, path: &Path, what: &str) -> Result<u8> {
    let b = *input.get(*pos).ok_or_else(|| {
        CameraError::Config(format!(
            "aedat4 replay file {} truncated at {what}",
            path.display()
        ))
    })?;
    *pos += 1;
    Ok(b)
}

fn read_u32_le(input: &[u8], pos: &mut usize, path: &Path, what: &str) -> Result<u32> {
    let slice = read_slice(input, pos, 4, path, what)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_slice<'a>(
    input: &'a [u8],
    pos: &mut usize,
    len: usize,
    path: &Path,
    what: &str,
) -> Result<&'a [u8]> {
    let end = pos.checked_add(len).ok_or_else(|| {
        CameraError::Config(format!(
            "aedat4 replay file {} overflowed offset at {what}",
            path.display()
        ))
    })?;
    let slice = input.get(*pos..end).ok_or_else(|| {
        CameraError::Config(format!(
            "aedat4 replay file {} truncated at {what}",
            path.display()
        ))
    })?;
    *pos = end;
    Ok(slice)
}

#[cfg(test)]
mod tests {
    use std::{
        env, fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::*;

    fn temp_aedat4(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        env::temp_dir().join(format!(
            "augur-aedat4-{tag}-{}-{nanos}.aedat4",
            std::process::id()
        ))
    }

    fn build_io_header_fb(compression: i32, data_table_pos: i64, info_node: &str) -> Vec<u8> {
        let mut buf = Vec::new();
        // vtable at 8, table at 20, string at 36
        let vtable_pos: usize = 8;
        let table_pos: usize = 20;
        let str_pos: usize = 36;
        let str_bytes = info_node.as_bytes();
        let total = str_pos + 4 + str_bytes.len() + 1;
        buf.resize(total, 0);

        buf[0..4].copy_from_slice(&(table_pos as u32).to_le_bytes());
        buf[4..8].copy_from_slice(b"IOHD");

        // vtable: len=10, object_len=16, field0(comp)=+4, field1(tablePos)=+8, field2(info)=+16...
        // Let's give table 20 bytes: +0 soffset(i32), +4 comp(i32), +8 dataTable(i64), +16 strRel(u32)
        buf[vtable_pos..vtable_pos + 2].copy_from_slice(&10_u16.to_le_bytes());
        buf[vtable_pos + 2..vtable_pos + 4].copy_from_slice(&20_u16.to_le_bytes());
        buf[vtable_pos + 4..vtable_pos + 6].copy_from_slice(&4_u16.to_le_bytes());
        buf[vtable_pos + 6..vtable_pos + 8].copy_from_slice(&8_u16.to_le_bytes());
        buf[vtable_pos + 8..vtable_pos + 10].copy_from_slice(&16_u16.to_le_bytes());

        // Adjust str_pos = table_pos + 20 = 40
        let str_pos = 40;
        buf.resize(str_pos + 4 + str_bytes.len() + 1, 0);

        let soffset = (table_pos - vtable_pos) as i32;
        buf[table_pos..table_pos + 4].copy_from_slice(&soffset.to_le_bytes());
        buf[table_pos + 4..table_pos + 8].copy_from_slice(&compression.to_le_bytes());
        buf[table_pos + 8..table_pos + 16].copy_from_slice(&data_table_pos.to_le_bytes());
        let str_rel = (str_pos - (table_pos + 16)) as u32;
        buf[table_pos + 16..table_pos + 20].copy_from_slice(&str_rel.to_le_bytes());
        buf[str_pos..str_pos + 4].copy_from_slice(&(str_bytes.len() as u32).to_le_bytes());
        buf[str_pos + 4..str_pos + 4 + str_bytes.len()].copy_from_slice(str_bytes);
        buf
    }

    fn build_event_packet_fb(events: &[(i64, i16, i16, bool)], size_prefixed: bool) -> Vec<u8> {
        let mut fb = Vec::new();
        let vtable_pos: usize = 8;
        let table_pos: usize = 16;
        let vec_pos: usize = 24;
        fb.resize(vec_pos + 4 + events.len() * 16, 0);

        fb[0..4].copy_from_slice(&(table_pos as u32).to_le_bytes());
        fb[4..8].copy_from_slice(b"EVTS");

        fb[vtable_pos..vtable_pos + 2].copy_from_slice(&6_u16.to_le_bytes());
        fb[vtable_pos + 2..vtable_pos + 4].copy_from_slice(&8_u16.to_le_bytes());
        fb[vtable_pos + 4..vtable_pos + 6].copy_from_slice(&4_u16.to_le_bytes());

        let soffset = (table_pos - vtable_pos) as i32;
        fb[table_pos..table_pos + 4].copy_from_slice(&soffset.to_le_bytes());
        let vec_rel = (vec_pos - (table_pos + 4)) as u32;
        fb[table_pos + 4..table_pos + 8].copy_from_slice(&vec_rel.to_le_bytes());
        fb[vec_pos..vec_pos + 4].copy_from_slice(&(events.len() as u32).to_le_bytes());

        for (i, &(t, x, y, on)) in events.iter().enumerate() {
            let base = vec_pos + 4 + i * 16;
            fb[base..base + 8].copy_from_slice(&t.to_le_bytes());
            fb[base + 8..base + 10].copy_from_slice(&x.to_le_bytes());
            fb[base + 10..base + 12].copy_from_slice(&y.to_le_bytes());
            fb[base + 12] = u8::from(on);
        }

        if size_prefixed {
            let mut framed = Vec::with_capacity(4 + fb.len());
            framed.extend_from_slice(&(fb.len() as u32).to_le_bytes());
            framed.extend_from_slice(&fb);
            framed
        } else {
            fb
        }
    }

    fn wrap_lz4_uncompressed_frame(payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::new();
        frame.extend_from_slice(&LZ4_FRAME_MAGIC.to_le_bytes());
        frame.push(0x60); // version 01, block_indep = 1
        frame.push(0x40); // BD
        frame.push(0x00); // HC (not checked by parser)
                          // Single uncompressed block (highest bit set)
        let block_hdr = 0x8000_0000_u32 | (payload.len() as u32);
        frame.extend_from_slice(&block_hdr.to_le_bytes());
        frame.extend_from_slice(payload);
        // EndMark
        frame.extend_from_slice(&0_u32.to_le_bytes());
        frame
    }

    fn wrap_lz4_literal_block_frame(payload: &[u8]) -> Vec<u8> {
        let mut block = Vec::new();
        let literal_len = payload.len();
        block.push((literal_len.min(15) as u8) << 4);
        if literal_len >= 15 {
            let mut remaining = literal_len - 15;
            while remaining >= 255 {
                block.push(255);
                remaining -= 255;
            }
            block.push(remaining as u8);
        }
        block.extend_from_slice(payload);

        let mut frame = Vec::new();
        frame.extend_from_slice(&LZ4_FRAME_MAGIC.to_le_bytes());
        frame.extend_from_slice(&[0x60, 0x40, 0x00]);
        frame.extend_from_slice(&(block.len() as u32).to_le_bytes());
        frame.extend_from_slice(&block);
        frame.extend_from_slice(&0_u32.to_le_bytes());
        frame
    }

    fn build_lz4_compressed_frame(payload: &[u8]) -> Vec<u8> {
        // Compress using literal-only LZ4 block + optional repeat block if len >= 16,
        // or verify LZ4 match decompression separately.
        let mut block = Vec::new();
        assert!(payload.len() < 15);
        block.push((payload.len() as u8) << 4);
        block.extend_from_slice(payload);

        let mut frame = Vec::new();
        frame.extend_from_slice(&LZ4_FRAME_MAGIC.to_le_bytes());
        frame.push(0x60);
        frame.push(0x40);
        frame.push(0x00);
        frame.extend_from_slice(&(block.len() as u32).to_le_bytes());
        frame.extend_from_slice(&block);
        frame.extend_from_slice(&0_u32.to_le_bytes());
        frame
    }

    #[test]
    fn parses_uncompressed_and_skips_non_evts_streams() {
        let path = temp_aedat4("none");
        let xml = r#"<dv><node name="out"><node name="0"><attr key="typeIdentifier" type="string">EVTS</attr><node name="info"><attr key="sizeX" type="int">346</attr><attr key="sizeY" type="int">260</attr></node></node><node name="1"><attr key="typeIdentifier" type="string">FRME</attr></node></node></dv>"#;
        let io_header = build_io_header_fb(0, -1, xml);
        let pkt0 = build_event_packet_fb(&[(1_000, 12, 34, true), (2_500, 56, 78, false)], true);
        let pkt_frame = b"FAKE_FRAME_PAYLOAD";

        let mut file_bytes = Vec::new();
        file_bytes.extend_from_slice(AEDAT4_MAGIC);
        file_bytes.extend_from_slice(&(io_header.len() as u32).to_le_bytes());
        file_bytes.extend_from_slice(&io_header);

        file_bytes.extend_from_slice(&1_i32.to_le_bytes());
        file_bytes.extend_from_slice(&(pkt_frame.len() as i32).to_le_bytes());
        file_bytes.extend_from_slice(pkt_frame);

        file_bytes.extend_from_slice(&0_i32.to_le_bytes());
        file_bytes.extend_from_slice(&(pkt0.len() as i32).to_le_bytes());
        file_bytes.extend_from_slice(&pkt0);

        fs::write(&path, file_bytes).unwrap();
        let (events, w, h) = parse_aedat4(&path, &AtomicBool::new(false)).unwrap();
        assert_eq!((w, h), (346, 260));
        assert_eq!(
            events,
            vec![
                CdEvent {
                    x: 12,
                    y: 34,
                    polarity: true,
                    timestamp: 1_000,
                },
                CdEvent {
                    x: 56,
                    y: 78,
                    polarity: false,
                    timestamp: 2_500,
                },
            ]
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn parses_lz4_framed_aedat4_respecting_data_table_position() {
        let path = temp_aedat4("lz4");
        let pkt = build_event_packet_fb(&[(42, 3, 4, true)], true);
        let compressed_pkt = wrap_lz4_uncompressed_frame(&pkt);
        let xml = r#"<dv><node name="0"><attr key="typeIdentifier" type="string">EVTS</attr><attr key="sizeX" type="int">240</attr><attr key="sizeY" type="int">180</attr></node></dv>"#;

        let placeholder_header = build_io_header_fb(1, 0, xml);
        let data_table_pos =
            (AEDAT4_MAGIC.len() + 4 + placeholder_header.len() + 8 + compressed_pkt.len()) as i64;
        let io_header = build_io_header_fb(1, data_table_pos, xml);
        assert_eq!(io_header.len(), placeholder_header.len());

        let mut file_bytes = Vec::new();
        file_bytes.extend_from_slice(AEDAT4_MAGIC);
        file_bytes.extend_from_slice(&(io_header.len() as u32).to_le_bytes());
        file_bytes.extend_from_slice(&io_header);
        file_bytes.extend_from_slice(&0_i32.to_le_bytes());
        file_bytes.extend_from_slice(&(compressed_pkt.len() as i32).to_le_bytes());
        file_bytes.extend_from_slice(&compressed_pkt);
        // Trailing FileDataTable sentinel bytes past data_table_pos should be ignored
        file_bytes.extend_from_slice(b"DATATABLE_TRAILING_BYTES");

        fs::write(&path, file_bytes).unwrap();
        let (events, w, h) = parse_aedat4(&path, &AtomicBool::new(false)).unwrap();
        assert_eq!((w, h), (240, 180));
        assert_eq!(
            events,
            vec![CdEvent {
                x: 3,
                y: 4,
                polarity: true,
                timestamp: 42,
            }]
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn multiple_lz4_packets_respect_cumulative_decoded_and_event_limits() {
        let path = temp_aedat4("cumulative-limits");
        let first = build_event_packet_fb(&[(42, 3, 4, true)], true);
        let second = build_event_packet_fb(&[(43, 5, 6, false)], true);
        assert_eq!(first.len(), second.len());
        let compressed = [
            wrap_lz4_literal_block_frame(&first),
            wrap_lz4_literal_block_frame(&second),
        ];
        let xml = r#"<dv><node name="0"><attr key="typeIdentifier" type="string">EVTS</attr><attr key="sizeX" type="int">240</attr><attr key="sizeY" type="int">180</attr></node></dv>"#;
        let io_header = build_io_header_fb(1, -1, xml);
        let mut file_bytes = Vec::new();
        file_bytes.extend_from_slice(AEDAT4_MAGIC);
        file_bytes.extend_from_slice(&(io_header.len() as u32).to_le_bytes());
        file_bytes.extend_from_slice(&io_header);
        for packet in &compressed {
            file_bytes.extend_from_slice(&0_i32.to_le_bytes());
            file_bytes.extend_from_slice(&(packet.len() as i32).to_le_bytes());
            file_bytes.extend_from_slice(packet);
        }
        fs::write(&path, file_bytes).unwrap();

        let decoded = decompress_lz4_frame_with_limit(&compressed[0], &path, first.len()).unwrap();
        assert_eq!(decoded, first);
        assert!(decoded.capacity() <= first.len());

        let error = parse_aedat4_with_limits(
            &path,
            &AtomicBool::new(false),
            first.len(),
            MAX_ACCUMULATED_EVENTS,
        )
        .expect_err("the second packet must stop before growing decoded output");
        assert!(
            error.to_string().contains("decoded output limit"),
            "{error}"
        );

        let error = parse_aedat4_with_limits(
            &path,
            &AtomicBool::new(false),
            first.len() + second.len(),
            1,
        )
        .expect_err("the second packet must fail before reserving a second event");
        assert!(error.to_string().contains("1-event"), "{error}");

        let (events, _, _) = parse_aedat4_with_limits(
            &path,
            &AtomicBool::new(false),
            first.len() + second.len(),
            2,
        )
        .expect("ordinary packets within both limits still decode");
        assert_eq!(events.len(), 2);
        assert!(
            events.capacity() <= 2,
            "multi-packet reservations must respect the event capacity cap: {}",
            events.capacity()
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn lz4_block_decompressor_handles_overlapping_matches_and_errors_on_zstd() {
        // Test LZ4 block with literals "ab" + match(offset=2, len=6 -> match_len-4 = 2) => "abababab"
        let block = vec![(2_u8 << 4) | 2, b'a', b'b', 2, 0];
        let mut frame = Vec::new();
        frame.extend_from_slice(&LZ4_FRAME_MAGIC.to_le_bytes());
        frame.extend_from_slice(&[0x60, 0x40, 0x00]);
        frame.extend_from_slice(&(block.len() as u32).to_le_bytes());
        frame.extend_from_slice(&block);
        frame.extend_from_slice(&0_u32.to_le_bytes());
        let dummy = temp_aedat4("lz4match");
        let decoded = decompress_lz4_frame(&frame, &dummy).unwrap();
        assert_eq!(decoded, b"abababab");

        let tiny_frame = build_lz4_compressed_frame(b"hello!");
        assert_eq!(
            decompress_lz4_frame(&tiny_frame, &dummy).unwrap(),
            b"hello!"
        );

        // ZSTD reports an explicit actionable error
        let zstd_path = temp_aedat4("zstd");
        let io_header = build_io_header_fb(3, -1, "");
        let mut zstd_bytes = Vec::new();
        zstd_bytes.extend_from_slice(AEDAT4_MAGIC);
        zstd_bytes.extend_from_slice(&(io_header.len() as u32).to_le_bytes());
        zstd_bytes.extend_from_slice(&io_header);
        fs::write(&zstd_path, zstd_bytes).unwrap();
        let err = parse_aedat4(&zstd_path, &AtomicBool::new(false)).unwrap_err();
        assert!(err.to_string().contains("ZSTD"), "{err}");
        fs::remove_file(zstd_path).unwrap();
    }
}
