use serde::{de::Error as _, Deserialize, Deserializer, Serialize};

use super::{HostActionDescriptor, TableColumnValues, TableDatasetV1};
use crate::MarkerShape;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct HostViewRegistry {
    pub datasets: Vec<HostDatasetDescriptor>,
    pub views: Vec<HostViewDescriptor>,
    /// Plugin/dataset/row/group-scoped actions plugins offer to the host.
    /// When triggered, the host delivers a [`PluginActionRequest`] directly
    /// to [`Plugin::on_action`](crate::Plugin::on_action).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<HostActionDescriptor>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct HostDatasetDescriptor {
    pub id: String,
    pub title: String,
    pub kind: HostDatasetKind,
    pub empty_message: String,
    pub display: Option<HostDatasetDisplayMetadata>,
    /// Declarative relations that let the host resolve row-to-row links
    /// across datasets without hand-wired joins (e.g., a localization's
    /// `cluster_id` → the matching candidate-event row).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<HostDatasetRelation>,
}

/// Declares that rows of *this* dataset can be linked to rows of
/// `target_dataset_id` by matching `via_column` (on this dataset) against
/// `target_column` (on the target).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostDatasetRelation {
    pub target_dataset_id: String,
    pub via_column: String,
    pub target_column: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct HostViewDescriptor {
    pub id: String,
    pub title: String,
    pub dataset_id: String,
    pub placement: HostViewPlacement,
    pub kind: HostViewKind,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", content = "schema", rename_all = "snake_case")]
pub enum HostDatasetKind {
    TableV1(TableSchema),
    /// Scalar image; the host applies contrast and a colour map.
    Image2dV1,
    Series1dV1,
    /// Finished colour image; the host shows and exports the pixels unchanged.
    /// Payload: [`RgbImage2dV1`](crate::RgbImage2dV1).
    #[serde(rename = "rgb_image2d_v1")]
    RgbImage2dV1,
}

impl Default for HostDatasetKind {
    fn default() -> Self {
        Self::TableV1(TableSchema::default())
    }
}

impl HostDatasetKind {
    pub fn table_schema(&self) -> Option<&TableSchema> {
        match self {
            Self::TableV1(schema) => Some(schema),
            Self::Image2dV1 | Self::Series1dV1 | Self::RgbImage2dV1 => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostViewPlacement {
    #[default]
    AnalysisPanel,
    Window,
    /// Like [`Window`](Self::Window), and also offered in the mode menu of the
    /// main preview, where the user can choose it instead of the host's own
    /// picture. Needs [`HostViewKind::ImageWindow`] on a
    /// [`HostDatasetKind::RgbImage2dV1`] dataset that covers the whole sensor.
    Preview,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostViewKind {
    #[default]
    CompactTable,
    TableWindow,
    Density2dFromTable {
        x_column: String,
        y_column: String,
    },
    Scatter2dFromTable {
        x_column: String,
        y_column: String,
    },
    Scatter3dFromTable {
        x_column: String,
        y_column: String,
        z_column: String,
    },
    ImageWindow,
    LineSeriesWindow,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TableSchema {
    pub columns: Vec<TableColumn>,
    pub coordinate_space_2d: Option<TableCoordinateSpace2d>,
    pub coordinate_space_3d: Option<TableCoordinateSpace3d>,
    pub row_id_column: Option<String>,
    pub time_column: Option<String>,
    pub layer_id: Option<String>,
    pub semantic_label: Option<String>,
    /// Declarative provenance used by the host to derive a per-row anchor
    /// timestamp and visibility span from column values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<TableRowProvenance>,
    /// Per-column display hints keyed by column `id`. Additive — unknown
    /// entries are ignored. Exports always operate on raw column values,
    /// never on the formatted display strings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub column_display: Vec<TableColumnDisplayEntry>,
}

impl TableSchema {
    pub fn column(&self, id: &str) -> Option<&TableColumn> {
        self.columns.iter().find(|column| column.id == id)
    }

    /// Returns the display metadata registered for the given column id, if any.
    pub fn column_display(&self, column_id: &str) -> Option<&TableColumnDisplayMetadata> {
        self.column_display
            .iter()
            .find_map(|entry| (entry.column_id == column_id).then_some(&entry.display))
    }

    /// Resolve a single u64 value from a column for the given row.
    pub fn column_u64_at(&self, dataset: &TableDatasetV1, row: usize, name: &str) -> Option<u64> {
        let column = dataset.column(name)?;
        match &column.values {
            TableColumnValues::U64(values) => values.get(row).copied(),
            other => other
                .numeric_value(row)
                .map(|v| v.round().max(0.0).min(u64::MAX as f64) as u64),
        }
    }

    /// Resolve an anchor timestamp for a row using the declared provenance.
    /// Fallback order: `anchor_time_column` → midpoint of span → `time_column`.
    pub fn row_anchor_timestamp_us(&self, dataset: &TableDatasetV1, row: usize) -> Option<u64> {
        let provenance = self.provenance.as_ref();
        if let Some(column) = provenance.and_then(|p| p.anchor_time_column.as_deref()) {
            if let Some(ts) = self.column_u64_at(dataset, row, column) {
                return Some(ts);
            }
        }
        if let (Some(start_col), Some(end_col)) = (
            provenance.and_then(|p| p.span_start_column.as_deref()),
            provenance.and_then(|p| p.span_end_column.as_deref()),
        ) {
            if let (Some(start), Some(end)) = (
                self.column_u64_at(dataset, row, start_col),
                self.column_u64_at(dataset, row, end_col),
            ) {
                return Some(start + (end.saturating_sub(start)) / 2);
            }
        }
        if let Some(column) = self.time_column.as_deref() {
            return self.column_u64_at(dataset, row, column);
        }
        None
    }

    /// Span of a row `(start_us, end_us)` if declared; else `(anchor, anchor)`
    /// if the anchor resolves; else `None`. Both bounds inclusive.
    pub fn row_span_us(&self, dataset: &TableDatasetV1, row: usize) -> Option<(u64, u64)> {
        let provenance = self.provenance.as_ref();
        if let (Some(start_col), Some(end_col)) = (
            provenance.and_then(|p| p.span_start_column.as_deref()),
            provenance.and_then(|p| p.span_end_column.as_deref()),
        ) {
            if let (Some(start), Some(end)) = (
                self.column_u64_at(dataset, row, start_col),
                self.column_u64_at(dataset, row, end_col),
            ) {
                return Some((start, end));
            }
        }
        let anchor = self.row_anchor_timestamp_us(dataset, row)?;
        Some((anchor, anchor))
    }
}

/// Provenance hints that let the host derive anchor timestamps and spans
/// from row data without hard-coded column conventions. All columns are
/// referenced by id and are optional; the host falls back to
/// `TableSchema::time_column` when provenance is absent.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TableRowProvenance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_time_column: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span_start_column: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span_end_column: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TableColumnDisplayEntry {
    pub column_id: String,
    pub display: TableColumnDisplayMetadata,
}

/// UI-only display hints. Formatting never leaks into exports.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TableColumnDisplayMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<TableColumnDisplayFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width_priority: Option<TableColumnWidthPriority>,
    #[serde(default)]
    pub hide_in_compact: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Render this column as the summary card's headline field when a row
    /// is selected. At most one headline column is expected per schema.
    #[serde(default)]
    pub headline: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TableColumnDisplayFormat {
    /// u64/i64/f64 interpreted as µs. UI renders relative `mm:ss.uuu` (or
    /// absolute when the replay origin is unknown); raw value on hover and
    /// in CSV.
    TimestampMicros,
    /// f64 with a fixed number of decimal digits in the UI.
    FixedPrecision { digits: u8 },
    /// Opaque identifier — no thousands separators, monospace in UI.
    Identifier,
    /// Short category label — hoverable full value when truncated.
    Category,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TableColumnWidthPriority {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TableColumn {
    pub id: String,
    pub title: String,
    pub value_type: TableValueType,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TableValueType {
    U64,
    I64,
    #[default]
    F64,
    String,
    Bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TableCoordinateSpace2d {
    pub x_column: String,
    pub y_column: String,
    pub x_min: f64,
    pub x_max: f64,
    pub y_min: f64,
    pub y_max: f64,
}

impl<'de> Deserialize<'de> for TableCoordinateSpace2d {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawCoordinateSpace2d {
            x_column: String,
            y_column: String,
            x_min: f64,
            x_max: f64,
            y_min: f64,
            y_max: f64,
        }

        let raw = RawCoordinateSpace2d::deserialize(deserializer)?;
        if !raw.x_min.is_finite() || !raw.x_max.is_finite() || raw.x_min > raw.x_max {
            return Err(D::Error::custom(
                "x_min and x_max must be finite and x_min <= x_max",
            ));
        }
        if !raw.y_min.is_finite() || !raw.y_max.is_finite() || raw.y_min > raw.y_max {
            return Err(D::Error::custom(
                "y_min and y_max must be finite and y_min <= y_max",
            ));
        }

        Ok(Self {
            x_column: raw.x_column,
            y_column: raw.y_column,
            x_min: raw.x_min,
            x_max: raw.x_max,
            y_min: raw.y_min,
            y_max: raw.y_max,
        })
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TableCoordinateSpace3d {
    pub x_column: String,
    pub y_column: String,
    pub z_column: String,
    pub x_min: f64,
    pub x_max: f64,
    pub y_min: f64,
    pub y_max: f64,
    pub z_min: f64,
    pub z_max: f64,
}

impl<'de> Deserialize<'de> for TableCoordinateSpace3d {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawCoordinateSpace3d {
            x_column: String,
            y_column: String,
            z_column: String,
            x_min: f64,
            x_max: f64,
            y_min: f64,
            y_max: f64,
            z_min: f64,
            z_max: f64,
        }

        let raw = RawCoordinateSpace3d::deserialize(deserializer)?;
        if !raw.x_min.is_finite() || !raw.x_max.is_finite() || raw.x_min > raw.x_max {
            return Err(D::Error::custom(
                "x_min and x_max must be finite and x_min <= x_max",
            ));
        }
        if !raw.y_min.is_finite() || !raw.y_max.is_finite() || raw.y_min > raw.y_max {
            return Err(D::Error::custom(
                "y_min and y_max must be finite and y_min <= y_max",
            ));
        }
        if !raw.z_min.is_finite() || !raw.z_max.is_finite() || raw.z_min > raw.z_max {
            return Err(D::Error::custom(
                "z_min and z_max must be finite and z_min <= z_max",
            ));
        }

        Ok(Self {
            x_column: raw.x_column,
            y_column: raw.y_column,
            z_column: raw.z_column,
            x_min: raw.x_min,
            x_max: raw.x_max,
            y_min: raw.y_min,
            y_max: raw.y_max,
            z_min: raw.z_min,
            z_max: raw.z_max,
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct HostDatasetDisplayMetadata {
    pub layer_title: Option<String>,
    pub default_visibility: Option<bool>,
    pub default_color: Option<[u8; 4]>,
    pub default_marker_shape: Option<MarkerShape>,
    pub default_size: Option<f32>,
}
