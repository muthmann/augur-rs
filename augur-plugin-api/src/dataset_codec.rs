use crate::{
    Image2dV1, RgbImage2dV1, Series1dLine, Series1dPoint, Series1dV1, TableColumnData,
    TableColumnValues, TableDatasetV1,
};

pub const DATASET_BINARY_MAGIC: &[u8; 4] = b"AGD1";
const KIND_IMAGE2D_F32: u8 = 1;
const KIND_TABLE_COLUMNAR: u8 = 2;
const KIND_SERIES1D_F64: u8 = 3;
const KIND_IMAGE2D_RGB8: u8 = 4;

const COL_U64: u8 = 1;
const COL_I64: u8 = 2;
const COL_F64: u8 = 3;
const COL_STRING: u8 = 4;
const COL_BOOL: u8 = 5;

pub fn is_binary_dataset(bytes: &[u8]) -> bool {
    bytes.len() >= 5 && &bytes[..4] == DATASET_BINARY_MAGIC
}

pub fn encode_image2d_binary(image: &Image2dV1) -> Result<Vec<u8>, String> {
    image.validate()?;
    let pixel_bytes = image
        .pixels
        .len()
        .checked_mul(4)
        .ok_or_else(|| "image byte size overflow".to_owned())?;
    let total = 13usize
        .checked_add(pixel_bytes)
        .ok_or_else(|| "image buffer size overflow".to_owned())?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(DATASET_BINARY_MAGIC);
    out.push(KIND_IMAGE2D_F32);
    out.extend_from_slice(&image.width.to_le_bytes());
    out.extend_from_slice(&image.height.to_le_bytes());
    for &px in &image.pixels {
        out.extend_from_slice(&px.to_le_bytes());
    }
    Ok(out)
}

pub fn decode_image2d(bytes: &[u8]) -> Result<Image2dV1, String> {
    if !is_binary_dataset(bytes) {
        return serde_json::from_slice(bytes)
            .map_err(|err| format!("image dataset JSON is invalid: {err}"));
    }

    let mut reader = Reader::new(bytes);
    reader.expect_header(KIND_IMAGE2D_F32, "image2d")?;
    let width = reader.read_u32_le()?;
    let height = reader.read_u32_le()?;
    let count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "image dimensions overflow".to_owned())?;
    let expected_bytes = count
        .checked_mul(4)
        .ok_or_else(|| "image pixel byte count overflow".to_owned())?;
    if reader.remaining() != expected_bytes {
        return Err(format!(
            "binary image2d payload length {} does not match {}x{} ({expected_bytes} bytes)",
            reader.remaining(),
            width,
            height
        ));
    }
    let mut pixels = Vec::with_capacity(count);
    for _ in 0..count {
        pixels.push(reader.read_f32_le()?);
    }
    Image2dV1::new(width, height, pixels)
}

/// Layout after the magic and kind byte: `width: u32`, `height: u32`,
/// `has_time_span: u8`, then `start_us: u64` and `end_us: u64` when it is 1,
/// then `width * height * 3` bytes. All integers little-endian.
pub fn encode_rgb_image2d_binary(image: &RgbImage2dV1) -> Result<Vec<u8>, String> {
    image.validate()?;
    let mut out = Vec::with_capacity(30 + image.pixels.len());
    out.extend_from_slice(DATASET_BINARY_MAGIC);
    out.push(KIND_IMAGE2D_RGB8);
    out.extend_from_slice(&image.width.to_le_bytes());
    out.extend_from_slice(&image.height.to_le_bytes());
    out.push(u8::from(image.time_span_us.is_some()));
    for bound in image.time_span_us.iter().flatten() {
        out.extend_from_slice(&bound.to_le_bytes());
    }
    out.extend_from_slice(&image.pixels);
    Ok(out)
}

pub fn decode_rgb_image2d(bytes: &[u8]) -> Result<RgbImage2dV1, String> {
    if !is_binary_dataset(bytes) {
        return serde_json::from_slice(bytes)
            .map_err(|err| format!("RGB image dataset JSON is invalid: {err}"));
    }

    let mut reader = Reader::new(bytes);
    reader.expect_header(KIND_IMAGE2D_RGB8, "rgb image2d")?;
    let width = reader.read_u32_le()?;
    let height = reader.read_u32_le()?;
    let time_span_us = match reader.read_u8()? {
        0 => None,
        1 => Some([reader.read_u64_le()?, reader.read_u64_le()?]),
        other => return Err(format!("RGB image has an unknown time span flag {other}")),
    };
    let image = RgbImage2dV1 {
        width,
        height,
        pixels: bytes[bytes.len() - reader.remaining()..].to_vec(),
        time_span_us,
    };
    image.validate()?;
    Ok(image)
}

pub fn encode_table_binary(table: &TableDatasetV1) -> Result<Vec<u8>, String> {
    let row_count = table.row_count();
    if table.columns.iter().any(|col| col.len() != row_count) {
        return Err("all table columns must have identical lengths".into());
    }
    let col_count_u32 = u32::try_from(table.columns.len())
        .map_err(|_| "table column count exceeds u32".to_owned())?;
    let row_count_u32 =
        u32::try_from(row_count).map_err(|_| "table row count exceeds u32".to_owned())?;

    let mut out = Vec::with_capacity(13 + table.columns.len() * 16);
    out.extend_from_slice(DATASET_BINARY_MAGIC);
    out.push(KIND_TABLE_COLUMNAR);
    out.extend_from_slice(&col_count_u32.to_le_bytes());
    out.extend_from_slice(&row_count_u32.to_le_bytes());

    for col in &table.columns {
        write_str(&mut out, &col.column_id)?;
        match &col.values {
            TableColumnValues::U64(values) => {
                out.push(COL_U64);
                for &v in values {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            TableColumnValues::I64(values) => {
                out.push(COL_I64);
                for &v in values {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            TableColumnValues::F64(values) => {
                out.push(COL_F64);
                for &v in values {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            TableColumnValues::String(values) => {
                out.push(COL_STRING);
                for s in values {
                    write_str(&mut out, s)?;
                }
            }
            TableColumnValues::Bool(values) => {
                out.push(COL_BOOL);
                for &b in values {
                    out.push(u8::from(b));
                }
            }
        }
    }

    Ok(out)
}

pub fn decode_table(bytes: &[u8]) -> Result<TableDatasetV1, String> {
    if !is_binary_dataset(bytes) {
        return serde_json::from_slice(bytes)
            .map_err(|err| format!("table dataset JSON is invalid: {err}"));
    }

    let mut reader = Reader::new(bytes);
    reader.expect_header(KIND_TABLE_COLUMNAR, "table")?;
    let col_count = reader.read_u32_le()? as usize;
    let row_count = reader.read_u32_le()? as usize;
    if col_count > reader.remaining() {
        return Err("binary table column count exceeds remaining payload".into());
    }

    let mut columns = Vec::with_capacity(col_count);
    for _ in 0..col_count {
        let column_id = reader.read_string()?;
        let tag = reader.read_u8()?;
        let values = match tag {
            COL_U64 => {
                let need = row_count
                    .checked_mul(8)
                    .ok_or_else(|| "u64 column size overflow".to_owned())?;
                if reader.remaining() < need {
                    return Err("truncated u64 table column".into());
                }
                let mut vec = Vec::with_capacity(row_count);
                for _ in 0..row_count {
                    vec.push(reader.read_u64_le()?);
                }
                TableColumnValues::U64(vec)
            }
            COL_I64 => {
                let need = row_count
                    .checked_mul(8)
                    .ok_or_else(|| "i64 column size overflow".to_owned())?;
                if reader.remaining() < need {
                    return Err("truncated i64 table column".into());
                }
                let mut vec = Vec::with_capacity(row_count);
                for _ in 0..row_count {
                    vec.push(reader.read_i64_le()?);
                }
                TableColumnValues::I64(vec)
            }
            COL_F64 => {
                let need = row_count
                    .checked_mul(8)
                    .ok_or_else(|| "f64 column size overflow".to_owned())?;
                if reader.remaining() < need {
                    return Err("truncated f64 table column".into());
                }
                let mut vec = Vec::with_capacity(row_count);
                for _ in 0..row_count {
                    vec.push(reader.read_f64_le()?);
                }
                TableColumnValues::F64(vec)
            }
            COL_STRING => {
                let need = row_count
                    .checked_mul(4)
                    .ok_or_else(|| "string column size overflow".to_owned())?;
                if reader.remaining() < need {
                    return Err("truncated string table column".into());
                }
                let mut vec = Vec::with_capacity(row_count);
                for _ in 0..row_count {
                    vec.push(reader.read_string()?);
                }
                TableColumnValues::String(vec)
            }
            COL_BOOL => {
                if reader.remaining() < row_count {
                    return Err("truncated bool table column".into());
                }
                let mut vec = Vec::with_capacity(row_count);
                for _ in 0..row_count {
                    let b = reader.read_u8()?;
                    match b {
                        0 => vec.push(false),
                        1 => vec.push(true),
                        other => return Err(format!("invalid bool value {other} in table column")),
                    }
                }
                TableColumnValues::Bool(vec)
            }
            other => return Err(format!("unknown binary table column type tag {other}")),
        };
        columns.push(TableColumnData { column_id, values });
    }
    reader.ensure_eof("table")?;
    TableDatasetV1::new(columns)
}

pub fn encode_series1d_binary(series: &Series1dV1) -> Result<Vec<u8>, String> {
    let line_count = u32::try_from(series.lines.len())
        .map_err(|_| "series line count exceeds u32".to_owned())?;
    let mut out = Vec::with_capacity(32 + series.total_points() * 16);
    out.extend_from_slice(DATASET_BINARY_MAGIC);
    out.push(KIND_SERIES1D_F64);
    write_str(&mut out, &series.x_label)?;
    write_str(&mut out, &series.y_label)?;
    out.extend_from_slice(&line_count.to_le_bytes());

    for line in &series.lines {
        write_str(&mut out, &line.name)?;
        let point_count = u32::try_from(line.points.len())
            .map_err(|_| "series point count exceeds u32".to_owned())?;
        out.extend_from_slice(&point_count.to_le_bytes());
        for pt in &line.points {
            out.extend_from_slice(&pt.x.to_le_bytes());
            out.extend_from_slice(&pt.y.to_le_bytes());
        }
    }

    Ok(out)
}

pub fn decode_series1d(bytes: &[u8]) -> Result<Series1dV1, String> {
    if !is_binary_dataset(bytes) {
        return serde_json::from_slice(bytes)
            .map_err(|err| format!("series dataset JSON is invalid: {err}"));
    }

    let mut reader = Reader::new(bytes);
    reader.expect_header(KIND_SERIES1D_F64, "series1d")?;
    let x_label = reader.read_string()?;
    let y_label = reader.read_string()?;
    let line_count = reader.read_u32_le()? as usize;
    if line_count > reader.remaining() {
        return Err("binary series1d line count exceeds remaining payload".into());
    }

    let mut lines = Vec::with_capacity(line_count);
    for _ in 0..line_count {
        let name = reader.read_string()?;
        let point_count = reader.read_u32_le()? as usize;
        let need = point_count
            .checked_mul(16)
            .ok_or_else(|| "series1d point byte count overflow".to_owned())?;
        if reader.remaining() < need {
            return Err("truncated binary series1d points".into());
        }
        let mut points = Vec::with_capacity(point_count);
        for _ in 0..point_count {
            let x = reader.read_f64_le()?;
            let y = reader.read_f64_le()?;
            points.push(Series1dPoint { x, y });
        }
        lines.push(Series1dLine { name, points });
    }
    reader.ensure_eof("series1d")?;
    Ok(Series1dV1 {
        x_label,
        y_label,
        lines,
    })
}

fn write_str(out: &mut Vec<u8>, s: &str) -> Result<(), String> {
    let len = u32::try_from(s.len()).map_err(|_| "string length exceeds u32".to_owned())?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn expect_header(&mut self, expected_kind: u8, label: &str) -> Result<(), String> {
        let magic = self.read_bytes(4)?;
        if magic != DATASET_BINARY_MAGIC {
            return Err(format!("invalid binary dataset magic for {label}"));
        }
        let kind = self.read_u8()?;
        if kind != expected_kind {
            return Err(format!(
                "binary dataset kind mismatch for {label}: got {kind}, expected {expected_kind}"
            ));
        }
        Ok(())
    }

    fn ensure_eof(&self, label: &str) -> Result<(), String> {
        if self.pos != self.bytes.len() {
            return Err(format!(
                "unexpected trailing bytes in binary {label} payload ({} bytes remaining)",
                self.remaining()
            ));
        }
        Ok(())
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "binary dataset offset overflow".to_owned())?;
        if end > self.bytes.len() {
            return Err("unexpected end of binary dataset payload".into());
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u32_le(&mut self) -> Result<u32, String> {
        let b: [u8; 4] = self
            .read_bytes(4)?
            .try_into()
            .map_err(|_| "short u32".to_owned())?;
        Ok(u32::from_le_bytes(b))
    }

    fn read_u64_le(&mut self) -> Result<u64, String> {
        let b: [u8; 8] = self
            .read_bytes(8)?
            .try_into()
            .map_err(|_| "short u64".to_owned())?;
        Ok(u64::from_le_bytes(b))
    }

    fn read_i64_le(&mut self) -> Result<i64, String> {
        let b: [u8; 8] = self
            .read_bytes(8)?
            .try_into()
            .map_err(|_| "short i64".to_owned())?;
        Ok(i64::from_le_bytes(b))
    }

    fn read_f32_le(&mut self) -> Result<f32, String> {
        let b: [u8; 4] = self
            .read_bytes(4)?
            .try_into()
            .map_err(|_| "short f32".to_owned())?;
        Ok(f32::from_le_bytes(b))
    }

    fn read_f64_le(&mut self) -> Result<f64, String> {
        let b: [u8; 8] = self
            .read_bytes(8)?
            .try_into()
            .map_err(|_| "short f64".to_owned())?;
        Ok(f64::from_le_bytes(b))
    }

    fn read_string(&mut self) -> Result<String, String> {
        let len = self.read_u32_le()? as usize;
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|err| format!("invalid UTF-8 in binary dataset: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image2d_round_trips_binary_and_falls_back_to_json() {
        let image = Image2dV1::new(2, 3, vec![1.0, 2.5, -3.0, 4.25, 0.0, 9.5]).unwrap();
        let bin = encode_image2d_binary(&image).expect("encode binary");
        assert!(is_binary_dataset(&bin));
        assert_eq!(decode_image2d(&bin).expect("decode binary"), image);

        let json = serde_json::to_vec(&image).expect("encode json");
        assert!(!is_binary_dataset(&json));
        assert_eq!(decode_image2d(&json).expect("decode json"), image);
    }

    #[test]
    fn rgb_image_round_trips_with_and_without_a_time_span() {
        let plain = RgbImage2dV1::new(2, 1, vec![255, 0, 0, 0, 0, 255]).unwrap();
        let timed = plain.clone().with_time_span_us(1_000, 11_000);
        for image in [plain, timed] {
            let bin = encode_rgb_image2d_binary(&image).expect("encode binary");
            assert!(is_binary_dataset(&bin));
            assert_eq!(decode_rgb_image2d(&bin).expect("decode binary"), image);
            let json = serde_json::to_vec(&image).expect("encode json");
            assert_eq!(decode_rgb_image2d(&json).expect("decode json"), image);
        }
    }

    #[test]
    fn rgb_image_rejects_wrong_sizes_kinds_and_reversed_time() {
        assert!(RgbImage2dV1::new(2, 2, vec![0; 11]).is_err());
        assert!(RgbImage2dV1::new(0, 2, Vec::new()).is_err());
        let image = RgbImage2dV1::new(2, 2, vec![7; 12]).unwrap();
        assert!(encode_rgb_image2d_binary(&image.clone().with_time_span_us(5, 4)).is_err());

        let bin = encode_rgb_image2d_binary(&image).unwrap();
        assert!(decode_rgb_image2d(&bin[..bin.len() - 1]).is_err());
        assert!(decode_image2d(&bin).unwrap_err().contains("kind mismatch"));
        let mut trailing = bin.clone();
        trailing.push(0);
        assert!(decode_rgb_image2d(&trailing).is_err());
        let mut forged = bin;
        forged[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        forged[9..13].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_rgb_image2d(&forged).is_err());
    }

    #[test]
    fn table_round_trips_all_column_types_in_binary_and_json() {
        let table = TableDatasetV1::new(vec![
            TableColumnData {
                column_id: "frame".into(),
                values: TableColumnValues::U64(vec![10, 20]),
            },
            TableColumnData {
                column_id: "delta".into(),
                values: TableColumnValues::I64(vec![-5, 15]),
            },
            TableColumnData {
                column_id: "score".into(),
                values: TableColumnValues::F64(vec![1.25, 2.75]),
            },
            TableColumnData {
                column_id: "label".into(),
                values: TableColumnValues::String(vec!["alpha".into(), "beta".into()]),
            },
            TableColumnData {
                column_id: "valid".into(),
                values: TableColumnValues::Bool(vec![true, false]),
            },
        ])
        .unwrap();

        let bin = encode_table_binary(&table).expect("encode table binary");
        assert!(is_binary_dataset(&bin));
        assert_eq!(decode_table(&bin).expect("decode table binary"), table);

        let json = serde_json::to_vec(&table).expect("encode table json");
        assert_eq!(decode_table(&json).expect("decode table json"), table);
    }

    #[test]
    fn series1d_round_trips_binary_and_json() {
        let series = Series1dV1 {
            x_label: "Time [s]".into(),
            y_label: "Events/s".into(),
            lines: vec![Series1dLine {
                name: "Total".into(),
                points: vec![
                    Series1dPoint { x: 0.0, y: 100.0 },
                    Series1dPoint { x: 0.5, y: 250.5 },
                ],
            }],
        };

        let bin = encode_series1d_binary(&series).expect("encode series binary");
        assert!(is_binary_dataset(&bin));
        assert_eq!(decode_series1d(&bin).expect("decode series binary"), series);

        let json = serde_json::to_vec(&series).expect("encode series json");
        assert_eq!(decode_series1d(&json).expect("decode series json"), series);
    }

    #[test]
    fn binary_decoders_reject_truncated_wrong_kind_and_forged_lengths() {
        let image = Image2dV1::new(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        let img_bin = encode_image2d_binary(&image).unwrap();

        assert!(decode_image2d(&img_bin[..img_bin.len() - 1]).is_err());
        assert!(decode_table(&img_bin)
            .expect_err("wrong kind")
            .contains("kind mismatch"));

        // Forged huge width/height on short payload.
        let mut forged = Vec::new();
        forged.extend_from_slice(DATASET_BINARY_MAGIC);
        forged.push(KIND_IMAGE2D_F32);
        forged.extend_from_slice(&u32::MAX.to_le_bytes());
        forged.extend_from_slice(&1u32.to_le_bytes());
        assert!(decode_image2d(&forged).is_err());

        // Trailing garbage.
        let mut trailing = img_bin;
        trailing.push(0);
        assert!(decode_image2d(&trailing).is_err());
    }
}
