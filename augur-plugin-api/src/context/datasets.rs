use serde::{de::Error as _, Deserialize, Deserializer, Serialize};

use super::{TableSchema, TableValueType};
use crate::dataset_codec;

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct TableDatasetV1 {
    pub columns: Vec<TableColumnData>,
}

impl TableDatasetV1 {
    pub fn to_binary(&self) -> Result<Vec<u8>, String> {
        dataset_codec::encode_table_binary(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        dataset_codec::decode_table(bytes)
    }

    pub fn new(columns: Vec<TableColumnData>) -> Result<Self, String> {
        let expected = columns.first().map(TableColumnData::len).unwrap_or(0);
        if columns.iter().any(|column| column.len() != expected) {
            return Err("all table columns must have identical lengths".into());
        }
        Ok(Self { columns })
    }

    pub fn row_count(&self) -> usize {
        self.columns.first().map(TableColumnData::len).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.row_count() == 0
    }

    pub fn column(&self, id: &str) -> Option<&TableColumnData> {
        self.columns.iter().find(|column| column.column_id == id)
    }

    pub fn validate_against_schema(&self, schema: &TableSchema) -> Result<(), String> {
        if self.columns.len() != schema.columns.len() {
            return Err(format!(
                "dataset column count {} does not match schema column count {}",
                self.columns.len(),
                schema.columns.len()
            ));
        }

        let column_map: std::collections::HashMap<&str, &TableColumnData> = self
            .columns
            .iter()
            .map(|c| (c.column_id.as_str(), c))
            .collect();

        for schema_column in &schema.columns {
            let Some(column) = column_map.get(schema_column.id.as_str()) else {
                return Err(format!(
                    "dataset is missing schema column {}",
                    schema_column.id
                ));
            };
            if column.values.value_type() != schema_column.value_type {
                return Err(format!(
                    "dataset column {} has type {:?}, expected {:?}",
                    schema_column.id,
                    column.values.value_type(),
                    schema_column.value_type
                ));
            }
        }

        let schema_ids: std::collections::HashSet<&str> =
            schema.columns.iter().map(|c| c.id.as_str()).collect();
        for column in &self.columns {
            if !schema_ids.contains(column.column_id.as_str()) {
                return Err(format!(
                    "dataset contains unknown column {}",
                    column.column_id
                ));
            }
        }

        Ok(())
    }
}

impl<'de> Deserialize<'de> for TableDatasetV1 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawTableDatasetV1 {
            columns: Vec<TableColumnData>,
        }

        let raw = RawTableDatasetV1::deserialize(deserializer)?;
        Self::new(raw.columns).map_err(D::Error::custom)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TableColumnData {
    pub column_id: String,
    pub values: TableColumnValues,
}

impl TableColumnData {
    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "value_type", content = "values", rename_all = "snake_case")]
pub enum TableColumnValues {
    U64(Vec<u64>),
    I64(Vec<i64>),
    F64(Vec<f64>),
    String(Vec<String>),
    Bool(Vec<bool>),
}

impl TableColumnValues {
    pub fn len(&self) -> usize {
        match self {
            Self::U64(values) => values.len(),
            Self::I64(values) => values.len(),
            Self::F64(values) => values.len(),
            Self::String(values) => values.len(),
            Self::Bool(values) => values.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn value_type(&self) -> TableValueType {
        match self {
            Self::U64(_) => TableValueType::U64,
            Self::I64(_) => TableValueType::I64,
            Self::F64(_) => TableValueType::F64,
            Self::String(_) => TableValueType::String,
            Self::Bool(_) => TableValueType::Bool,
        }
    }

    pub fn numeric_value(&self, index: usize) -> Option<f64> {
        match self {
            Self::U64(values) => values.get(index).copied().map(|v| v as f64),
            Self::I64(values) => values.get(index).copied().map(|v| v as f64),
            Self::F64(values) => values.get(index).copied(),
            Self::String(_) | Self::Bool(_) => None,
        }
    }

    pub fn display_value(&self, index: usize) -> Option<String> {
        match self {
            Self::U64(values) => values.get(index).map(ToString::to_string),
            Self::I64(values) => values.get(index).map(ToString::to_string),
            Self::F64(values) => values.get(index).map(|value| format!("{value:.4}")),
            Self::String(values) => values.get(index).cloned(),
            Self::Bool(values) => values.get(index).map(ToString::to_string),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Image2dV1 {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<f32>,
}

impl Image2dV1 {
    pub fn to_binary(&self) -> Result<Vec<u8>, String> {
        dataset_codec::encode_image2d_binary(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        dataset_codec::decode_image2d(bytes)
    }

    pub fn new(width: u32, height: u32, pixels: Vec<f32>) -> Result<Self, String> {
        let image = Self {
            width,
            height,
            pixels,
        };
        image.validate()?;
        Ok(image)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.width == 0 || self.height == 0 {
            return Err("image dimensions must be greater than zero".into());
        }

        let expected = self.width as usize * self.height as usize;
        if self.pixels.len() != expected {
            return Err(format!(
                "image pixel count {} does not match {}x{} dimensions",
                self.pixels.len(),
                self.width,
                self.height
            ));
        }

        Ok(())
    }

    pub fn size(&self) -> [usize; 2] {
        [self.width as usize, self.height as usize]
    }

    pub fn is_empty(&self) -> bool {
        self.pixels.is_empty()
    }
}

impl<'de> Deserialize<'de> for Image2dV1 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawImage2dV1 {
            width: u32,
            height: u32,
            pixels: Vec<f32>,
        }

        let raw = RawImage2dV1::deserialize(deserializer)?;
        Self::new(raw.width, raw.height, raw.pixels).map_err(D::Error::custom)
    }
}

/// Colour image whose pixels the plugin has already rendered.
///
/// Use it when the picture carries more than one quantity (polarity and age,
/// flow direction and speed) or when the plugin's own colours matter. For a
/// scalar field prefer [`Image2dV1`], where the user picks contrast and colour
/// map.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RgbImage2dV1 {
    pub width: u32,
    pub height: u32,
    /// Row-major `R, G, B` bytes, `width * height * 3` in total.
    pub pixels: Vec<u8>,
    /// Half-open sensor time range `[start, end)` in µs that the image shows.
    /// The host displays it, so a picture that lags behind the preview is
    /// recognisable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_span_us: Option<[u64; 2]>,
}

impl RgbImage2dV1 {
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, String> {
        let image = Self {
            width,
            height,
            pixels,
            time_span_us: None,
        };
        image.validate()?;
        Ok(image)
    }

    pub fn with_time_span_us(mut self, start_us: u64, end_us: u64) -> Self {
        self.time_span_us = Some([start_us, end_us]);
        self
    }

    pub fn to_binary(&self) -> Result<Vec<u8>, String> {
        dataset_codec::encode_rgb_image2d_binary(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        dataset_codec::decode_rgb_image2d(bytes)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.width == 0 || self.height == 0 {
            return Err("image dimensions must be greater than zero".into());
        }
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|count| count.checked_mul(3))
            .ok_or_else(|| "image dimensions overflow".to_owned())?;
        if self.pixels.len() != expected {
            return Err(format!(
                "RGB image has {} bytes, but {}x{} pixels need {expected}",
                self.pixels.len(),
                self.width,
                self.height
            ));
        }
        if let Some([start, end]) = self.time_span_us {
            if end < start {
                return Err(format!("image time span [{start}, {end}) µs is reversed"));
            }
        }
        Ok(())
    }

    pub fn size(&self) -> [usize; 2] {
        [self.width as usize, self.height as usize]
    }
}

impl<'de> Deserialize<'de> for RgbImage2dV1 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawRgbImage2dV1 {
            width: u32,
            height: u32,
            pixels: Vec<u8>,
            #[serde(default)]
            time_span_us: Option<[u64; 2]>,
        }

        let raw = RawRgbImage2dV1::deserialize(deserializer)?;
        let image = Self {
            width: raw.width,
            height: raw.height,
            pixels: raw.pixels,
            time_span_us: raw.time_span_us,
        };
        image.validate().map_err(D::Error::custom)?;
        Ok(image)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Series1dPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Series1dLine {
    pub name: String,
    pub points: Vec<Series1dPoint>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Series1dV1 {
    pub x_label: String,
    pub y_label: String,
    pub lines: Vec<Series1dLine>,
}

impl Series1dV1 {
    pub fn to_binary(&self) -> Result<Vec<u8>, String> {
        dataset_codec::encode_series1d_binary(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        dataset_codec::decode_series1d(bytes)
    }

    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|line| line.points.is_empty())
    }

    pub fn total_points(&self) -> usize {
        self.lines.iter().map(|line| line.points.len()).sum()
    }
}
