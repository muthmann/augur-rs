use serde::{de::DeserializeOwned, Serialize};

use crate::{
    ffi::{
        AnalysisSeverity, ExecutionMode, FfiCdEvent, FfiColorRgba, FfiEventFrame,
        FfiEventStoreHandle, FfiExecutionContext, FfiExternalTriggerEvent, FfiMarkerOverlayItem,
        FfiOutputCallbacks, FfiPixel, FfiPluginContext, FfiPreviewFrame, FfiSlice, FfiString,
        MarkerShape, PluginCapabilities, PluginDiscontinuity, PluginInput, PluginStateKind,
    },
    settings::{SettingsSchema, StatusEntry},
    HostViewRegistry, PluginActionRequest, SensorMonitoringV1, StreamMetadata,
    CTX_SENSOR_MONITORING, CTX_STREAM_METADATA,
};

/// Owned view of the host-provided execution context.
///
/// Plugins with hardware side effects (serial ports, instruments) must gate
/// on [`ExecutionContext::hardware_effects_allowed`]: it is `true` only for
/// the active live-capture worker, never for replay, offline analysis, or
/// secondary GUI instances.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionContext {
    pub mode: ExecutionMode,
    pub effects_allowed: bool,
    pub session_id: Option<String>,
}

impl ExecutionContext {
    /// The most restrictive context: replay semantics, no effects.
    pub fn fail_closed() -> Self {
        Self {
            mode: ExecutionMode::Replay,
            effects_allowed: false,
            session_id: None,
        }
    }

    pub fn hardware_effects_allowed(&self) -> bool {
        self.mode == ExecutionMode::LiveCapture && self.effects_allowed
    }

    pub fn from_ffi(raw: &FfiExecutionContext) -> Self {
        Self {
            mode: raw.mode,
            effects_allowed: raw.effects_allowed != 0,
            session_id: unsafe { raw.session_id.as_str() }
                .ok()
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
        }
    }

    /// Borrows this context into its FFI representation. The returned value
    /// is only valid while `self` is alive (it borrows `session_id`).
    pub fn as_ffi(&self) -> FfiExecutionContext {
        FfiExecutionContext {
            mode: self.mode,
            effects_allowed: u8::from(self.effects_allowed),
            _reserved: [0; 7],
            session_id: self
                .session_id
                .as_deref()
                .map_or_else(FfiString::empty, FfiString::borrowed),
        }
    }
}

impl Default for ExecutionContext {
    fn default() -> Self {
        Self::fail_closed()
    }
}

pub struct PluginFrame<'a> {
    raw: &'a FfiPreviewFrame,
}

impl<'a> PluginFrame<'a> {
    pub fn new(raw: &'a FfiPreviewFrame) -> Self {
        Self { raw }
    }

    pub fn width(&self) -> u16 {
        self.raw.width
    }

    pub fn height(&self) -> u16 {
        self.raw.height
    }

    pub fn pixels(&self) -> &[u16] {
        unsafe { self.raw.pixels.as_slice() }
    }

    pub fn events(&self) -> &[FfiCdEvent] {
        unsafe { self.raw.events.as_slice() }
    }

    /// EVT3 `EXT_TRIGGER` edges inside this frame's window, camera-clock
    /// timestamps, in timestamp order. Live preview delivery is best-effort;
    /// replayed RAW recordings deliver exactly.
    pub fn external_triggers(&self) -> &[FfiExternalTriggerEvent] {
        unsafe { self.raw.external_triggers.as_slice() }
    }

    pub fn window_start_us(&self) -> u64 {
        self.raw.window_start_us
    }

    pub fn window_end_us(&self) -> u64 {
        self.raw.window_end_us
    }
}

pub struct HostOutput<'a> {
    raw: &'a mut FfiOutputCallbacks,
}

impl<'a> HostOutput<'a> {
    pub fn new(raw: &'a mut FfiOutputCallbacks) -> Self {
        Self { raw }
    }

    pub fn add_highlight_pixels(&mut self, pixels: &[FfiPixel], color: [u8; 4]) {
        if pixels.is_empty() {
            return;
        }
        let rgba = FfiColorRgba::from_rgba(color);
        let items: Vec<FfiMarkerOverlayItem> = pixels
            .iter()
            .map(|px| FfiMarkerOverlayItem {
                x: f32::from(px.x) + 0.5,
                y: f32::from(px.y) + 0.5,
                shape: MarkerShape::Box,
                size: 1.0,
                color: rgba,
                timestamp_us: 0,
                has_timestamp: false,
                stable_id: FfiString::empty(),
                source_dataset_id: FfiString::empty(),
                source_row_id: FfiString::empty(),
            })
            .collect();
        self.add_marker_overlay(&items, None, None, None);
    }

    pub fn add_crosshair_markers(&mut self, centers: &[(f32, f32)], color: [u8; 4], size: f32) {
        if centers.is_empty() {
            return;
        }
        let rgba = FfiColorRgba::from_rgba(color);
        let items: Vec<FfiMarkerOverlayItem> = centers
            .iter()
            .map(|&(x, y)| FfiMarkerOverlayItem {
                x,
                y,
                shape: MarkerShape::Cross,
                size,
                color: rgba,
                timestamp_us: 0,
                has_timestamp: false,
                stable_id: FfiString::empty(),
                source_dataset_id: FfiString::empty(),
                source_row_id: FfiString::empty(),
            })
            .collect();
        self.add_marker_overlay(&items, None, None, None);
    }

    pub fn add_marker_overlay(
        &mut self,
        markers: &[FfiMarkerOverlayItem],
        dataset_id: Option<&str>,
        layer_id: Option<&str>,
        source_label: Option<&str>,
    ) {
        unsafe {
            (self.raw.add_marker_overlay)(
                self.raw.ctx,
                FfiSlice::from_slice(markers),
                dataset_id.map_or_else(FfiString::empty, FfiString::from),
                layer_id.map_or_else(FfiString::empty, FfiString::from),
                source_label.map_or_else(FfiString::empty, FfiString::from),
            );
        }
    }

    pub fn add_warning(&mut self, source: &str, severity: AnalysisSeverity, message: &str) {
        unsafe {
            (self.raw.add_warning)(
                self.raw.ctx,
                FfiString::from(source),
                severity,
                FfiString::from(message),
            );
        }
    }
}

pub struct EventStoreHandle<'a> {
    raw: &'a FfiEventStoreHandle,
}

impl<'a> EventStoreHandle<'a> {
    pub fn new(raw: &'a FfiEventStoreHandle) -> Self {
        Self { raw }
    }

    pub fn frame_count(&self) -> usize {
        unsafe { (self.raw.frame_count)(self.raw.ctx) }
    }

    pub fn frame(&self, index: usize) -> Option<FfiEventFrame> {
        let mut out = FfiEventFrame::empty();
        let found = unsafe { (self.raw.frame_at)(self.raw.ctx, index, &mut out) };
        found.then_some(out)
    }

    pub fn frames(&self) -> Vec<FfiEventFrame> {
        let count = self.frame_count();
        let mut frames = Vec::with_capacity(count);
        for index in 0..count {
            if let Some(frame) = self.frame(index) {
                frames.push(frame);
            }
        }
        frames
    }

    pub fn frame_range_for_timestamps(&self, start_us: u64, end_us: u64) -> Option<(usize, usize)> {
        let mut out_start = 0usize;
        let mut out_end = 0usize;
        let found = unsafe {
            (self.raw.frame_range_for_timestamps)(
                self.raw.ctx,
                start_us,
                end_us,
                &mut out_start,
                &mut out_end,
            )
        };
        found.then_some((out_start, out_end))
    }

    pub fn frames_in_range(&self, start_us: u64, end_us: u64) -> Vec<FfiEventFrame> {
        let Some((start, end)) = self.frame_range_for_timestamps(start_us, end_us) else {
            return Vec::new();
        };

        let mut frames = Vec::with_capacity(end.saturating_sub(start));
        for index in start..end {
            if let Some(frame) = self.frame(index) {
                frames.push(frame);
            }
        }
        frames
    }

    pub fn collect_events_in_range(&self, start_us: u64, end_us: u64, out: &mut Vec<FfiCdEvent>) {
        out.clear();
        let Some((start, end)) = self.frame_range_for_timestamps(start_us, end_us) else {
            return;
        };

        let mut total_events = 0usize;
        for index in start..end {
            if let Some(frame) = self.frame(index) {
                total_events += unsafe { frame.as_slice() }.len();
            }
        }
        out.reserve(total_events);

        for index in start..end {
            let Some(frame) = self.frame(index) else {
                continue;
            };
            let events = unsafe { frame.as_slice() };
            out.extend_from_slice(augur_event_types::inclusive_window(
                events, start_us, end_us,
            ));
        }
    }

    pub fn oldest_timestamp_us(&self) -> u64 {
        unsafe { (self.raw.oldest_timestamp_us)(self.raw.ctx) }
    }
}

pub struct HostContext<'a> {
    raw: &'a mut FfiPluginContext,
}

impl<'a> HostContext<'a> {
    pub fn new(raw: &'a mut FfiPluginContext) -> Self {
        Self { raw }
    }

    /// The host-provided execution context for this invocation.
    pub fn execution(&self) -> ExecutionContext {
        let raw = &self.raw.execution;
        ExecutionContext {
            mode: raw.mode,
            effects_allowed: raw.effects_allowed != 0,
            session_id: unsafe { raw.session_id.as_str() }
                .ok()
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
        }
    }

    /// Host-published stream and sensor geometry/scale metadata for this pass.
    pub fn stream_metadata(&self) -> Option<StreamMetadata> {
        self.get(CTX_STREAM_METADATA).ok().flatten()
    }

    /// Absolute values measured by the sensor for this frame's capture.
    ///
    /// `None` whenever the host has nothing to report — replay, decoded
    /// imports, offline analysis runs, or a camera without a monitoring block.
    /// Treat it as optional context (logging, provenance, a sanity check on
    /// the light level); a plugin whose *results* depend on it would produce
    /// different answers live than in a deterministic offline re-run of the
    /// same recording.
    pub fn sensor_monitoring(&self) -> Option<SensorMonitoringV1> {
        self.get(CTX_SENSOR_MONITORING).ok().flatten()
    }

    pub fn publish_raw(&mut self, key: &str, value: &[u8]) {
        unsafe {
            (self.raw.publish)(
                self.raw.ctx,
                FfiString::from(key),
                FfiSlice::from_slice(value),
            );
        }
    }

    pub fn publish<T: Serialize>(&mut self, key: &str, value: &T) -> Result<(), serde_json::Error> {
        let json = serde_json::to_vec(value)?;
        self.publish_raw(key, &json);
        Ok(())
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, serde_json::Error> {
        self.get_with(self.raw.get, key)
    }

    pub fn publish_persistent_raw(&mut self, key: &str, value: &[u8]) {
        unsafe {
            (self.raw.publish_persistent)(
                self.raw.ctx,
                FfiString::from(key),
                FfiSlice::from_slice(value),
            );
        }
    }

    pub fn publish_persistent<T: Serialize>(
        &mut self,
        key: &str,
        value: &T,
    ) -> Result<(), serde_json::Error> {
        let json = serde_json::to_vec(value)?;
        self.publish_persistent_raw(key, &json);
        Ok(())
    }

    pub fn get_persistent<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<T>, serde_json::Error> {
        self.get_with(self.raw.get_persistent, key)
    }

    fn get_with<T: DeserializeOwned>(
        &self,
        callback: unsafe extern "C" fn(
            *mut std::ffi::c_void,
            FfiString,
            *mut *const u8,
            *mut usize,
        ) -> bool,
        key: &str,
    ) -> Result<Option<T>, serde_json::Error> {
        let mut out_ptr = std::ptr::null();
        let mut out_len = 0usize;
        let found = unsafe {
            callback(
                self.raw.ctx,
                FfiString::from(key),
                &mut out_ptr,
                &mut out_len,
            )
        };
        if !found || out_ptr.is_null() || out_len == 0 {
            return Ok(None);
        }

        let bytes = unsafe { std::slice::from_raw_parts(out_ptr, out_len) };
        serde_json::from_slice(bytes).map(Some)
    }
}

/// A worker-owned plugin instance.
///
/// Plugin instances are `Send`: after creation the host may move an instance to
/// its owning analysis worker or camera thread before invoking it. The host
/// serializes access to each instance, so implementations do not need to be
/// `Sync`, but they must not rely on remaining on their creation thread.
pub trait Plugin: Default + Send {
    fn name(&self) -> &'static str;

    fn description(&self) -> &'static str {
        ""
    }

    fn reset(&mut self);

    fn on_discontinuity(&mut self, reason: PluginDiscontinuity) {
        if reason != PluginDiscontinuity::Disabled
            && self.plugin_state_kind() == PluginStateKind::Accumulating
        {
            self.reset();
        }
    }

    fn input_kind(&self) -> PluginInput {
        PluginInput::FrameOnly
    }

    fn plugin_state_kind(&self) -> PluginStateKind {
        PluginStateKind::Accumulating
    }

    fn capabilities(&self) -> PluginCapabilities {
        PluginCapabilities::default()
    }

    /// Stable manifest plugin IDs that must run before this plugin when
    /// multiple plugins are active.
    fn dependencies(&self) -> &[&'static str] {
        &[]
    }

    fn process_frame(
        &mut self,
        frame: &PluginFrame<'_>,
        output: &mut HostOutput<'_>,
        context: &mut HostContext<'_>,
        event_store: &EventStoreHandle<'_>,
    );

    /// Invoked directly by the host when a user triggers a `SettingKind::Button`
    /// or `HostActionDescriptor` action.
    fn on_action(
        &mut self,
        _request: &PluginActionRequest,
        _execution: &ExecutionContext,
    ) -> Result<(), String> {
        Err("action not supported".into())
    }

    fn settings_schema(&self) -> SettingsSchema {
        SettingsSchema::default()
    }

    fn get_setting(&self, _key: &str) -> Option<serde_json::Value> {
        None
    }

    fn set_setting(&mut self, _key: &str, _value: serde_json::Value) -> Result<(), String> {
        Err("unknown setting".into())
    }

    fn status_entries(&self) -> Vec<StatusEntry> {
        Vec::new()
    }

    fn host_views(&self) -> HostViewRegistry {
        HostViewRegistry::default()
    }

    fn host_view_dataset(&self, _dataset_id: &str) -> Option<Vec<u8>> {
        None
    }

    fn host_view_dataset_generation(&self, _dataset_id: &str) -> u64 {
        0
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;

    use super::{EventStoreHandle, HostContext};
    use crate::{
        FfiCdEvent, FfiEventFrame, FfiEventStoreHandle, FfiPluginContext, FfiSlice, FfiString,
    };

    #[derive(Default)]
    struct TestEventStore {
        frames: Vec<(Vec<FfiCdEvent>, u64, u64)>,
    }

    impl TestEventStore {
        fn push_frame(&mut self, events: &[FfiCdEvent], start_us: u64, end_us: u64) {
            self.frames.push((events.to_vec(), start_us, end_us));
        }

        fn frame_count(&self) -> usize {
            self.frames.len()
        }

        fn frame(&self, index: usize) -> Option<FfiEventFrame> {
            let (events, start_us, end_us) = self.frames.get(index)?;
            Some(FfiEventFrame::from_slice(events, *start_us, *end_us))
        }

        fn frame_range_for_timestamps(&self, start_us: u64, end_us: u64) -> Option<(usize, usize)> {
            let start = self
                .frames
                .iter()
                .position(|(_, _, frame_end)| *frame_end >= start_us)?;
            let end = self
                .frames
                .iter()
                .rposition(|(_, frame_start, _)| *frame_start <= end_us)?
                + 1;
            (start < end).then_some((start, end))
        }

        fn oldest_timestamp_us(&self) -> Option<u64> {
            self.frames.first().map(|(_, start, _)| *start)
        }
    }

    #[derive(Default)]
    struct PublishCapture {
        transient: Vec<(String, Vec<u8>)>,
        persistent: Vec<(String, Vec<u8>)>,
    }

    unsafe extern "C" fn publish_transient(ctx: *mut c_void, key: FfiString, value: FfiSlice<u8>) {
        let capture = unsafe { &mut *(ctx.cast::<PublishCapture>()) };
        let key = unsafe { key.as_str().expect("ffi key must be utf-8") }.to_owned();
        let value = unsafe { value.as_slice() }.to_vec();
        capture.transient.push((key, value));
    }

    unsafe extern "C" fn publish_persistent(ctx: *mut c_void, key: FfiString, value: FfiSlice<u8>) {
        let capture = unsafe { &mut *(ctx.cast::<PublishCapture>()) };
        let key = unsafe { key.as_str().expect("ffi key must be utf-8") }.to_owned();
        let value = unsafe { value.as_slice() }.to_vec();
        capture.persistent.push((key, value));
    }

    unsafe extern "C" fn get_missing(
        _ctx: *mut c_void,
        _key: FfiString,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> bool {
        if !out_ptr.is_null() {
            unsafe {
                *out_ptr = std::ptr::null();
            }
        }
        if !out_len.is_null() {
            unsafe {
                *out_len = 0;
            }
        }
        false
    }

    fn event(timestamp: u64, x: u16) -> FfiCdEvent {
        FfiCdEvent::new(x, 0, timestamp, 1)
    }

    unsafe extern "C" fn frame_count(ctx: *const c_void) -> usize {
        let store = unsafe { &*(ctx.cast::<TestEventStore>()) };
        store.frame_count()
    }

    unsafe extern "C" fn frame_at(
        ctx: *const c_void,
        index: usize,
        out_frame: *mut FfiEventFrame,
    ) -> bool {
        let store = unsafe { &*(ctx.cast::<TestEventStore>()) };
        let Some(frame) = store.frame(index) else {
            return false;
        };
        let Some(slot) = (unsafe { out_frame.as_mut() }) else {
            return false;
        };
        *slot = frame;
        true
    }

    unsafe extern "C" fn frame_range_for_timestamps(
        ctx: *const c_void,
        start_us: u64,
        end_us: u64,
        out_start: *mut usize,
        out_end: *mut usize,
    ) -> bool {
        let store = unsafe { &*(ctx.cast::<TestEventStore>()) };
        let Some((start, end)) = store.frame_range_for_timestamps(start_us, end_us) else {
            if !out_start.is_null() {
                unsafe {
                    *out_start = 0;
                }
            }
            if !out_end.is_null() {
                unsafe {
                    *out_end = 0;
                }
            }
            return false;
        };
        if !out_start.is_null() {
            unsafe {
                *out_start = start;
            }
        }
        if !out_end.is_null() {
            unsafe {
                *out_end = end;
            }
        }
        true
    }

    unsafe extern "C" fn oldest_timestamp_us(ctx: *const c_void) -> u64 {
        let store = unsafe { &*(ctx.cast::<TestEventStore>()) };
        store.oldest_timestamp_us().unwrap_or(0)
    }

    #[test]
    fn execution_context_round_trips_through_ffi() {
        use super::ExecutionContext;
        use crate::ffi::ExecutionMode;

        let owned = ExecutionContext {
            mode: ExecutionMode::LiveCapture,
            effects_allowed: true,
            session_id: Some("run-42".into()),
        };
        let ffi = owned.as_ffi();

        let mut capture = PublishCapture::default();
        let mut context = FfiPluginContext {
            ctx: &mut capture as *mut _ as *mut c_void,
            publish: publish_transient,
            get: get_missing,
            publish_persistent,
            get_persistent: get_missing,
            execution: ffi,
        };
        let host = HostContext::new(&mut context);

        let decoded = host.execution();
        assert_eq!(decoded, owned);
        assert!(decoded.hardware_effects_allowed());

        // Fail-closed default: replay + no effects + no session.
        let closed = ExecutionContext::fail_closed();
        assert!(!closed.hardware_effects_allowed());
        assert_eq!(closed.mode, ExecutionMode::Replay);
        assert!(closed.session_id.is_none());
    }

    #[test]
    fn plugin_frame_exposes_external_triggers() {
        use crate::ffi::FfiExternalTriggerEvent;
        use crate::PluginFrame;

        let triggers = [
            FfiExternalTriggerEvent::new(10, 0, true),
            FfiExternalTriggerEvent::new(20, 0, false),
        ];
        let raw = crate::FfiPreviewFrame {
            width: 4,
            height: 4,
            pixels: FfiSlice::empty(),
            events: FfiSlice::empty(),
            external_triggers: FfiSlice::from_slice(&triggers),
            window_start_us: 0,
            window_end_us: 30,
        };
        let frame = PluginFrame::new(&raw);

        assert_eq!(frame.external_triggers().len(), 2);
        assert!(frame.external_triggers()[0].is_rising());
        assert_eq!(frame.external_triggers()[1].timestamp_us, 20);
    }

    #[test]
    fn host_context_supports_raw_and_json_publishing() {
        let mut capture = PublishCapture::default();
        let mut ffi = FfiPluginContext {
            ctx: &mut capture as *mut _ as *mut c_void,
            publish: publish_transient,
            get: get_missing,
            publish_persistent,
            get_persistent: get_missing,
            execution: crate::ffi::FfiExecutionContext::fail_closed(),
        };
        let mut host = HostContext::new(&mut ffi);

        host.publish_raw("raw.topic", b"abc");
        host.publish("json.topic", &7u32).expect("json publish");
        host.publish_persistent_raw("raw.persist", b"xyz");
        host.publish_persistent("json.persist", &vec![1u8, 2])
            .expect("json persistent publish");

        assert_eq!(
            capture.transient,
            vec![
                ("raw.topic".into(), b"abc".to_vec()),
                ("json.topic".into(), b"7".to_vec()),
            ]
        );
        assert_eq!(
            capture.persistent,
            vec![
                ("raw.persist".into(), b"xyz".to_vec()),
                ("json.persist".into(), b"[1,2]".to_vec()),
            ]
        );
    }

    #[test]
    fn event_store_handle_exposes_frame_based_queries() {
        let mut store = TestEventStore::default();
        store.push_frame(&[event(10, 1), event(20, 2)], 10, 20);
        store.push_frame(&[event(30, 3), event(40, 4)], 30, 40);

        let ffi = FfiEventStoreHandle {
            ctx: &store as *const _ as *const c_void,
            frame_count,
            frame_at,
            frame_range_for_timestamps,
            oldest_timestamp_us,
        };
        let handle = EventStoreHandle::new(&ffi);

        assert_eq!(handle.frame_count(), 2);
        assert_eq!(handle.oldest_timestamp_us(), 10);

        let first = handle.frame(0).expect("first frame");
        assert_eq!(unsafe { first.as_slice() }, &[event(10, 1), event(20, 2)]);

        let frames = handle.frames();
        assert_eq!(frames.len(), 2);
        assert_eq!(
            unsafe { frames[1].as_slice() },
            &[event(30, 3), event(40, 4)]
        );

        let ranged = handle.frames_in_range(15, 35);
        assert_eq!(ranged.len(), 2);
        assert_eq!(
            unsafe { ranged[0].as_slice() },
            &[event(10, 1), event(20, 2)]
        );

        let mut flattened = Vec::new();
        handle.collect_events_in_range(15, 35, &mut flattened);
        assert_eq!(flattened, &[event(20, 2), event(30, 3)]);
    }
}
