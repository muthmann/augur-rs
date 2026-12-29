use std::{collections::HashMap, sync::Arc};

use augur_plugin_api::{
    HostDatasetDescriptor, HostDatasetKind, HostViewRegistry, Image2dV1, RgbImage2dV1, Series1dV1,
    TableDatasetV1,
};

/// A host-view dataset decoded once on the worker thread. Payloads are
/// `Arc`-shared so re-publishing an unchanged dataset with each result is a
/// refcount bump instead of a serialize/clone/parse round-trip on the GUI
/// thread.
#[derive(Debug, Clone, PartialEq)]
pub enum HostDatasetSnapshot {
    Table(Arc<TableDatasetV1>),
    Image2d(Arc<Image2dV1>),
    Series1d(Arc<Series1dV1>),
    RgbImage2d(Arc<RgbImage2dV1>),
}

/// Decodes and validates a plugin-provided dataset payload against its
/// descriptor.
pub fn decode_dataset_snapshot(
    descriptor: &HostDatasetDescriptor,
    bytes: &[u8],
) -> Result<HostDatasetSnapshot, String> {
    match &descriptor.kind {
        HostDatasetKind::TableV1(schema) => {
            let dataset = TableDatasetV1::from_bytes(bytes)?;
            dataset.validate_against_schema(schema)?;
            Ok(HostDatasetSnapshot::Table(Arc::new(dataset)))
        }
        HostDatasetKind::Image2dV1 => {
            let dataset = Image2dV1::from_bytes(bytes)?;
            Ok(HostDatasetSnapshot::Image2d(Arc::new(dataset)))
        }
        HostDatasetKind::Series1dV1 => {
            let dataset = Series1dV1::from_bytes(bytes)?;
            Ok(HostDatasetSnapshot::Series1d(Arc::new(dataset)))
        }
        HostDatasetKind::RgbImage2dV1 => {
            let dataset = RgbImage2dV1::from_bytes(bytes)?;
            Ok(HostDatasetSnapshot::RgbImage2d(Arc::new(dataset)))
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveHostDatasetSnapshot {
    pub id: String,
    pub generation: u64,
    /// Decoded dataset (`None` when the plugin returned no data); decode and
    /// schema-validation failures carry the error message.
    pub payload: Option<Result<HostDatasetSnapshot, String>>,
}

/// Worker-side cache that skips fetching, decoding, and re-shipping dataset
/// payloads whose provider generation is unchanged. Generation `0` means
/// "no counter" and is refreshed on every collection pass.
#[derive(Debug, Default)]
pub struct HostSnapshotCache {
    entries: HashMap<(usize, String), CachedHostSnapshot>,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedHostSnapshot {
    pub(crate) generation: u64,
    pub(crate) payload: Option<Result<HostDatasetSnapshot, String>>,
}

/// Content-derived generation for providers that expose no counter. Never
/// returns `0`, which is reserved for "unknown".
pub(crate) fn content_generation(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    match hasher.finish() {
        0 => 1,
        other => other,
    }
}

impl HostSnapshotCache {
    /// Drops all cached payloads. Must be called whenever plugin instances
    /// are reconfigured, reloaded, or reset — a fresh instance may reuse
    /// generation numbers for different data.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns the *effective* generation and payload for `key`.
    ///
    /// A provider counter (`generation != 0`) short-circuits the fetch
    /// entirely. Providers without a counter are still fetched every pass —
    /// their bytes are the only way to tell whether anything changed — but the
    /// bytes are hashed into a stable effective generation, so an unchanged
    /// dataset skips JSON decoding here and, because the generation the GUI
    /// sees no longer flips to `0`, skips re-parsing downstream as well.
    pub(crate) fn resolve(
        &mut self,
        key: (usize, String),
        generation: u64,
        fetch_bytes: impl FnOnce() -> Result<Option<Vec<u8>>, String>,
        decode: impl FnOnce(&[u8]) -> Result<HostDatasetSnapshot, String>,
    ) -> (u64, Option<Result<HostDatasetSnapshot, String>>) {
        if generation != 0 {
            if let Some(cached) = self.entries.get(&key) {
                if cached.generation == generation {
                    return (generation, cached.payload.clone());
                }
            }
        }

        let (effective, payload) = match fetch_bytes() {
            Ok(Some(bytes)) => {
                let effective = if generation != 0 {
                    generation
                } else {
                    content_generation(&bytes)
                };
                if let Some(cached) = self.entries.get(&key) {
                    if cached.generation == effective {
                        return (effective, cached.payload.clone());
                    }
                }
                (effective, Some(decode(&bytes)))
            }
            Ok(None) => (generation, None),
            Err(err) => (generation, Some(Err(err))),
        };
        self.entries.insert(
            key,
            CachedHostSnapshot {
                generation: effective,
                payload: payload.clone(),
            },
        );
        (effective, payload)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LivePluginHostSnapshot {
    pub index: usize,
    pub name: String,
    pub registry: Option<HostViewRegistry>,
    pub datasets: Vec<LiveHostDatasetSnapshot>,
    pub warning: Option<String>,
}
