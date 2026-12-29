mod context;
pub mod control;
pub mod dataset_codec;
mod ffi;
mod helpers;
mod macros;
mod settings;
pub mod source;

pub use context::{
    ActionScopePayload, HostActionDescriptor, HostActionScope, HostDatasetDescriptor,
    HostDatasetDisplayMetadata, HostDatasetKind, HostDatasetRelation, HostViewDescriptor,
    HostViewKind, HostViewPlacement, HostViewRegistry, Image2dV1, PluginActionRequest,
    RgbImage2dV1, RoiV1, SensorMonitoringV1, Series1dLine, Series1dPoint, Series1dV1,
    StreamMetadata, TableColumn, TableColumnData, TableColumnDisplayEntry,
    TableColumnDisplayFormat, TableColumnDisplayMetadata, TableColumnValues,
    TableColumnWidthPriority, TableCoordinateSpace2d, TableCoordinateSpace3d, TableDatasetV1,
    TableRowProvenance, TableSchema, TableValueType, CTX_SENSOR_MONITORING, CTX_STREAM_METADATA,
};
pub use control::{
    BiasCodeReadbackV1, CameraConfigurationProvenanceV1, CameraConfigurationSnapshotV1,
    CameraConfigurationSourceV1, CameraDigitalFilterV1, CameraExternalTriggerV1,
    CameraGlobalSettingsV1, ControlEmitBinaryFn, ControlEmitFn, ControlPlugin,
    FfiPluginControlContext, HostCommand, HostCommandOutcome, HostCommandReply, HostCommandRequest,
    PluginControlContext, PluginControlInbox, PluginControlSnapshot, PluginControlVTable,
    PluginServiceOutcome, PluginServiceReply, PluginServiceRequest, SensorBiasReadbackV1,
};
pub use ffi::{
    AnalysisSeverity, EventStoreFrameAtFn, EventStoreFrameRangeForTimestampsFn, ExecutionMode,
    FfiCdEvent, FfiColorRgba, FfiEventFrame, FfiEventStoreHandle, FfiExecutionContext,
    FfiExternalTriggerEvent, FfiMarkerOverlayItem, FfiOutputCallbacks, FfiPixel, FfiPluginContext,
    FfiPreviewFrame, FfiSlice, FfiString, HostViewDatasetGenerationFn, MarkerShape, PluginActionFn,
    PluginCapabilities, PluginCapabilitiesFn, PluginDiscontinuity, PluginDiscontinuityFn,
    PluginEntry, PluginInput, PluginStateKind, PluginVTable, PLUGIN_ABI_VERSION,
    PLUGIN_ENTRY_SYMBOL,
};
pub use helpers::{
    EventStoreHandle, ExecutionContext, HostContext, HostOutput, Plugin, PluginFrame,
};
pub use settings::{
    PathDialogKind, SettingItem, SettingKind, SettingsSchema, SettingsSection, StatusEntry,
};
pub use source::*;

#[doc(hidden)]
pub mod __private {
    use std::{cell::RefCell, ffi::c_void, mem::size_of};

    use crate::{
        BatchReadStatus, CameraConfigurationSnapshotV1, CameraSourcePlugin, CameraSourceSession,
        ControlPlugin, EventBatchSink, EventStoreHandle, ExecutionContext, FfiBatchReadStatus,
        FfiEventBatchSink, FfiEventStoreHandle, FfiExecutionContext, FfiOutputCallbacks,
        FfiPluginContext, FfiPluginControlContext, FfiPreviewFrame, FfiSlice, FfiString,
        HostContext, HostOutput, MonitoringSelectionV1, PacketReadStatus, Plugin,
        PluginActionRequest, PluginCapabilities, PluginControlContext, PluginControlVTable,
        PluginDiscontinuity, PluginFrame, PluginInput, PluginServiceRequest, PluginSourceVTable,
        PluginVTable, SourceLoss, PLUGIN_ABI_VERSION,
    };

    pub struct ExportedPlugin<P> {
        pub plugin: P,
        pub schema_json: RefCell<Vec<u8>>,
        pub setting_json: RefCell<Vec<u8>>,
        pub status_json: RefCell<Vec<u8>>,
        pub host_views_json: RefCell<Vec<u8>>,
        pub host_view_dataset_bytes: RefCell<Vec<u8>>,
        pub action_error_bytes: RefCell<Vec<u8>>,
        pub service_reply_json: RefCell<Vec<u8>>,
        pub control_snapshots_json: RefCell<Vec<u8>>,
        pub source_descriptor_json: RefCell<Vec<u8>>,
        pub source_capabilities_json: RefCell<Vec<u8>>,
        pub source_devices_json: RefCell<Vec<u8>>,
        pub source_open_error_bytes: RefCell<Vec<u8>>,
    }

    pub struct ExportedSourceSession {
        session: Box<dyn CameraSourceSession>,
        output_bytes: RefCell<Vec<u8>>,
    }

    impl ExportedSourceSession {
        pub(crate) fn new(session: Box<dyn CameraSourceSession>) -> Self {
            Self {
                session,
                output_bytes: RefCell::new(Vec::new()),
            }
        }
    }

    impl<P: Default> ExportedPlugin<P> {
        fn new() -> Self {
            Self {
                plugin: P::default(),
                schema_json: RefCell::new(Vec::new()),
                setting_json: RefCell::new(Vec::new()),
                status_json: RefCell::new(Vec::new()),
                host_views_json: RefCell::new(Vec::new()),
                host_view_dataset_bytes: RefCell::new(Vec::new()),
                action_error_bytes: RefCell::new(Vec::new()),
                service_reply_json: RefCell::new(Vec::new()),
                control_snapshots_json: RefCell::new(Vec::new()),
                source_descriptor_json: RefCell::new(Vec::new()),
                source_capabilities_json: RefCell::new(Vec::new()),
                source_devices_json: RefCell::new(Vec::new()),
                source_open_error_bytes: RefCell::new(Vec::new()),
            }
        }
    }

    unsafe fn instance_ref<'a, P>(instance: *const c_void) -> Option<&'a ExportedPlugin<P>> {
        if instance.is_null() {
            None
        } else {
            Some(unsafe { &*(instance.cast::<ExportedPlugin<P>>()) })
        }
    }

    unsafe fn instance_mut<'a, P>(instance: *mut c_void) -> Option<&'a mut ExportedPlugin<P>> {
        if instance.is_null() {
            None
        } else {
            Some(unsafe { &mut *(instance.cast::<ExportedPlugin<P>>()) })
        }
    }

    unsafe fn session_mut<'a>(session: *mut c_void) -> Option<&'a mut ExportedSourceSession> {
        if session.is_null() {
            None
        } else {
            Some(unsafe { &mut *(session.cast::<ExportedSourceSession>()) })
        }
    }

    unsafe extern "C" fn abi_create<P: Plugin>() -> *mut c_void {
        std::panic::catch_unwind(|| {
            Box::into_raw(Box::new(ExportedPlugin::<P>::new())) as *mut c_void
        })
        .unwrap_or(std::ptr::null_mut())
    }

    unsafe extern "C" fn abi_destroy<P: Plugin>(instance: *mut c_void) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if !instance.is_null() {
                drop(unsafe { Box::from_raw(instance.cast::<ExportedPlugin<P>>()) });
            }
        }));
    }

    unsafe extern "C" fn abi_name<P: Plugin>(instance: *const c_void) -> FfiString {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe { instance_ref::<P>(instance) }
                .map(|cell| FfiString::from(cell.plugin.name()))
                .unwrap_or_default()
        }))
        .unwrap_or_default()
    }

    unsafe extern "C" fn abi_description<P: Plugin>(instance: *const c_void) -> FfiString {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe { instance_ref::<P>(instance) }
                .map(|cell| FfiString::from(cell.plugin.description()))
                .unwrap_or_default()
        }))
        .unwrap_or_default()
    }

    unsafe extern "C" fn abi_reset<P: Plugin>(instance: *mut c_void) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(cell) = unsafe { instance_mut::<P>(instance) } {
                cell.plugin.reset();
            }
        }));
    }

    unsafe extern "C" fn abi_on_discontinuity<P: Plugin>(
        instance: *mut c_void,
        reason: PluginDiscontinuity,
    ) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(cell) = unsafe { instance_mut::<P>(instance) } {
                cell.plugin.on_discontinuity(reason);
            }
        }));
    }

    unsafe extern "C" fn abi_input_kind<P: Plugin>(instance: *const c_void) -> PluginInput {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe { instance_ref::<P>(instance) }
                .map(|cell| cell.plugin.input_kind())
                .unwrap_or(PluginInput::FrameOnly)
        }))
        .unwrap_or(PluginInput::FrameOnly)
    }

    unsafe extern "C" fn abi_capabilities<P: Plugin>(
        instance: *const c_void,
    ) -> PluginCapabilities {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe { instance_ref::<P>(instance) }
                .map(|cell| cell.plugin.capabilities())
                .unwrap_or_default()
        }))
        .unwrap_or_default()
    }

    unsafe extern "C" fn abi_num_dependencies<P: Plugin>(instance: *const c_void) -> usize {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe { instance_ref::<P>(instance) }
                .map(|cell| cell.plugin.dependencies().len())
                .unwrap_or(0)
        }))
        .unwrap_or(0)
    }

    unsafe extern "C" fn abi_dependency<P: Plugin>(
        instance: *const c_void,
        index: usize,
    ) -> FfiString {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe { instance_ref::<P>(instance) }
                .and_then(|cell| {
                    cell.plugin
                        .dependencies()
                        .get(index)
                        .copied()
                        .map(FfiString::from)
                })
                .unwrap_or_default()
        }))
        .unwrap_or_default()
    }

    unsafe extern "C" fn abi_process_frame<P: Plugin>(
        instance: *mut c_void,
        frame: *const FfiPreviewFrame,
        output: *mut FfiOutputCallbacks,
        context: *mut FfiPluginContext,
        event_store: *const FfiEventStoreHandle,
    ) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_mut::<P>(instance) }) else {
                return;
            };
            let Some(frame) = (unsafe { frame.as_ref() }) else {
                return;
            };
            let Some(output) = (unsafe { output.as_mut() }) else {
                return;
            };
            let Some(context) = (unsafe { context.as_mut() }) else {
                return;
            };
            let Some(event_store) = (unsafe { event_store.as_ref() }) else {
                return;
            };

            let frame = PluginFrame::new(frame);
            let mut output = HostOutput::new(output);
            let mut context = HostContext::new(context);
            let event_store = EventStoreHandle::new(event_store);
            cell.plugin
                .process_frame(&frame, &mut output, &mut context, &event_store);
        }));
    }

    unsafe extern "C" fn abi_on_action<P: Plugin>(
        instance: *mut c_void,
        request_json: FfiSlice<u8>,
        execution: FfiExecutionContext,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_mut::<P>(instance) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return false;
            };
            let Ok(request) =
                serde_json::from_slice::<PluginActionRequest>(unsafe { request_json.as_slice() })
            else {
                unsafe {
                    write_bytes(
                        &cell.action_error_bytes,
                        b"invalid PluginActionRequest JSON".to_vec(),
                        out_ptr,
                        out_len,
                    );
                }
                return false;
            };
            let execution = ExecutionContext::from_ffi(&execution);
            match cell.plugin.on_action(&request, &execution) {
                Ok(()) => {
                    unsafe { clear_out_bytes(out_ptr, out_len) };
                    true
                }
                Err(err) => {
                    unsafe {
                        write_bytes(&cell.action_error_bytes, err.into_bytes(), out_ptr, out_len);
                    }
                    false
                }
            }
        }))
        .unwrap_or_else(|_| {
            unsafe { clear_out_bytes(out_ptr, out_len) };
            false
        })
    }

    unsafe extern "C" fn abi_settings_schema<P: Plugin>(
        instance: *const c_void,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_ref::<P>(instance) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return;
            };
            let json = serde_json::to_vec(&cell.plugin.settings_schema()).unwrap_or_default();
            unsafe { write_bytes(&cell.schema_json, json, out_ptr, out_len) };
        }));
        if result.is_err() {
            unsafe { clear_out_bytes(out_ptr, out_len) };
        }
    }

    unsafe extern "C" fn abi_get_setting<P: Plugin>(
        instance: *const c_void,
        key: FfiString,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_ref::<P>(instance) }) else {
                return false;
            };
            let Ok(key) = (unsafe { key.as_str() }) else {
                return false;
            };
            let Some(value) = cell.plugin.get_setting(key) else {
                return false;
            };
            let json = serde_json::to_vec(&value).unwrap_or_default();
            unsafe { write_bytes(&cell.setting_json, json, out_ptr, out_len) };
            true
        }))
        .unwrap_or(false)
    }

    unsafe extern "C" fn abi_set_setting<P: Plugin>(
        instance: *mut c_void,
        key: FfiString,
        value: FfiSlice<u8>,
    ) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_mut::<P>(instance) }) else {
                return false;
            };
            let Ok(key) = (unsafe { key.as_str() }) else {
                return false;
            };
            let Ok(value) =
                serde_json::from_slice::<serde_json::Value>(unsafe { value.as_slice() })
            else {
                return false;
            };
            cell.plugin.set_setting(key, value).is_ok()
        }))
        .unwrap_or(false)
    }

    unsafe extern "C" fn abi_status_entries<P: Plugin>(
        instance: *const c_void,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_ref::<P>(instance) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return;
            };
            let json = serde_json::to_vec(&cell.plugin.status_entries()).unwrap_or_default();
            unsafe { write_bytes(&cell.status_json, json, out_ptr, out_len) };
        }));
        if result.is_err() {
            unsafe { clear_out_bytes(out_ptr, out_len) };
        }
    }

    unsafe extern "C" fn abi_host_views<P: Plugin>(
        instance: *const c_void,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_ref::<P>(instance) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return;
            };
            let json = serde_json::to_vec(&cell.plugin.host_views()).unwrap_or_default();
            unsafe { write_bytes(&cell.host_views_json, json, out_ptr, out_len) };
        }));
        if result.is_err() {
            unsafe { clear_out_bytes(out_ptr, out_len) };
        }
    }

    unsafe extern "C" fn abi_host_view_dataset<P: Plugin>(
        instance: *const c_void,
        dataset_id: FfiString,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_ref::<P>(instance) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return false;
            };
            let Ok(dataset_id) = (unsafe { dataset_id.as_str() }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return false;
            };
            let Some(bytes) = cell.plugin.host_view_dataset(dataset_id) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return false;
            };
            unsafe { write_bytes(&cell.host_view_dataset_bytes, bytes, out_ptr, out_len) };
            true
        }))
        .unwrap_or_else(|_| {
            unsafe { clear_out_bytes(out_ptr, out_len) };
            false
        })
    }

    unsafe extern "C" fn abi_host_view_dataset_generation<P: Plugin>(
        instance: *const c_void,
        dataset_id: FfiString,
    ) -> u64 {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_ref::<P>(instance) }) else {
                return 0;
            };
            let Ok(dataset_id) = (unsafe { dataset_id.as_str() }) else {
                return 0;
            };
            cell.plugin.host_view_dataset_generation(dataset_id)
        }))
        .unwrap_or(0)
    }

    unsafe extern "C" fn abi_process_control<P: ControlPlugin>(
        instance: *mut c_void,
        context: *mut FfiPluginControlContext,
    ) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_mut::<P>(instance) }) else {
                return;
            };
            let Some(context) = (unsafe { context.as_mut() }) else {
                return;
            };
            let mut context = PluginControlContext::new(context);
            cell.plugin.process_control(&mut context);
        }));
    }

    unsafe extern "C" fn abi_handle_service_request<P: ControlPlugin>(
        instance: *mut c_void,
        request_json: FfiSlice<u8>,
        binary_payload: FfiSlice<u8>,
        execution: FfiExecutionContext,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_mut::<P>(instance) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return;
            };
            let Ok(request) =
                serde_json::from_slice::<PluginServiceRequest>(unsafe { request_json.as_slice() })
            else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return;
            };
            if unsafe { execution.session_id.as_str() }.is_err() {
                // A malformed host context must fail closed, especially when it
                // claims that live hardware effects are allowed. Do not let
                // `from_ffi` turn this into an anonymous session and dispatch it.
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return;
            }
            let execution = ExecutionContext::from_ffi(&execution);
            let reply = cell.plugin.handle_service_request_binary(
                &request,
                unsafe { binary_payload.as_slice() },
                &execution,
            );
            let json = serde_json::to_vec(&reply).unwrap_or_default();
            unsafe { write_bytes(&cell.service_reply_json, json, out_ptr, out_len) };
        }));
        if result.is_err() {
            unsafe { clear_out_bytes(out_ptr, out_len) };
        }
    }

    unsafe extern "C" fn abi_control_snapshots<P: ControlPlugin>(
        instance: *const c_void,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_ref::<P>(instance) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return;
            };
            let json = serde_json::to_vec(&cell.plugin.control_snapshots()).unwrap_or_default();
            unsafe { write_bytes(&cell.control_snapshots_json, json, out_ptr, out_len) };
        }));
        if result.is_err() {
            unsafe { clear_out_bytes(out_ptr, out_len) };
        }
    }

    unsafe extern "C" fn abi_source_descriptor<P: CameraSourcePlugin>(
        instance: *const c_void,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_ref::<P>(instance) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return;
            };
            match serde_json::to_vec(&cell.plugin.source_descriptor()) {
                Ok(json) => unsafe {
                    write_bytes(&cell.source_descriptor_json, json, out_ptr, out_len)
                },
                Err(_) => unsafe { clear_out_bytes(out_ptr, out_len) },
            }
        }));
        if result.is_err() {
            unsafe { clear_out_bytes(out_ptr, out_len) };
        }
    }

    unsafe extern "C" fn abi_source_capabilities<P: CameraSourcePlugin>(
        instance: *const c_void,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_ref::<P>(instance) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return;
            };
            match serde_json::to_vec(&cell.plugin.source_capabilities()) {
                Ok(json) => unsafe {
                    write_bytes(&cell.source_capabilities_json, json, out_ptr, out_len)
                },
                Err(_) => unsafe { clear_out_bytes(out_ptr, out_len) },
            }
        }));
        if result.is_err() {
            unsafe { clear_out_bytes(out_ptr, out_len) };
        }
    }

    unsafe extern "C" fn abi_source_devices<P: CameraSourcePlugin>(
        instance: *const c_void,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_ref::<P>(instance) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return;
            };
            match serde_json::to_vec(&cell.plugin.list_devices()) {
                Ok(json) => unsafe {
                    write_bytes(&cell.source_devices_json, json, out_ptr, out_len)
                },
                Err(_) => unsafe { clear_out_bytes(out_ptr, out_len) },
            }
        }));
        if result.is_err() {
            unsafe { clear_out_bytes(out_ptr, out_len) };
        }
    }

    unsafe fn write_source_open_error<P>(
        instance: *mut c_void,
        message: &[u8],
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) {
        if let Some(cell) = unsafe { instance_mut::<P>(instance) } {
            unsafe {
                write_bytes(
                    &cell.source_open_error_bytes,
                    message.to_vec(),
                    out_ptr,
                    out_len,
                )
            };
        } else {
            unsafe { clear_out_bytes(out_ptr, out_len) };
        }
    }

    unsafe extern "C" fn abi_source_open_session<P: CameraSourcePlugin>(
        instance: *mut c_void,
        device_id: FfiString,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> *mut c_void {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(cell) = (unsafe { instance_mut::<P>(instance) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return std::ptr::null_mut();
            };
            let device_id = match unsafe { device_id.as_str() } {
                Ok(device_id) => device_id,
                Err(err) => {
                    unsafe {
                        write_bytes(
                            &cell.source_open_error_bytes,
                            format!("invalid device_id UTF-8: {err}").into_bytes(),
                            out_ptr,
                            out_len,
                        )
                    };
                    return std::ptr::null_mut();
                }
            };
            match cell.plugin.open_source(device_id) {
                Ok(session) => {
                    unsafe { clear_out_bytes(out_ptr, out_len) };
                    Box::into_raw(Box::new(ExportedSourceSession::new(session))) as *mut c_void
                }
                Err(err) => {
                    unsafe {
                        write_bytes(
                            &cell.source_open_error_bytes,
                            err.into_bytes(),
                            out_ptr,
                            out_len,
                        )
                    };
                    std::ptr::null_mut()
                }
            }
        }))
        .unwrap_or_else(|_| {
            unsafe {
                write_source_open_error::<P>(
                    instance,
                    b"camera source open_session panicked",
                    out_ptr,
                    out_len,
                )
            };
            std::ptr::null_mut()
        })
    }

    unsafe extern "C" fn abi_source_destroy_session(session: *mut c_void) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if !session.is_null() {
                drop(unsafe { Box::from_raw(session.cast::<ExportedSourceSession>()) });
            }
        }));
    }

    unsafe fn write_session_error(
        session: *mut c_void,
        message: &[u8],
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) {
        if let Some(session) = unsafe { session_mut(session) } {
            unsafe { write_bytes(&session.output_bytes, message.to_vec(), out_ptr, out_len) };
        } else {
            unsafe { clear_out_bytes(out_ptr, out_len) };
        }
    }

    unsafe extern "C" fn abi_source_start_session(
        session: *mut c_void,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(session) = (unsafe { session_mut(session) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return false;
            };
            match session.session.start() {
                Ok(()) => {
                    unsafe { clear_out_bytes(out_ptr, out_len) };
                    true
                }
                Err(err) => {
                    unsafe {
                        write_bytes(&session.output_bytes, err.into_bytes(), out_ptr, out_len)
                    };
                    false
                }
            }
        }))
        .unwrap_or_else(|_| {
            unsafe {
                write_session_error(
                    session,
                    b"camera source start_session panicked",
                    out_ptr,
                    out_len,
                )
            };
            false
        })
    }

    unsafe extern "C" fn abi_source_stop_session(
        session: *mut c_void,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(session) = (unsafe { session_mut(session) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return false;
            };
            match session.session.stop() {
                Ok(()) => {
                    unsafe { clear_out_bytes(out_ptr, out_len) };
                    true
                }
                Err(err) => {
                    unsafe {
                        write_bytes(&session.output_bytes, err.into_bytes(), out_ptr, out_len)
                    };
                    false
                }
            }
        }))
        .unwrap_or_else(|_| {
            unsafe {
                write_session_error(
                    session,
                    b"camera source stop_session panicked",
                    out_ptr,
                    out_len,
                )
            };
            false
        })
    }

    unsafe extern "C" fn abi_source_configure_session(
        session: *mut c_void,
        config_json: FfiSlice<u8>,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(session) = (unsafe { session_mut(session) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return false;
            };
            let config = match serde_json::from_slice::<CameraConfigurationSnapshotV1>(unsafe {
                config_json.as_slice()
            }) {
                Ok(config) => config,
                Err(err) => {
                    unsafe {
                        write_bytes(
                            &session.output_bytes,
                            format!("invalid CameraConfigurationSnapshotV1 JSON: {err}")
                                .into_bytes(),
                            out_ptr,
                            out_len,
                        )
                    };
                    return false;
                }
            };
            match session.session.configure(&config) {
                Ok(()) => {
                    unsafe { clear_out_bytes(out_ptr, out_len) };
                    true
                }
                Err(err) => {
                    unsafe {
                        write_bytes(&session.output_bytes, err.into_bytes(), out_ptr, out_len)
                    };
                    false
                }
            }
        }))
        .unwrap_or_else(|_| {
            unsafe {
                write_session_error(
                    session,
                    b"camera source configure_session panicked",
                    out_ptr,
                    out_len,
                )
            };
            false
        })
    }

    unsafe extern "C" fn abi_source_read_batch(
        session: *mut c_void,
        timeout_ms: u32,
        sink: *mut FfiEventBatchSink,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> FfiBatchReadStatus {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(session) = (unsafe { session_mut(session) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return FfiBatchReadStatus::Error;
            };
            let Some(sink) = (unsafe { sink.as_mut() }) else {
                unsafe {
                    write_bytes(
                        &session.output_bytes,
                        b"null event batch sink".to_vec(),
                        out_ptr,
                        out_len,
                    )
                };
                return FfiBatchReadStatus::Error;
            };
            let mut sink = EventBatchSink::new(sink);
            match session.session.read_batch(timeout_ms, &mut sink) {
                Ok(status) => {
                    unsafe { clear_out_bytes(out_ptr, out_len) };
                    match status {
                        BatchReadStatus::Ready => FfiBatchReadStatus::Ready,
                        BatchReadStatus::Timeout => FfiBatchReadStatus::Timeout,
                        BatchReadStatus::Eof => FfiBatchReadStatus::Eof,
                    }
                }
                Err(err) => {
                    unsafe {
                        write_bytes(&session.output_bytes, err.into_bytes(), out_ptr, out_len)
                    };
                    FfiBatchReadStatus::Error
                }
            }
        }))
        .unwrap_or_else(|_| {
            unsafe {
                write_session_error(
                    session,
                    b"camera source read_batch panicked",
                    out_ptr,
                    out_len,
                )
            };
            FfiBatchReadStatus::Error
        })
    }

    unsafe extern "C" fn abi_source_read_monitoring(
        session: *mut c_void,
        selection_json: FfiSlice<u8>,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(session) = (unsafe { session_mut(session) }) else {
                unsafe { clear_out_bytes(out_ptr, out_len) };
                return false;
            };
            let selection = match serde_json::from_slice::<MonitoringSelectionV1>(unsafe {
                selection_json.as_slice()
            }) {
                Ok(selection) => selection,
                Err(err) => {
                    unsafe {
                        write_bytes(
                            &session.output_bytes,
                            format!("invalid MonitoringSelectionV1 JSON: {err}").into_bytes(),
                            out_ptr,
                            out_len,
                        )
                    };
                    return false;
                }
            };
            match session.session.read_monitoring(selection) {
                Ok(monitoring) => match serde_json::to_vec(&monitoring) {
                    Ok(json) => {
                        unsafe { write_bytes(&session.output_bytes, json, out_ptr, out_len) };
                        true
                    }
                    Err(err) => {
                        unsafe {
                            write_bytes(
                                &session.output_bytes,
                                format!("failed to serialize SensorMonitoringV1: {err}")
                                    .into_bytes(),
                                out_ptr,
                                out_len,
                            )
                        };
                        false
                    }
                },
                Err(err) => {
                    unsafe {
                        write_bytes(&session.output_bytes, err.into_bytes(), out_ptr, out_len)
                    };
                    false
                }
            }
        }))
        .unwrap_or_else(|_| {
            unsafe {
                write_session_error(
                    session,
                    b"camera source read_monitoring panicked",
                    out_ptr,
                    out_len,
                )
            };
            false
        })
    }

    unsafe extern "C" fn abi_source_read_packet(
        session: *mut c_void,
        timeout_ms: u32,
        buffer: *mut u8,
        capacity: usize,
        written: *mut usize,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> FfiBatchReadStatus {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe { clear_out_bytes(out_ptr, out_len) };
            let Some(written) = (unsafe { written.as_mut() }) else {
                return FfiBatchReadStatus::Error;
            };
            *written = 0;
            let Some(session) = (unsafe { session_mut(session) }) else {
                return FfiBatchReadStatus::Error;
            };
            let result = if buffer.is_null() {
                Err("null packet buffer".to_owned())
            } else {
                // SAFETY: the host passes an exclusive, initialized buffer of
                // `capacity` bytes that stays valid for this call.
                let buffer = unsafe { std::slice::from_raw_parts_mut(buffer, capacity) };
                session.session.read_packet(timeout_ms, buffer)
            };
            match result {
                Ok(PacketReadStatus::Ready(len)) if len > capacity => {
                    let message =
                        format!("read_packet reported {len} bytes for a {capacity}-byte buffer");
                    unsafe {
                        write_bytes(
                            &session.output_bytes,
                            message.into_bytes(),
                            out_ptr,
                            out_len,
                        )
                    };
                    FfiBatchReadStatus::Error
                }
                Ok(PacketReadStatus::Ready(len)) => {
                    *written = len;
                    FfiBatchReadStatus::Ready
                }
                Ok(PacketReadStatus::Timeout) => FfiBatchReadStatus::Timeout,
                Ok(PacketReadStatus::Eof) => FfiBatchReadStatus::Eof,
                Err(err) => {
                    unsafe {
                        write_bytes(&session.output_bytes, err.into_bytes(), out_ptr, out_len)
                    };
                    FfiBatchReadStatus::Error
                }
            }
        }))
        .unwrap_or_else(|_| {
            unsafe {
                write_session_error(
                    session,
                    b"camera source read_packet panicked",
                    out_ptr,
                    out_len,
                )
            };
            FfiBatchReadStatus::Error
        })
    }

    unsafe extern "C" fn abi_source_read_loss(session: *mut c_void, out: *mut SourceLoss) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (Some(session), Some(out)) =
                (unsafe { session_mut(session) }, unsafe { out.as_mut() })
            else {
                return false;
            };
            match session.session.loss() {
                Some(loss) => {
                    *out = loss;
                    true
                }
                None => false,
            }
        }))
        .unwrap_or(false)
    }

    pub const fn build_vtable<P: Plugin>(
        control_vtable: *const PluginControlVTable,
        source_vtable: *const PluginSourceVTable,
    ) -> PluginVTable {
        PluginVTable {
            vtable_size: size_of::<PluginVTable>(),
            abi_version: PLUGIN_ABI_VERSION,
            create: abi_create::<P>,
            destroy: abi_destroy::<P>,
            name: abi_name::<P>,
            description: abi_description::<P>,
            reset: abi_reset::<P>,
            on_discontinuity: abi_on_discontinuity::<P>,
            input_kind: abi_input_kind::<P>,
            capabilities: abi_capabilities::<P>,
            num_dependencies: abi_num_dependencies::<P>,
            dependency: abi_dependency::<P>,
            process_frame: abi_process_frame::<P>,
            on_action: abi_on_action::<P>,
            settings_schema: abi_settings_schema::<P>,
            get_setting: abi_get_setting::<P>,
            set_setting: abi_set_setting::<P>,
            status_entries: abi_status_entries::<P>,
            host_views: abi_host_views::<P>,
            host_view_dataset: abi_host_view_dataset::<P>,
            host_view_dataset_generation: abi_host_view_dataset_generation::<P>,
            control_vtable,
            source_vtable,
        }
    }

    pub const fn build_control_vtable<P: ControlPlugin>() -> PluginControlVTable {
        PluginControlVTable {
            vtable_size: size_of::<PluginControlVTable>(),
            process_control: abi_process_control::<P>,
            handle_service_request: abi_handle_service_request::<P>,
            control_snapshots: abi_control_snapshots::<P>,
        }
    }

    pub const fn build_source_vtable<P: CameraSourcePlugin>() -> PluginSourceVTable {
        PluginSourceVTable {
            vtable_size: size_of::<PluginSourceVTable>(),
            descriptor: abi_source_descriptor::<P>,
            capabilities: abi_source_capabilities::<P>,
            list_devices: abi_source_devices::<P>,
            open_session: abi_source_open_session::<P>,
            destroy_session: abi_source_destroy_session,
            start_session: abi_source_start_session,
            stop_session: abi_source_stop_session,
            configure_session: abi_source_configure_session,
            read_batch: abi_source_read_batch,
            read_monitoring: abi_source_read_monitoring,
            read_packet: abi_source_read_packet,
            read_loss: abi_source_read_loss,
        }
    }

    /// Stores `bytes` in `scratch` and exposes the buffer through raw out-pointers.
    ///
    /// # Safety
    /// When non-null, `out_ptr` and `out_len` must be valid writable pointers for one value each.
    pub unsafe fn write_bytes(
        scratch: &RefCell<Vec<u8>>,
        bytes: Vec<u8>,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) {
        if out_ptr.is_null() || out_len.is_null() {
            return;
        }

        let mut slot = scratch.borrow_mut();
        *slot = bytes;
        unsafe {
            *out_ptr = slot.as_ptr();
            *out_len = slot.len();
        }
    }

    /// Clears raw out-pointers used for returning borrowed byte buffers.
    ///
    /// # Safety
    /// When non-null, `out_ptr` and `out_len` must be valid writable pointers for one value each.
    pub unsafe fn clear_out_bytes(out_ptr: *mut *const u8, out_len: *mut usize) {
        if out_ptr.is_null() || out_len.is_null() {
            return;
        }
        unsafe {
            *out_ptr = std::ptr::null();
            *out_len = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        context::{
            ActionScopePayload, HostActionDescriptor, HostActionScope, HostDatasetDescriptor,
            HostDatasetDisplayMetadata, HostDatasetKind, HostViewDescriptor, HostViewKind,
            HostViewPlacement, HostViewRegistry, Image2dV1, PluginActionRequest, Series1dLine,
            Series1dPoint, Series1dV1, StreamMetadata, TableColumn, TableColumnData,
            TableColumnValues, TableCoordinateSpace2d, TableCoordinateSpace3d, TableDatasetV1,
            TableSchema, TableValueType, CTX_SENSOR_MONITORING, CTX_STREAM_METADATA,
        },
        settings::{
            PathDialogKind, SettingItem, SettingKind, SettingsSchema, SettingsSection, StatusEntry,
        },
        AnalysisSeverity, BiasCodeReadbackV1, EventStoreFrameAtFn,
        EventStoreFrameRangeForTimestampsFn, FfiCdEvent, FfiColorRgba, FfiEventFrame,
        FfiEventStoreHandle, FfiMarkerOverlayItem, FfiOutputCallbacks, FfiPixel,
        FfiPluginControlContext, FfiSlice, FfiString, HostCommand, HostCommandOutcome,
        HostCommandReply, HostCommandRequest, HostViewDatasetGenerationFn, MarkerShape,
        PluginActionFn, PluginCapabilities, PluginCapabilitiesFn, PluginControlInbox,
        PluginControlSnapshot, PluginControlVTable, PluginDiscontinuity, PluginDiscontinuityFn,
        PluginInput, PluginServiceOutcome, PluginServiceReply, PluginServiceRequest,
        PluginStateKind, PluginVTable, SensorBiasReadbackV1, PLUGIN_ABI_VERSION,
    };

    fn camera_configuration_snapshot() -> crate::CameraConfigurationSnapshotV1 {
        crate::CameraConfigurationSnapshotV1 {
            schema_version: 1,
            driver_id: Some("mock-driver".into()),
            biases: [("diff_on".into(), 12), ("diff_off".into(), -7)]
                .into_iter()
                .collect(),
            roi: crate::RoiV1 {
                x: 0,
                y: 0,
                width: 640,
                height: 480,
            },
            masked_pixels: Vec::new(),
            digital_filter: crate::CameraDigitalFilterV1 {
                stc_enabled: false,
                stc_threshold_us: 1_000,
                trail_enabled: false,
                erc_enabled: Some(false),
            },
            external_trigger: crate::CameraExternalTriggerV1::default(),
            parameters: Default::default(),
            global: crate::CameraGlobalSettingsV1 {
                nm_per_pixel: 1_000.0,
                pixel_scale_calibrated: false,
                sensor_width: 640,
                sensor_height: 480,
                acq_time_ms: 50,
                event_store_budget_mib: 100,
                preview_interval_ms: 33,
                point_cloud_interval_ms: 67,
                disk_writer_buffer_mib: 4,
                record_sensor_telemetry: false,
            },
        }
    }

    #[test]
    fn recording_root_is_optional_in_host_command_json() {
        let legacy = serde_json::json!({"command": "start_recording", "run_id": "run", "base_path": "point"});
        let command: HostCommand = serde_json::from_value(legacy).unwrap();
        assert!(matches!(
            &command,
            HostCommand::StartRecording { root_dir: None, .. }
        ));
        assert!(serde_json::to_value(command)
            .unwrap()
            .get("root_dir")
            .is_none());
        let explicit = serde_json::json!({"command": "start_recording", "run_id": "run", "base_path": "point", "root_dir": "/chosen"});
        let command: HostCommand = serde_json::from_value(explicit).unwrap();
        assert!(
            matches!(&command, HostCommand::StartRecording { root_dir: Some(root), .. } if root == "/chosen")
        );
        assert_eq!(
            serde_json::to_value(command).unwrap()["root_dir"],
            "/chosen"
        );
    }

    #[test]
    fn ffi_layouts_are_stable() {
        assert_eq!(std::mem::size_of::<FfiSlice<u8>>(), 16);
        assert_eq!(std::mem::size_of::<FfiString>(), 16);
        assert_eq!(std::mem::size_of::<FfiCdEvent>(), 16);
        assert_eq!(std::mem::size_of::<FfiEventFrame>(), 32);
        assert_eq!(std::mem::size_of::<FfiColorRgba>(), 4);
        assert_eq!(std::mem::size_of::<FfiPixel>(), 4);
        assert_eq!(std::mem::size_of::<MarkerShape>(), 4);
        assert_eq!(std::mem::size_of::<FfiMarkerOverlayItem>(), 88);
        assert_eq!(std::mem::size_of::<FfiEventStoreHandle>(), 40);
        assert_eq!(std::mem::size_of::<FfiOutputCallbacks>(), 24);
        assert_eq!(std::mem::size_of::<crate::FfiPluginContext>(), 72);
        assert_eq!(std::mem::size_of::<PluginVTable>(), 184);
        assert_eq!(std::mem::size_of::<PluginControlVTable>(), 32);
        assert_eq!(std::mem::size_of::<FfiPluginControlContext>(), 80);
        assert_eq!(std::mem::size_of::<crate::PluginSourceVTable>(), 104);
        assert_eq!(std::mem::size_of::<crate::FfiEventBatchSink>(), 16);
        assert_eq!(std::mem::size_of::<crate::FfiBatchReadStatus>(), 4);
        assert_eq!(std::mem::size_of::<EventStoreFrameAtFn>(), 8);
        assert_eq!(
            std::mem::size_of::<EventStoreFrameRangeForTimestampsFn>(),
            8
        );
        assert_eq!(std::mem::size_of::<HostViewDatasetGenerationFn>(), 8);
        assert_eq!(std::mem::size_of::<PluginCapabilitiesFn>(), 8);
        assert_eq!(std::mem::size_of::<PluginActionFn>(), 8);
        assert_eq!(std::mem::size_of::<PluginDiscontinuityFn>(), 8);
        assert_eq!(std::mem::size_of::<PluginStateKind>(), 4);
        assert_eq!(std::mem::size_of::<PluginDiscontinuity>(), 4);
        assert_eq!(std::mem::size_of::<crate::FfiExternalTriggerEvent>(), 16);
        assert_eq!(std::mem::align_of::<crate::FfiExternalTriggerEvent>(), 8);
        assert_eq!(std::mem::size_of::<crate::ExecutionMode>(), 4);
        assert_eq!(std::mem::size_of::<crate::FfiExecutionContext>(), 32);
        assert_eq!(PLUGIN_ABI_VERSION, 7);
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn plugins_without_a_camera_source_keep_loading_after_source_changes() {
        // ABI v7 as released with 3.0.0. A change here locks out every installed
        // plugin and needs a new `PLUGIN_ABI_VERSION`. `PluginSourceVTable` may
        // grow without one: only camera plugins carry it, and the host checks
        // its size on its own.
        assert_eq!(std::mem::size_of::<PluginVTable>(), 184);
        assert_eq!(std::mem::size_of::<PluginControlVTable>(), 32);
    }

    #[test]
    fn settings_schema_round_trips_through_json() {
        let schema = SettingsSchema {
            sections: vec![SettingsSection {
                label: "Main".into(),
                description: Some("Example section".into()),
                default_open: true,
                items: vec![
                    SettingItem {
                        key: "enabled".into(),
                        label: "Enabled".into(),
                        tooltip: Some("Turns the plugin on.".into()),
                        kind: SettingKind::Bool { default: true },
                    },
                    SettingItem {
                        key: "mode".into(),
                        label: "Mode".into(),
                        tooltip: None,
                        kind: SettingKind::Enum {
                            variants: vec!["One".into(), "Two".into()],
                            default: 1,
                        },
                    },
                    SettingItem {
                        key: "run_name".into(),
                        label: "Run name".into(),
                        tooltip: None,
                        kind: SettingKind::Text {
                            default: "run".into(),
                        },
                    },
                    SettingItem {
                        key: "data_dir".into(),
                        label: "Data directory".into(),
                        tooltip: None,
                        kind: SettingKind::Path {
                            dialog: PathDialogKind::Directory,
                            default: String::new(),
                        },
                    },
                    SettingItem {
                        key: "save_snapshot".into(),
                        label: "Save snapshot".into(),
                        tooltip: None,
                        kind: SettingKind::Button { enabled: false },
                    },
                ],
            }],
        };

        let json = serde_json::to_vec(&schema).expect("schema must serialize");
        let decoded: SettingsSchema =
            serde_json::from_slice(&json).expect("schema must deserialize");
        assert_eq!(decoded, schema);
    }

    #[test]
    fn button_without_enabled_field_defaults_to_enabled() {
        let decoded: SettingKind =
            serde_json::from_str(r#"{"kind":"button"}"#).expect("legacy button deserializes");
        assert_eq!(decoded, SettingKind::Button { enabled: true });
    }

    #[test]
    fn stream_metadata_round_trips_through_json() {
        let settings = StreamMetadata {
            pixel_pitch_nm: 65.0,
            pixel_scale_calibrated: true,
            sensor_width: 640,
            sensor_height: 480,
            driver_id: "simulated".into(),
            source_is_virtual: true,
            acq_time_ms: 50,
            event_store_budget_bytes: 100 * 1024 * 1024,
            record_sensor_telemetry: true,
            roi: crate::RoiV1 {
                x: 4,
                y: 8,
                width: 320,
                height: 240,
            },
            masked_pixels: vec![(1, 2), (3, 4)],
            active_filters: vec!["trail".into()],
        };

        let json = serde_json::to_vec(&settings).expect("metadata must serialize");
        let decoded: StreamMetadata =
            serde_json::from_slice(&json).expect("metadata must deserialize");
        assert_eq!(decoded, settings);
        assert_eq!(CTX_STREAM_METADATA, "augur.stream_metadata");
    }

    #[test]
    fn complete_camera_configuration_sources_round_trip() {
        let commands = [
            HostCommand::ApplyCameraConfiguration {
                configuration: crate::CameraConfigurationSourceV1::Current,
            },
            HostCommand::ApplyCameraConfiguration {
                configuration: crate::CameraConfigurationSourceV1::NamedProfile {
                    name: "low noise".into(),
                },
            },
            HostCommand::ApplyCameraConfiguration {
                configuration: crate::CameraConfigurationSourceV1::Snapshot {
                    snapshot: camera_configuration_snapshot(),
                },
            },
        ];
        for command in commands {
            let json = serde_json::to_string(&command).expect("must serialize");
            let decoded: HostCommand = serde_json::from_str(&json).expect("must deserialize");
            assert_eq!(decoded, command);
        }
    }

    #[test]
    fn a_configuration_confirmation_carries_the_sensor_readback() {
        let outcome = HostCommandOutcome::CameraConfigurationApplied {
            snapshot: camera_configuration_snapshot(),
            provenance: crate::CameraConfigurationProvenanceV1 {
                source: "current_configuration".into(),
                profile_name: None,
                schema_version: 1,
                profile_revision: None,
                sha256: "ab".repeat(32),
            },
            readback: SensorBiasReadbackV1 {
                biases: [(
                    "diff_on".into(),
                    BiasCodeReadbackV1 {
                        current: 114,
                        factory_default: 102,
                    },
                )]
                .into_iter()
                .collect(),
            },
            readback_age_s: 0.4,
        };
        let json = serde_json::to_vec(&outcome).expect("must serialize");
        let decoded: HostCommandOutcome = serde_json::from_slice(&json).expect("must deserialize");
        assert_eq!(decoded, outcome);
    }

    #[test]
    fn sensor_monitoring_round_trips_through_json() {
        let monitoring = crate::SensorMonitoringV1 {
            pixel_dead_time_us: Some(6.35),
            illumination_lux: Some(412.0),
            temperature_c: Some(41.3),
            bias_codes: Some(SensorBiasReadbackV1 {
                biases: [(
                    "refr".into(),
                    BiasCodeReadbackV1 {
                        current: 118,
                        factory_default: 138,
                    },
                )]
                .into_iter()
                .collect(),
            }),
            age_s: 0.25,
        };

        let json = serde_json::to_vec(&monitoring).expect("monitoring must serialize");
        let decoded: crate::SensorMonitoringV1 =
            serde_json::from_slice(&json).expect("monitoring must deserialize");
        assert_eq!(decoded, monitoring);
        assert_eq!(CTX_SENSOR_MONITORING, "augur.sensor_monitoring");
    }

    #[test]
    fn sensor_monitoring_tolerates_a_host_that_reports_nothing() {
        let decoded: crate::SensorMonitoringV1 =
            serde_json::from_slice(br#"{"illumination_lux":12.5}"#)
                .expect("partial monitoring must deserialize");
        assert_eq!(decoded.illumination_lux, Some(12.5));
        assert_eq!(decoded.pixel_dead_time_us, None);
        assert_eq!(decoded.bias_codes, None);
        assert_eq!(decoded.age_s, 0.0);
    }

    #[test]
    fn plugin_capabilities_default_to_no_optional_features() {
        let capabilities = PluginCapabilities::default();
        assert!(!capabilities.retained_event_history);
    }

    #[test]
    fn plugin_state_kind_defaults_to_accumulating() {
        assert_eq!(PluginStateKind::default(), PluginStateKind::Accumulating);
    }

    #[test]
    fn ffi_string_and_slice_helpers_preserve_contents() {
        let text = "hello";
        let ffi = FfiString::from(text);
        let numbers = [1u8, 2, 3];
        let slice = FfiSlice::from_slice(&numbers);

        let decoded_text = unsafe { ffi.as_str().expect("ffi string must be utf-8") };
        let decoded_numbers = unsafe { slice.as_slice() };

        assert_eq!(decoded_text, text);
        assert_eq!(decoded_numbers, numbers);
    }

    #[test]
    fn enums_serialize_stably() {
        let phase = serde_json::to_string(&PluginInput::DerivedData).expect("phase json");
        let severity = serde_json::to_string(&AnalysisSeverity::Warning).expect("severity json");
        let status = serde_json::to_string(&StatusEntry::Text("ok".into())).expect("status json");

        assert_eq!(phase, "\"derived_data\"");
        assert_eq!(severity, "\"warning\"");
        assert!(status.contains("\"text\""));
    }

    #[test]
    fn preview_image_descriptors_have_stable_names() {
        // Hosts and plugins of different builds exchange these as JSON.
        assert_eq!(
            serde_json::to_value(HostDatasetKind::RgbImage2dV1).unwrap(),
            serde_json::json!({ "kind": "rgb_image2d_v1" })
        );
        assert_eq!(
            serde_json::to_value(HostViewPlacement::Preview).unwrap(),
            serde_json::json!("preview")
        );
    }

    #[test]
    fn host_view_registry_round_trips_through_json() {
        let registry = HostViewRegistry {
            datasets: vec![
                HostDatasetDescriptor {
                    id: "table.detections".into(),
                    title: "Detections".into(),
                    kind: HostDatasetKind::TableV1(TableSchema {
                        columns: vec![
                            TableColumn {
                                id: "frame".into(),
                                title: "Frame".into(),
                                value_type: TableValueType::U64,
                            },
                            TableColumn {
                                id: "x".into(),
                                title: "X".into(),
                                value_type: TableValueType::F64,
                            },
                            TableColumn {
                                id: "y".into(),
                                title: "Y".into(),
                                value_type: TableValueType::F64,
                            },
                        ],
                        coordinate_space_2d: Some(TableCoordinateSpace2d {
                            x_column: "x".into(),
                            y_column: "y".into(),
                            x_min: 0.0,
                            x_max: 100.0,
                            y_min: 0.0,
                            y_max: 100.0,
                        }),
                        coordinate_space_3d: Some(TableCoordinateSpace3d {
                            x_column: "x".into(),
                            y_column: "y".into(),
                            z_column: "frame".into(),
                            x_min: 0.0,
                            x_max: 100.0,
                            y_min: 0.0,
                            y_max: 100.0,
                            z_min: 0.0,
                            z_max: 20.0,
                        }),
                        row_id_column: Some("frame".into()),
                        time_column: Some("frame".into()),
                        layer_id: Some("detections".into()),
                        semantic_label: Some("detection".into()),
                        provenance: None,
                        column_display: Vec::new(),
                    }),
                    empty_message: "No rows yet".into(),
                    display: Some(HostDatasetDisplayMetadata {
                        layer_title: Some("Detections".into()),
                        default_visibility: Some(true),
                        default_color: Some([255, 180, 80, 255]),
                        default_marker_shape: Some(MarkerShape::Circle),
                        default_size: Some(3.5),
                    }),
                    relations: Vec::new(),
                },
                HostDatasetDescriptor {
                    id: "image.preview".into(),
                    title: "Rendered Image".into(),
                    kind: HostDatasetKind::Image2dV1,
                    empty_message: "No image yet".into(),
                    display: None,
                    relations: Vec::new(),
                },
                HostDatasetDescriptor {
                    id: "series.rate".into(),
                    title: "Rate Series".into(),
                    kind: HostDatasetKind::Series1dV1,
                    empty_message: "No samples yet".into(),
                    display: None,
                    relations: Vec::new(),
                },
            ],
            views: vec![
                HostViewDescriptor {
                    id: "panel.detections".into(),
                    title: "Detections Preview".into(),
                    dataset_id: "table.detections".into(),
                    placement: HostViewPlacement::AnalysisPanel,
                    kind: HostViewKind::CompactTable,
                },
                HostViewDescriptor {
                    id: "window.detections".into(),
                    title: "Detections Window".into(),
                    dataset_id: "table.detections".into(),
                    placement: HostViewPlacement::Window,
                    kind: HostViewKind::Density2dFromTable {
                        x_column: "x".into(),
                        y_column: "y".into(),
                    },
                },
                HostViewDescriptor {
                    id: "window.scatter3d".into(),
                    title: "Detections 3D".into(),
                    dataset_id: "table.detections".into(),
                    placement: HostViewPlacement::Window,
                    kind: HostViewKind::Scatter3dFromTable {
                        x_column: "x".into(),
                        y_column: "y".into(),
                        z_column: "frame".into(),
                    },
                },
                HostViewDescriptor {
                    id: "window.scatter".into(),
                    title: "Detections Scatter".into(),
                    dataset_id: "table.detections".into(),
                    placement: HostViewPlacement::Window,
                    kind: HostViewKind::Scatter2dFromTable {
                        x_column: "x".into(),
                        y_column: "y".into(),
                    },
                },
                HostViewDescriptor {
                    id: "window.image".into(),
                    title: "Rendered Image".into(),
                    dataset_id: "image.preview".into(),
                    placement: HostViewPlacement::Window,
                    kind: HostViewKind::ImageWindow,
                },
                HostViewDescriptor {
                    id: "window.series".into(),
                    title: "Rate Series".into(),
                    dataset_id: "series.rate".into(),
                    placement: HostViewPlacement::Window,
                    kind: HostViewKind::LineSeriesWindow,
                },
            ],
            actions: vec![HostActionDescriptor {
                id: "refine_group".into(),
                title: "Refine selected group".into(),
                scope: HostActionScope::Group {
                    dataset_id: "table.detections".into(),
                    group_column: "track_id".into(),
                },
                param_schema: Some(SettingsSchema {
                    sections: vec![SettingsSection {
                        label: "Parameters".into(),
                        description: None,
                        default_open: true,
                        items: vec![SettingItem {
                            key: "threshold".into(),
                            label: "Threshold".into(),
                            tooltip: None,
                            kind: SettingKind::F64Drag {
                                min: 0.0,
                                max: 10.0,
                                speed: 0.1,
                                default: 3.0,
                            },
                        }],
                    }],
                }),
            }],
        };

        let json = serde_json::to_vec(&registry).expect("registry must serialize");
        let decoded: HostViewRegistry =
            serde_json::from_slice(&json).expect("registry must deserialize");
        assert_eq!(decoded, registry);
    }

    #[test]
    fn plugin_action_request_round_trips_through_json() {
        let requests = [
            PluginActionRequest {
                request_id: 1,
                action_id: "refine_group".into(),
                scope: ActionScopePayload::Group {
                    dataset_id: "table.detections".into(),
                    group_column: "track_id".into(),
                    group_value: "7".into(),
                    row_ids: vec!["row-1".into(), "row-2".into()],
                },
                params: serde_json::json!({ "threshold": 3.5 }),
            },
            PluginActionRequest {
                request_id: 2,
                action_id: "connect".into(),
                scope: ActionScopePayload::Plugin,
                params: serde_json::Value::Null,
            },
        ];

        for req in requests {
            let json = serde_json::to_vec(&req).expect("request must serialize");
            let decoded: PluginActionRequest =
                serde_json::from_slice(&json).expect("request must deserialize");
            assert_eq!(decoded, req);
        }
    }

    #[test]
    fn plugin_control_messages_round_trip_through_json() {
        let inbox = PluginControlInbox {
            service_replies: vec![PluginServiceReply {
                request_id: 7,
                source_plugin_id: "workflow.example".into(),
                target_plugin_id: "device.example".into(),
                service: "apply.v1".into(),
                outcome: PluginServiceOutcome::Accepted {
                    payload: serde_json::json!({"revision": 3}),
                },
            }],
            host_replies: vec![
                HostCommandReply {
                    request_id: 8,
                    outcome: HostCommandOutcome::RecordingStarted {
                        actual_raw_path: "/data/run.raw".into(),
                        started_at: "2026-07-20T12:00:00Z".into(),
                    },
                },
                HostCommandReply {
                    request_id: 9,
                    outcome: HostCommandOutcome::RecordingPartial {
                        actual_raw_path: "/data/run.raw".into(),
                        size: Some(123),
                        sha256: None,
                        duration_us: 42,
                        reason: "writer failed".into(),
                    },
                },
            ],
            snapshots: vec![PluginControlSnapshot {
                plugin_id: "device.example".into(),
                topic: "state.v1".into(),
                revision: 3,
                payload: serde_json::json!({"connected": true}),
            }],
        };
        let encoded = serde_json::to_vec(&inbox).expect("control inbox must encode");
        assert_eq!(
            serde_json::from_slice::<PluginControlInbox>(&encoded).unwrap(),
            inbox
        );

        let request = HostCommandRequest {
            request_id: 9,
            command: HostCommand::StartRecording {
                run_id: "run-9".into(),
                base_path: "/data/run-9".into(),
                root_dir: None,
                metadata: [("reference_set".into(), "ref-1".into())]
                    .into_iter()
                    .collect(),
            },
        };
        let encoded = serde_json::to_vec(&request).expect("host request must encode");
        assert_eq!(
            serde_json::from_slice::<HostCommandRequest>(&encoded).unwrap(),
            request
        );

        let service = PluginServiceRequest {
            request_id: 10,
            source_plugin_id: String::new(),
            target_plugin_id: "device.example".into(),
            service: "output_off.v1".into(),
            payload: serde_json::Value::Null,
        };
        let encoded = serde_json::to_vec(&service).expect("service request must encode");
        assert_eq!(
            serde_json::from_slice::<PluginServiceRequest>(&encoded).unwrap(),
            service
        );
    }

    #[test]
    fn table_dataset_v1_round_trips_through_json_and_binary() {
        let dataset = TableDatasetV1::new(vec![
            TableColumnData {
                column_id: "frame".into(),
                values: TableColumnValues::U64(vec![1, 2]),
            },
            TableColumnData {
                column_id: "x".into(),
                values: TableColumnValues::F64(vec![12.5, 13.5]),
            },
        ])
        .expect("dataset must validate");

        let json = serde_json::to_vec(&dataset).expect("dataset must serialize");
        assert_eq!(TableDatasetV1::from_bytes(&json).unwrap(), dataset);
        let bin = dataset.to_binary().expect("binary");
        assert_eq!(TableDatasetV1::from_bytes(&bin).unwrap(), dataset);
        assert_eq!(dataset.row_count(), 2);
    }

    #[test]
    fn table_dataset_v1_rejects_mismatched_column_lengths() {
        let json = serde_json::json!({
            "columns": [
                {
                    "column_id": "frame",
                    "values": {
                        "value_type": "u64",
                        "values": [1, 2]
                    }
                },
                {
                    "column_id": "x",
                    "values": {
                        "value_type": "f64",
                        "values": [12.5]
                    }
                }
            ]
        });

        let err = serde_json::from_value::<TableDatasetV1>(json)
            .expect_err("dataset must reject mismatched lengths");
        assert!(err.to_string().contains("identical lengths"));
    }

    #[test]
    fn image_dataset_v1_round_trips_through_json_and_binary() {
        let image = Image2dV1::new(2, 2, vec![0.0, 1.0, 2.0, 3.0]).expect("image must validate");

        let json = serde_json::to_vec(&image).expect("image must serialize");
        assert_eq!(Image2dV1::from_bytes(&json).unwrap(), image);
        let bin = image.to_binary().expect("binary");
        assert_eq!(Image2dV1::from_bytes(&bin).unwrap(), image);
        assert_eq!(image.size(), [2, 2]);
    }

    #[test]
    fn image_dataset_v1_rejects_dimension_mismatches() {
        let json = serde_json::json!({
            "width": 2,
            "height": 2,
            "pixels": [0.0, 1.0, 2.0]
        });

        let err = serde_json::from_value::<Image2dV1>(json)
            .expect_err("image must reject mismatched dimensions");
        assert!(err.to_string().contains("pixel count"));
    }

    #[test]
    fn series_dataset_v1_round_trips_through_json_and_binary() {
        let dataset = Series1dV1 {
            x_label: "Frame".into(),
            y_label: "Score".into(),
            lines: vec![Series1dLine {
                name: "Rate".into(),
                points: vec![
                    Series1dPoint { x: 0.0, y: 1.0 },
                    Series1dPoint { x: 1.0, y: 1.5 },
                ],
            }],
        };

        let json = serde_json::to_vec(&dataset).expect("series must serialize");
        assert_eq!(Series1dV1::from_bytes(&json).unwrap(), dataset);
        let bin = dataset.to_binary().expect("binary");
        assert_eq!(Series1dV1::from_bytes(&bin).unwrap(), dataset);
        assert_eq!(dataset.total_points(), 2);
    }
}
