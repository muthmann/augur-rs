use std::collections::HashMap;
use std::{
    ffi::c_void,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use augur_core::analysis::{
    AnalysisOutput, AnalysisSeverity as CoreSeverity, AnalysisWarning, MarkerOverlayItem,
    MarkerShape, Overlay,
};
use augur_core::pipeline::PreviewFrame;
use augur_plugin_api::{
    AnalysisSeverity, CameraSourceCapabilitiesV1, CameraSourceDescriptorV1, CameraSourceDeviceV1,
    ExecutionContext, FfiCdEvent, FfiEventFrame, FfiEventStoreHandle, FfiMarkerOverlayItem,
    FfiOutputCallbacks, FfiPluginContext, FfiPluginControlContext, FfiPreviewFrame, FfiSlice,
    FfiString, HostCommandRequest, HostViewRegistry, MarkerShape as AbiMarkerShape,
    PluginActionRequest, PluginCapabilities, PluginControlInbox, PluginControlSnapshot,
    PluginControlVTable, PluginDiscontinuity, PluginEntry, PluginInput, PluginServiceReply,
    PluginServiceRequest, PluginSourceVTable, PluginVTable, SettingKind, SettingsSchema,
    StatusEntry, PLUGIN_ABI_VERSION, PLUGIN_ENTRY_SYMBOL,
};
use libloading::Library;
use serde_json::Value;

use crate::{
    camera_source::PluginSession,
    control_plane::rejected_service_reply,
    event_history::{AnalysisPassContext, EventStoreBridge, PluginEventFrameData},
    manifest::{find_library_file, PluginManifest, PluginSpec},
};

pub const PLUGIN_UI_CACHE_INTERVAL: Duration = Duration::from_millis(250);
pub(crate) const MIN_PLAUSIBLE_FUNCTION_POINTER: usize = 4096;

#[derive(Debug, Clone)]
pub(crate) struct CachedSettingValue {
    pub(crate) fetched_at: Instant,
    pub(crate) value: Option<Value>,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedStatusEntries {
    pub(crate) fetched_at: Instant,
    pub(crate) entries: Vec<StatusEntry>,
}

/// A dynamically loaded, uniquely owned plugin instance.
///
/// Instances may move to their owning worker thread under the ABI v7 `Send`
/// contract. All calls remain serialized by the manager or its mutex.
pub struct DynPlugin {
    pub(crate) lib: Arc<Library>,
    pub(crate) vtable: PluginVTable,
    pub(crate) control_vtable: Option<PluginControlVTable>,
    pub(crate) source_vtable: Option<PluginSourceVTable>,
    pub(crate) active_source_sessions: Arc<AtomicUsize>,
    pub(crate) instance: *mut c_void,
    pub(crate) manifest: PluginManifest,
    pub(crate) cached_name: String,
    pub(crate) cached_description: String,
    pub(crate) cached_schema: SettingsSchema,
    pub(crate) cached_dependencies: Vec<String>,
    pub(crate) input_kind: PluginInput,
    pub(crate) capabilities: PluginCapabilities,
    pub(crate) cached_setting_values: HashMap<String, CachedSettingValue>,
    pub(crate) cached_status_entries: Option<CachedStatusEntries>,
    pub(crate) schema_fetched_at: Option<Instant>,
}

// SAFETY: ABI v7 requires exported `Plugin` implementations to be `Send`, and
// `instance` uniquely owns one such instance. Moving `DynPlugin` transfers that
// ownership and the loaded library together; it does not permit concurrent
// access (`DynPlugin` remains !Sync). The manager serializes every FFI call, and
// destruction runs after the final call on the instance's owning thread.
unsafe impl Send for DynPlugin {}

impl DynPlugin {
    pub(crate) fn load(spec: &PluginSpec) -> Result<Self, String> {
        let manifest = spec.manifest()?;
        let library_path = find_library_file(&spec.entry_dir, manifest)?;
        let lib = Arc::new(
            unsafe { Library::new(&library_path) }
                .map_err(|err| format!("loading {} failed: {err}", library_path.display()))?,
        );
        let entry = unsafe { lib.get::<PluginEntry>(b"augur_plugin_vtable\0") }
            .map_err(|err| format!("loading symbol {PLUGIN_ENTRY_SYMBOL} failed: {err}"))?;
        let vtable = validate_plugin_vtable(unsafe { entry() })?;
        let control_vtable =
            (!vtable.control_vtable.is_null()).then(|| unsafe { *vtable.control_vtable });
        let source_vtable =
            (!vtable.source_vtable.is_null()).then(|| unsafe { *vtable.source_vtable });
        let instance = unsafe { (vtable.create)() };
        if instance.is_null() {
            return Err("plugin create() returned a null instance".into());
        }

        let mut plugin = Self {
            lib,
            vtable,
            control_vtable,
            source_vtable,
            active_source_sessions: Arc::new(AtomicUsize::new(0)),
            instance,
            manifest: manifest.clone(),
            cached_name: String::new(),
            cached_description: String::new(),
            cached_schema: SettingsSchema::default(),
            cached_dependencies: Vec::new(),
            input_kind: PluginInput::FrameOnly,
            capabilities: PluginCapabilities::default(),
            cached_setting_values: HashMap::new(),
            cached_status_entries: None,
            schema_fetched_at: None,
        };
        if let Err(err) = plugin.refresh_cached_metadata() {
            unsafe {
                (plugin.vtable.destroy)(plugin.instance);
            }
            return Err(err);
        }
        Ok(plugin)
    }

    pub(crate) fn refresh_cached_metadata(&mut self) -> Result<(), String> {
        let name = self
            .call_string(self.vtable.name)?
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| self.manifest.name.clone());
        let description = self
            .call_string(self.vtable.description)?
            .or_else(|| self.manifest.description.clone())
            .unwrap_or_default();
        let schema = self.read_json(self.vtable.settings_schema)?;
        let input_kind = unsafe { (self.vtable.input_kind)(self.instance) };
        let capabilities = unsafe { (self.vtable.capabilities)(self.instance) };
        let dependency_count = unsafe { (self.vtable.num_dependencies)(self.instance) };
        let mut dependencies = Vec::with_capacity(dependency_count);
        for index in 0..dependency_count {
            if let Some(dependency) = self.call_dependency(index)? {
                dependencies.push(dependency);
            }
        }

        self.cached_name = name;
        self.cached_description = description;
        self.cached_schema = schema;
        self.cached_dependencies = dependencies;
        self.input_kind = input_kind;
        self.capabilities = capabilities;
        self.invalidate_ui_cache();
        Ok(())
    }

    pub(crate) fn call_string(
        &self,
        func: unsafe extern "C" fn(*const c_void) -> FfiString,
    ) -> Result<Option<String>, String> {
        let ffi = unsafe { func(self.instance) };
        ffi_string_to_option(ffi, "plugin returned invalid UTF-8")
    }

    pub(crate) fn call_dependency(&self, index: usize) -> Result<Option<String>, String> {
        let ffi = unsafe { (self.vtable.dependency)(self.instance, index) };
        ffi_string_to_option(
            ffi,
            &format!("plugin dependency {index} is not valid UTF-8"),
        )
    }

    pub(crate) fn read_json<T: serde::de::DeserializeOwned>(
        &self,
        func: unsafe extern "C" fn(*const c_void, *mut *const u8, *mut usize),
    ) -> Result<T, String> {
        let mut out_ptr = std::ptr::null();
        let mut out_len = 0usize;
        unsafe {
            func(self.instance, &mut out_ptr, &mut out_len);
        }
        let bytes = unsafe { bytes_from_out_ptr(out_ptr, out_len) };
        serde_json::from_slice(bytes)
            .map_err(|err| format!("plugin returned invalid JSON payload: {err}"))
    }

    pub fn name(&self) -> &str {
        &self.cached_name
    }

    pub fn id(&self) -> Option<&str> {
        self.manifest.id.as_deref()
    }

    pub fn declared_host_commands(&self) -> &[String] {
        &self.manifest.host_commands
    }

    pub fn description(&self) -> &str {
        &self.cached_description
    }

    pub fn input_kind(&self) -> PluginInput {
        self.input_kind
    }

    pub fn capabilities(&self) -> PluginCapabilities {
        self.capabilities
    }

    pub fn has_control_extension(&self) -> bool {
        self.control_vtable.is_some()
    }

    pub fn has_source_extension(&self) -> bool {
        self.source_vtable.is_some()
    }

    pub fn active_source_sessions(&self) -> usize {
        self.active_source_sessions.load(Ordering::Acquire)
    }

    pub fn source_descriptor(&self) -> Result<CameraSourceDescriptorV1, String> {
        let source = self
            .source_vtable
            .ok_or_else(|| "plugin has no camera source extension".to_owned())?;
        self.read_json(source.descriptor)
    }

    pub fn source_capabilities(&self) -> Result<CameraSourceCapabilitiesV1, String> {
        let source = self
            .source_vtable
            .ok_or_else(|| "plugin has no camera source extension".to_owned())?;
        self.read_json(source.capabilities)
    }

    pub fn source_devices(&self) -> Result<Vec<CameraSourceDeviceV1>, String> {
        let source = self
            .source_vtable
            .ok_or_else(|| "plugin has no camera source extension".to_owned())?;
        self.read_json(source.list_devices)
    }

    pub(crate) fn open_camera_source(&mut self, device_id: &str) -> Result<PluginSession, String> {
        let source = self
            .source_vtable
            .ok_or_else(|| "plugin has no camera source extension".to_owned())?;
        let mut err_ptr = std::ptr::null();
        let mut err_len = 0;
        let session = unsafe {
            (source.open_session)(
                self.instance,
                FfiString::from(device_id),
                &mut err_ptr,
                &mut err_len,
            )
        };
        if session.is_null() {
            let message = String::from_utf8_lossy(unsafe { bytes_from_out_ptr(err_ptr, err_len) });
            return Err(if message.is_empty() {
                format!("opening camera source device '{device_id}' failed")
            } else {
                message.into_owned()
            });
        }
        self.active_source_sessions.fetch_add(1, Ordering::AcqRel);
        Ok(PluginSession::new(
            session,
            source,
            Arc::clone(&self.active_source_sessions),
            Arc::clone(&self.lib),
        ))
    }

    pub fn dependencies(&self) -> &[String] {
        &self.cached_dependencies
    }

    pub fn settings_schema(&self) -> &SettingsSchema {
        &self.cached_schema
    }

    /// Re-reads the settings schema from the plugin at the UI cache cadence.
    /// Plugins may build schemas from live state (e.g. the currently attached
    /// serial ports), so a schema cached only at load time goes stale.
    pub fn refresh_settings_schema_if_stale(&mut self) -> Result<(), String> {
        let now = Instant::now();
        if let Some(fetched_at) = self.schema_fetched_at {
            if now.duration_since(fetched_at) < PLUGIN_UI_CACHE_INTERVAL {
                return Ok(());
            }
        }
        self.schema_fetched_at = Some(now);
        let schema: SettingsSchema = self.read_json(self.vtable.settings_schema)?;
        if schema != self.cached_schema {
            self.cached_schema = schema;
        }
        Ok(())
    }

    pub fn reset(&mut self) {
        unsafe {
            (self.vtable.reset)(self.instance);
        }
        self.invalidate_ui_cache();
    }

    pub fn on_discontinuity(&mut self, reason: PluginDiscontinuity) {
        unsafe {
            (self.vtable.on_discontinuity)(self.instance, reason);
        }
        self.invalidate_ui_cache();
    }

    pub fn on_action(
        &mut self,
        request: &PluginActionRequest,
        execution: &ExecutionContext,
    ) -> Result<(), String> {
        let json = serde_json::to_vec(request)
            .map_err(|err| format!("serializing action request failed: {err}"))?;
        let mut out_ptr = std::ptr::null();
        let mut out_len = 0usize;
        let ok = unsafe {
            (self.vtable.on_action)(
                self.instance,
                FfiSlice::from_slice(&json),
                execution.as_ffi(),
                &mut out_ptr,
                &mut out_len,
            )
        };
        self.invalidate_ui_cache();
        if ok {
            Ok(())
        } else {
            let bytes = unsafe { bytes_from_out_ptr(out_ptr, out_len) };
            let message = String::from_utf8_lossy(bytes).into_owned();
            if message.is_empty() {
                Err(format!("action '{}' failed", request.action_id))
            } else {
                Err(message)
            }
        }
    }

    pub fn get_setting_value(&self, key: &str) -> Result<Option<Value>, String> {
        let mut out_ptr = std::ptr::null();
        let mut out_len = 0usize;
        let found = unsafe {
            (self.vtable.get_setting)(
                self.instance,
                FfiString::from(key),
                &mut out_ptr,
                &mut out_len,
            )
        };
        if !found {
            return Ok(None);
        }
        let bytes = unsafe { bytes_from_out_ptr(out_ptr, out_len) };
        serde_json::from_slice(bytes)
            .map(Some)
            .map_err(|err| format!("plugin setting {key} is not valid JSON: {err}"))
    }

    pub fn get_setting_value_cached(&mut self, key: &str) -> Result<Option<Value>, String> {
        let now = Instant::now();
        if let Some(cached) = self.cached_setting_values.get(key) {
            if now.duration_since(cached.fetched_at) < PLUGIN_UI_CACHE_INTERVAL {
                return Ok(cached.value.clone());
            }
        }

        let value = self.get_setting_value(key)?;
        self.cached_setting_values.insert(
            key.to_owned(),
            CachedSettingValue {
                fetched_at: now,
                value: value.clone(),
            },
        );
        Ok(value)
    }

    pub fn set_setting_value(&mut self, key: &str, value: &Value) -> Result<bool, String> {
        let json = serde_json::to_vec(value)
            .map_err(|err| format!("serializing setting failed: {err}"))?;
        let updated = unsafe {
            (self.vtable.set_setting)(
                self.instance,
                FfiString::from(key),
                FfiSlice::from_slice(&json),
            )
        };
        if updated {
            self.invalidate_ui_cache();
        }
        Ok(updated)
    }

    pub(crate) fn snapshot_setting_values(&mut self) -> HashMap<String, Value> {
        let keys: Vec<String> = self
            .cached_schema
            .sections
            .iter()
            .flat_map(|section| &section.items)
            .filter(|item| !matches!(item.kind, SettingKind::Button { .. }))
            .map(|item| item.key.clone())
            .collect();
        let mut values = HashMap::with_capacity(keys.len());
        for key in keys {
            if let Ok(Some(value)) = self.get_setting_value_cached(&key) {
                values.insert(key, value);
            }
        }
        values
    }

    pub fn status_entries(&self) -> Result<Vec<StatusEntry>, String> {
        self.read_json(self.vtable.status_entries)
    }

    pub fn status_entries_cached(&mut self) -> Result<Vec<StatusEntry>, String> {
        let now = Instant::now();
        if let Some(cached) = &self.cached_status_entries {
            if now.duration_since(cached.fetched_at) < PLUGIN_UI_CACHE_INTERVAL {
                return Ok(cached.entries.clone());
            }
        }

        let entries = self.status_entries()?;
        self.cached_status_entries = Some(CachedStatusEntries {
            fetched_at: now,
            entries: entries.clone(),
        });
        Ok(entries)
    }

    pub fn host_views(&self) -> Result<HostViewRegistry, String> {
        self.read_json(self.vtable.host_views)
    }

    pub fn host_view_dataset(&self, dataset_id: &str) -> Result<Option<Vec<u8>>, String> {
        let bytes = self.call_optional_bytes(|inst, ptr, len| unsafe {
            (self.vtable.host_view_dataset)(inst, FfiString::from(dataset_id), ptr, len)
        });
        Ok(bytes.map(|b| b.to_vec()))
    }

    pub fn host_view_dataset_generation(&self, dataset_id: &str) -> u64 {
        unsafe {
            (self.vtable.host_view_dataset_generation)(self.instance, FfiString::from(dataset_id))
        }
    }

    pub fn invalidate_ui_cache(&mut self) {
        self.cached_setting_values.clear();
        self.cached_status_entries = None;
        // A change may also add, remove or reorder controls. Values read for
        // the old layout would land on the wrong ones.
        self.schema_fetched_at = None;
    }

    pub(crate) fn call_optional_bytes(
        &self,
        call: impl FnOnce(*const c_void, *mut *const u8, *mut usize) -> bool,
    ) -> Option<&[u8]> {
        let mut out_ptr = std::ptr::null();
        let mut out_len = 0usize;
        if !call(self.instance, &mut out_ptr, &mut out_len) {
            return None;
        }
        Some(unsafe { bytes_from_out_ptr(out_ptr, out_len) })
    }

    pub fn process_frame(
        &mut self,
        frame: &PreviewFrame,
        raw_events: &[FfiCdEvent],
        pass: &AnalysisPassContext<'_>,
        analysis_output: &mut AnalysisOutput,
        context_data: &mut HashMap<String, Vec<u8>>,
        persistent_data: &mut HashMap<String, Vec<u8>>,
    ) {
        let event_store = pass.event_store;
        let history_cache = pass.history_cache;
        let ffi_frame = FfiPreviewFrame {
            width: frame.width,
            height: frame.height,
            pixels: FfiSlice::from_slice(&frame.pixels),
            events: FfiSlice::from_slice(raw_events),
            external_triggers: FfiSlice::from_slice(&frame.external_triggers),
            window_start_us: frame.window_start_us,
            window_end_us: frame.window_end_us,
        };

        let mut output_bridge = OutputBridge {
            output: analysis_output,
        };
        let mut context_bridge = ContextBridge {
            data: context_data,
            persistent_data,
        };
        let store_bridge = EventStoreBridge {
            store: event_store,
            cache: history_cache,
        };
        let mut callbacks = FfiOutputCallbacks {
            ctx: (&mut output_bridge as *mut OutputBridge).cast(),
            add_marker_overlay,
            add_warning,
        };
        let mut plugin_context = FfiPluginContext {
            ctx: (&mut context_bridge as *mut ContextBridge).cast(),
            publish: publish_context_value,
            get: get_context_value,
            publish_persistent: publish_persistent_context_value,
            get_persistent: get_persistent_context_value,
            execution: pass.execution.as_ffi(),
        };
        let ffi_event_store = FfiEventStoreHandle {
            ctx: (&store_bridge as *const EventStoreBridge).cast(),
            frame_count: frame_count_callback,
            frame_at: frame_at_callback,
            frame_range_for_timestamps: frame_range_for_timestamps_callback,
            oldest_timestamp_us: oldest_timestamp_callback,
        };

        unsafe {
            (self.vtable.process_frame)(
                self.instance,
                &ffi_frame,
                &mut callbacks,
                &mut plugin_context,
                &ffi_event_store,
            );
        }
    }

    pub(crate) fn process_control(
        &mut self,
        inbox: &PluginControlInbox,
        execution: &ExecutionContext,
    ) -> Result<ControlEmissions, String> {
        let Some(control) = self.control_vtable.as_ref() else {
            return Ok(ControlEmissions::default());
        };
        let inbox_json = serde_json::to_vec(inbox)
            .map_err(|err| format!("serializing control inbox failed: {err}"))?;
        let mut emissions = ControlEmissions::default();
        let mut bridge = ControlOutputBridge {
            emissions: &mut emissions,
        };
        let mut context = FfiPluginControlContext {
            ctx: (&mut bridge as *mut ControlOutputBridge).cast(),
            inbox_json: FfiSlice::from_slice(&inbox_json),
            execution: execution.as_ffi(),
            emit_service_request,
            emit_service_request_binary,
            emit_host_command,
        };
        unsafe { (control.process_control)(self.instance, &mut context) };
        Ok(emissions)
    }

    pub(crate) fn handle_service_request(
        &mut self,
        request: &PluginServiceRequest,
        binary_payload: &[u8],
        execution: &ExecutionContext,
    ) -> Result<PluginServiceReply, String> {
        let Some(control) = self.control_vtable.as_ref() else {
            return Ok(rejected_service_reply(
                request,
                "unsupported_service",
                format!("service '{}' is not supported", request.service),
            ));
        };
        let json = serde_json::to_vec(request)
            .map_err(|err| format!("serializing service request failed: {err}"))?;
        let mut out_ptr = std::ptr::null();
        let mut out_len = 0usize;
        unsafe {
            (control.handle_service_request)(
                self.instance,
                FfiSlice::from_slice(&json),
                FfiSlice::from_slice(binary_payload),
                execution.as_ffi(),
                &mut out_ptr,
                &mut out_len,
            );
        }
        let bytes = unsafe { bytes_from_out_ptr(out_ptr, out_len) };
        serde_json::from_slice(bytes)
            .map_err(|err| format!("plugin returned invalid service reply: {err}"))
    }

    pub(crate) fn control_snapshots(&self) -> Result<Vec<PluginControlSnapshot>, String> {
        let Some(control) = self.control_vtable.as_ref() else {
            return Ok(Vec::new());
        };
        self.read_json(control.control_snapshots)
    }
}

#[derive(Debug)]
pub(crate) struct EmittedServiceRequest {
    pub(crate) request: PluginServiceRequest,
    pub(crate) binary_payload: Option<Vec<u8>>,
}

#[derive(Debug, Default)]
pub(crate) struct ControlEmissions {
    pub(crate) service_requests: Vec<EmittedServiceRequest>,
    pub(crate) host_requests: Vec<HostCommandRequest>,
}

pub(crate) struct ControlOutputBridge<'a> {
    pub(crate) emissions: &'a mut ControlEmissions,
}

unsafe extern "C" fn emit_service_request(ctx: *mut c_void, data: FfiSlice<u8>) {
    let Some(bridge) = ctx.cast::<ControlOutputBridge>().as_mut() else {
        return;
    };
    if let Ok(request) = serde_json::from_slice(unsafe { data.as_slice() }) {
        bridge
            .emissions
            .service_requests
            .push(EmittedServiceRequest {
                request,
                binary_payload: None,
            });
    }
}

unsafe extern "C" fn emit_service_request_binary(
    ctx: *mut c_void,
    data: FfiSlice<u8>,
    binary: FfiSlice<u8>,
) {
    let Some(bridge) = (unsafe { ctx.cast::<ControlOutputBridge>().as_mut() }) else {
        return;
    };
    if let Ok(request) = serde_json::from_slice(unsafe { data.as_slice() }) {
        bridge
            .emissions
            .service_requests
            .push(EmittedServiceRequest {
                request,
                binary_payload: Some(unsafe { binary.as_slice() }.to_vec()),
            });
    }
}

unsafe extern "C" fn emit_host_command(ctx: *mut c_void, data: FfiSlice<u8>) {
    let Some(bridge) = ctx.cast::<ControlOutputBridge>().as_mut() else {
        return;
    };
    if let Ok(request) = serde_json::from_slice(unsafe { data.as_slice() }) {
        bridge.emissions.host_requests.push(request);
    }
}

pub(crate) fn validate_plugin_vtable(
    vtable_ptr: *const PluginVTable,
) -> Result<PluginVTable, String> {
    if vtable_ptr.is_null() {
        return Err("plugin entry returned a null vtable pointer".into());
    }

    let expected_size = std::mem::size_of::<PluginVTable>();
    let reported_size = unsafe { (*vtable_ptr).vtable_size };
    if reported_size != expected_size {
        return Err(format!(
            "plugin vtable size mismatch (plugin: {reported_size}, host: {expected_size}) — \
             rebuild the plugin against the current augur-plugin-api"
        ));
    }

    let reported_abi = unsafe { (*vtable_ptr).abi_version };
    if reported_abi != PLUGIN_ABI_VERSION {
        return Err(format!(
            "plugin ABI mismatch (plugin: {reported_abi}, host: {PLUGIN_ABI_VERSION}) — \
             rebuild the plugin against the current augur-plugin-api"
        ));
    }

    let vtable = unsafe { *vtable_ptr };
    if !plugin_vtable_looks_plausible(&vtable) {
        return Err(
            "plugin vtable contains invalid function pointers — rebuild the plugin against the \
             current augur-plugin-api"
                .into(),
        );
    }

    if !vtable.control_vtable.is_null() {
        validate_plugin_control_vtable(vtable.control_vtable)?;
    }
    if !vtable.source_vtable.is_null() {
        validate_plugin_source_vtable(vtable.source_vtable)?;
    }

    Ok(vtable)
}

pub(crate) fn validate_plugin_control_vtable(
    vtable_ptr: *const PluginControlVTable,
) -> Result<(), String> {
    let expected_size = std::mem::size_of::<PluginControlVTable>();
    let reported_size = unsafe { (*vtable_ptr).vtable_size };
    if reported_size != expected_size {
        return Err(format!(
            "plugin control vtable size mismatch (plugin: {reported_size}, host: {expected_size}) — \
             rebuild the plugin against the current augur-plugin-api"
        ));
    }

    let control = unsafe { *vtable_ptr };
    if !plugin_control_vtable_looks_plausible(&control) {
        return Err(
            "plugin control vtable contains invalid function pointers — rebuild the plugin against \
             the current augur-plugin-api"
                .into(),
        );
    }

    Ok(())
}

pub(crate) fn validate_plugin_source_vtable(
    vtable_ptr: *const PluginSourceVTable,
) -> Result<(), String> {
    if vtable_ptr.is_null() {
        return Err("plugin source vtable pointer is null".into());
    }
    let expected_size = std::mem::size_of::<PluginSourceVTable>();
    let reported_size = unsafe { (*vtable_ptr).vtable_size };
    if reported_size != expected_size {
        return Err(format!(
            "plugin source vtable size mismatch (plugin: {reported_size}, host: {expected_size}) — \
             rebuild the plugin against the current augur-plugin-api"
        ));
    }

    let source = unsafe { *vtable_ptr };
    if !plugin_source_vtable_looks_plausible(&source) {
        return Err(
            "plugin source vtable contains invalid function pointers — rebuild the plugin against \
             the current augur-plugin-api"
                .into(),
        );
    }
    Ok(())
}

pub(crate) fn plugin_vtable_looks_plausible(vtable: &PluginVTable) -> bool {
    [
        vtable.create as usize,
        vtable.destroy as usize,
        vtable.name as usize,
        vtable.description as usize,
        vtable.reset as usize,
        vtable.on_discontinuity as usize,
        vtable.input_kind as usize,
        vtable.capabilities as usize,
        vtable.num_dependencies as usize,
        vtable.dependency as usize,
        vtable.process_frame as usize,
        vtable.on_action as usize,
        vtable.settings_schema as usize,
        vtable.get_setting as usize,
        vtable.set_setting as usize,
        vtable.status_entries as usize,
        vtable.host_views as usize,
        vtable.host_view_dataset as usize,
        vtable.host_view_dataset_generation as usize,
    ]
    .into_iter()
    .all(|address| address >= MIN_PLAUSIBLE_FUNCTION_POINTER)
}

pub(crate) fn plugin_control_vtable_looks_plausible(vtable: &PluginControlVTable) -> bool {
    [
        vtable.process_control as usize,
        vtable.handle_service_request as usize,
        vtable.control_snapshots as usize,
    ]
    .into_iter()
    .all(|address| address >= MIN_PLAUSIBLE_FUNCTION_POINTER)
}

pub(crate) fn plugin_source_vtable_looks_plausible(vtable: &PluginSourceVTable) -> bool {
    [
        vtable.descriptor as usize,
        vtable.capabilities as usize,
        vtable.list_devices as usize,
        vtable.open_session as usize,
        vtable.destroy_session as usize,
        vtable.start_session as usize,
        vtable.stop_session as usize,
        vtable.configure_session as usize,
        vtable.read_batch as usize,
        vtable.read_monitoring as usize,
        vtable.read_packet as usize,
        vtable.read_loss as usize,
    ]
    .into_iter()
    .all(|address| address >= MIN_PLAUSIBLE_FUNCTION_POINTER)
}

impl Drop for DynPlugin {
    fn drop(&mut self) {
        unsafe {
            (self.vtable.destroy)(self.instance);
        }
    }
}

pub(crate) struct OutputBridge<'a> {
    pub(crate) output: &'a mut AnalysisOutput,
}

pub(crate) struct ContextBridge<'a> {
    pub(crate) data: &'a mut HashMap<String, Vec<u8>>,
    pub(crate) persistent_data: &'a mut HashMap<String, Vec<u8>>,
}

unsafe extern "C" fn add_marker_overlay(
    ctx: *mut c_void,
    markers: FfiSlice<FfiMarkerOverlayItem>,
    dataset_id: FfiString,
    layer_id: FfiString,
    source_label: FfiString,
) {
    let Some(bridge) = ctx.cast::<OutputBridge>().as_mut() else {
        return;
    };
    let Ok(dataset_id) = ffi_string_to_option(dataset_id, "marker overlay dataset_id") else {
        return;
    };
    let Ok(layer_id) = ffi_string_to_option(layer_id, "marker overlay layer_id") else {
        return;
    };
    let Ok(source_label) = ffi_string_to_option(source_label, "marker overlay source_label") else {
        return;
    };

    let markers = markers
        .as_slice()
        .iter()
        .map(|marker| {
            let source_dataset =
                ffi_string_to_option(marker.source_dataset_id, "marker overlay source_dataset_id")
                    .ok()
                    .flatten();
            let source_row_id =
                ffi_string_to_option(marker.source_row_id, "marker overlay source_row_id")
                    .ok()
                    .flatten();
            let source_row = match (source_dataset, source_row_id) {
                (Some(dataset_id), Some(row_id)) => Some((dataset_id, row_id)),
                _ => None,
            };
            MarkerOverlayItem {
                x: marker.x,
                y: marker.y,
                shape: match marker.shape {
                    AbiMarkerShape::Circle => MarkerShape::Circle,
                    AbiMarkerShape::FilledCircle => MarkerShape::FilledCircle,
                    AbiMarkerShape::Square => MarkerShape::Square,
                    AbiMarkerShape::Box => MarkerShape::Box,
                    AbiMarkerShape::Diamond => MarkerShape::Diamond,
                    AbiMarkerShape::Cross => MarkerShape::Cross,
                    AbiMarkerShape::Point => MarkerShape::Point,
                    AbiMarkerShape::Ellipse => MarkerShape::Ellipse,
                },
                size: marker.size,
                color: marker.color.to_rgba(),
                timestamp_us: marker.has_timestamp.then_some(marker.timestamp_us),
                stable_id: ffi_string_to_option(marker.stable_id, "marker overlay stable_id")
                    .ok()
                    .flatten(),
                source_row,
            }
        })
        .collect();
    bridge.output.overlays.push(Overlay::MarkerOverlay {
        markers,
        dataset_id,
        layer_id,
        source_label,
    });
}

unsafe extern "C" fn add_warning(
    ctx: *mut c_void,
    source: FfiString,
    severity: AnalysisSeverity,
    message: FfiString,
) {
    let Some(bridge) = ctx.cast::<OutputBridge>().as_mut() else {
        return;
    };
    let Ok(source) = source.as_str() else {
        return;
    };
    let Ok(message) = message.as_str() else {
        return;
    };
    bridge.output.warnings.push(AnalysisWarning {
        source: source.to_owned(),
        severity: match severity {
            AnalysisSeverity::Info => CoreSeverity::Info,
            AnalysisSeverity::Warning => CoreSeverity::Warning,
            AnalysisSeverity::Error => CoreSeverity::Error,
        },
        message: message.to_owned(),
    });
}

unsafe extern "C" fn publish_context_value(ctx: *mut c_void, key: FfiString, data: FfiSlice<u8>) {
    let Some(bridge) = ctx.cast::<ContextBridge>().as_mut() else {
        return;
    };
    let Ok(key) = key.as_str() else {
        return;
    };
    bridge.data.insert(key.to_owned(), data.as_slice().to_vec());
}

unsafe extern "C" fn publish_persistent_context_value(
    ctx: *mut c_void,
    key: FfiString,
    data: FfiSlice<u8>,
) {
    let Some(bridge) = ctx.cast::<ContextBridge>().as_mut() else {
        return;
    };
    let Ok(key) = key.as_str() else {
        return;
    };
    bridge
        .persistent_data
        .insert(key.to_owned(), data.as_slice().to_vec());
}

unsafe extern "C" fn get_context_value(
    ctx: *mut c_void,
    key: FfiString,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> bool {
    if out_ptr.is_null() || out_len.is_null() {
        return false;
    }

    let found = (|| {
        let bridge = ctx.cast::<ContextBridge>().as_mut()?;
        let key = key.as_str().ok()?;
        bridge.data.get(key)
    })();

    match found {
        Some(bytes) => {
            *out_ptr = bytes.as_ptr();
            *out_len = bytes.len();
            true
        }
        None => {
            *out_ptr = std::ptr::null();
            *out_len = 0;
            false
        }
    }
}

unsafe extern "C" fn get_persistent_context_value(
    ctx: *mut c_void,
    key: FfiString,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> bool {
    if out_ptr.is_null() || out_len.is_null() {
        return false;
    }

    let found = (|| {
        let bridge = ctx.cast::<ContextBridge>().as_mut()?;
        let key = key.as_str().ok()?;
        bridge.persistent_data.get(key)
    })();

    match found {
        Some(bytes) => {
            *out_ptr = bytes.as_ptr();
            *out_len = bytes.len();
            true
        }
        None => {
            *out_ptr = std::ptr::null();
            *out_len = 0;
            false
        }
    }
}

pub(crate) unsafe extern "C" fn frame_at_callback(
    ctx: *const c_void,
    index: usize,
    out_frame: *mut FfiEventFrame,
) -> bool {
    let Some(slot) = out_frame.as_mut() else {
        return false;
    };
    let bridge = ctx.cast::<EventStoreBridge>().as_ref();
    let frame = bridge.and_then(|bridge| {
        let (window_start_us, window_end_us) = bridge.store.frame_window(index)?;
        let retained = bridge.store.frames.get(index)?;
        let events = match &retained.data {
            // The store is immutably borrowed throughout the plugin call. Its
            // boxes remain stable until the call returns, even across callbacks.
            PluginEventFrameData::Inline(events) => {
                bridge.cache.borrowed_bytes.set(
                    bridge
                        .cache
                        .borrowed_bytes
                        .get()
                        .saturating_add(retained.byte_len as u64),
                );
                events.as_ref()
            }
            PluginEventFrameData::Upstream { .. } => {
                // SAFETY: callbacks run synchronously, non-reentrantly on the
                // worker thread. Boxes remain stable if the map reallocates.
                let materialized = unsafe { &mut *bridge.cache.frames.get() };
                if let std::collections::hash_map::Entry::Vacant(entry) = materialized.entry(index)
                {
                    let events = bridge.store.materialize_frame(index)?;
                    bridge.cache.copied_bytes.set(
                        bridge
                            .cache
                            .copied_bytes
                            .get()
                            .saturating_add(retained.byte_len as u64),
                    );
                    entry.insert(events);
                }
                materialized.get(&index)?.as_ref()
            }
        };
        Some(FfiEventFrame::from_slice(
            events,
            window_start_us,
            window_end_us,
        ))
    });
    match frame {
        Some(frame) => {
            *slot = frame;
            true
        }
        None => {
            *slot = FfiEventFrame::empty();
            false
        }
    }
}

pub(crate) unsafe extern "C" fn frame_range_for_timestamps_callback(
    ctx: *const c_void,
    start_us: u64,
    end_us: u64,
    out_start: *mut usize,
    out_end: *mut usize,
) -> bool {
    if out_start.is_null() || out_end.is_null() {
        return false;
    }

    let range = ctx
        .cast::<EventStoreBridge>()
        .as_ref()
        .and_then(|bridge| bridge.store.frame_range_for_timestamps(start_us, end_us));

    match range {
        Some((start, end)) => {
            *out_start = start;
            *out_end = end;
            true
        }
        None => {
            *out_start = 0;
            *out_end = 0;
            false
        }
    }
}

pub(crate) unsafe extern "C" fn oldest_timestamp_callback(ctx: *const c_void) -> u64 {
    ctx.cast::<EventStoreBridge>()
        .as_ref()
        .and_then(|bridge| bridge.store.oldest_timestamp_us())
        .unwrap_or(0)
}

pub(crate) unsafe extern "C" fn frame_count_callback(ctx: *const c_void) -> usize {
    ctx.cast::<EventStoreBridge>()
        .as_ref()
        .map(|bridge| bridge.store.frame_count())
        .unwrap_or(0)
}

pub(crate) fn ffi_string_to_option(
    ffi: FfiString,
    context: &str,
) -> Result<Option<String>, String> {
    let text = unsafe { ffi.as_str() }.map_err(|err| format!("{context}: {err}"))?;
    Ok((!text.is_empty()).then(|| text.to_owned()))
}

pub(crate) unsafe fn bytes_from_out_ptr<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(ptr, len)
    }
}
