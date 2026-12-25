#[macro_export]
macro_rules! export_plugin {
    ($plugin_ty:ty $(,)?) => {
        const _: () = {
            static __AUGUR_PLUGIN_VTABLE: $crate::PluginVTable =
                $crate::__private::build_vtable::<$plugin_ty>(
                    ::std::ptr::null(),
                    ::std::ptr::null(),
                );

            #[no_mangle]
            pub extern "C" fn augur_plugin_vtable() -> *const $crate::PluginVTable {
                &__AUGUR_PLUGIN_VTABLE
            }
        };
    };
    ($plugin_ty:ty, control $(,)?) => {
        const _: () = {
            static __AUGUR_CONTROL_VTABLE: $crate::PluginControlVTable =
                $crate::__private::build_control_vtable::<$plugin_ty>();
            static __AUGUR_PLUGIN_VTABLE: $crate::PluginVTable =
                $crate::__private::build_vtable::<$plugin_ty>(
                    &__AUGUR_CONTROL_VTABLE,
                    ::std::ptr::null(),
                );

            #[no_mangle]
            pub extern "C" fn augur_plugin_vtable() -> *const $crate::PluginVTable {
                &__AUGUR_PLUGIN_VTABLE
            }
        };
    };
    ($plugin_ty:ty, source $(,)?) => {
        const _: () = {
            static __AUGUR_SOURCE_VTABLE: $crate::PluginSourceVTable =
                $crate::__private::build_source_vtable::<$plugin_ty>();
            static __AUGUR_PLUGIN_VTABLE: $crate::PluginVTable =
                $crate::__private::build_vtable::<$plugin_ty>(
                    ::std::ptr::null(),
                    &__AUGUR_SOURCE_VTABLE,
                );

            #[no_mangle]
            pub extern "C" fn augur_plugin_vtable() -> *const $crate::PluginVTable {
                &__AUGUR_PLUGIN_VTABLE
            }
        };
    };
    ($plugin_ty:ty, control, source $(,)?) => {
        const _: () = {
            static __AUGUR_CONTROL_VTABLE: $crate::PluginControlVTable =
                $crate::__private::build_control_vtable::<$plugin_ty>();
            static __AUGUR_SOURCE_VTABLE: $crate::PluginSourceVTable =
                $crate::__private::build_source_vtable::<$plugin_ty>();
            static __AUGUR_PLUGIN_VTABLE: $crate::PluginVTable =
                $crate::__private::build_vtable::<$plugin_ty>(
                    &__AUGUR_CONTROL_VTABLE,
                    &__AUGUR_SOURCE_VTABLE,
                );

            #[no_mangle]
            pub extern "C" fn augur_plugin_vtable() -> *const $crate::PluginVTable {
                &__AUGUR_PLUGIN_VTABLE
            }
        };
    };
    ($plugin_ty:ty, source, control $(,)?) => {
        $crate::export_plugin!($plugin_ty, control, source);
    };
}

#[macro_export]
macro_rules! export_control_plugin {
    ($plugin_ty:ty) => {
        $crate::export_plugin!($plugin_ty, control);
    };
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, ffi::c_void};

    use crate::{
        __private::{build_control_vtable, build_source_vtable, build_vtable},
        ActionScopePayload, BatchReadStatus, CameraConfigurationSnapshotV1,
        CameraSourceCapabilitiesV1, CameraSourceDescriptorV1, CameraSourceDeviceV1,
        CameraSourcePlugin, CameraSourceSession, ControlPlugin, EventBatchSink, EventStoreHandle,
        ExecutionContext, ExecutionMode, FfiBatchReadStatus, FfiCdEvent, FfiEventBatchSink,
        FfiExecutionContext, FfiExternalTriggerEvent, FfiPluginControlContext, FfiSlice, FfiString,
        HostContext, HostOutput, MonitoringSelectionV1, PacketReadStatus, Plugin,
        PluginActionRequest, PluginControlContext, PluginFrame, PluginInput, PluginServiceOutcome,
        PluginServiceReply, PluginServiceRequest, SensorMonitoringV1, SourceLoss,
    };

    #[derive(Default)]
    struct GenerationPlugin;

    impl Plugin for GenerationPlugin {
        fn name(&self) -> &'static str {
            "generation-plugin"
        }

        fn reset(&mut self) {}

        fn input_kind(&self) -> PluginInput {
            PluginInput::FrameOnly
        }

        fn process_frame(
            &mut self,
            _frame: &PluginFrame<'_>,
            _output: &mut HostOutput<'_>,
            _context: &mut HostContext<'_>,
            _event_store: &EventStoreHandle<'_>,
        ) {
        }

        fn on_action(
            &mut self,
            request: &PluginActionRequest,
            _execution: &ExecutionContext,
        ) -> Result<(), String> {
            match request.action_id.as_str() {
                "ping" => Ok(()),
                other => Err(format!("unsupported action: {other}")),
            }
        }

        fn host_view_dataset_generation(&self, dataset_id: &str) -> u64 {
            match dataset_id {
                "table.a" => 41,
                "table.b" => 42,
                _ => 0,
            }
        }
    }

    #[derive(Default)]
    struct DummyControlPlugin;

    impl Plugin for DummyControlPlugin {
        fn name(&self) -> &'static str {
            "dummy-control"
        }

        fn reset(&mut self) {}

        fn process_frame(
            &mut self,
            _frame: &PluginFrame<'_>,
            _output: &mut HostOutput<'_>,
            _context: &mut HostContext<'_>,
            _event_store: &EventStoreHandle<'_>,
        ) {
        }
    }

    impl ControlPlugin for DummyControlPlugin {
        fn handle_service_request(
            &mut self,
            request: &PluginServiceRequest,
            _execution: &ExecutionContext,
        ) -> PluginServiceReply {
            PluginServiceReply {
                request_id: request.request_id,
                source_plugin_id: request.source_plugin_id.clone(),
                target_plugin_id: request.target_plugin_id.clone(),
                service: request.service.clone(),
                outcome: PluginServiceOutcome::Accepted {
                    payload: serde_json::json!({"ok": true}),
                },
            }
        }
    }

    #[derive(Default)]
    struct ServiceCallProbe {
        calls: usize,
    }

    impl Plugin for ServiceCallProbe {
        fn name(&self) -> &'static str {
            "service-call-probe"
        }

        fn reset(&mut self) {}

        fn process_frame(
            &mut self,
            _frame: &PluginFrame<'_>,
            _output: &mut HostOutput<'_>,
            _context: &mut HostContext<'_>,
            _event_store: &EventStoreHandle<'_>,
        ) {
        }
    }

    impl ControlPlugin for ServiceCallProbe {
        fn handle_service_request(
            &mut self,
            request: &PluginServiceRequest,
            _execution: &ExecutionContext,
        ) -> PluginServiceReply {
            self.calls += 1;
            PluginServiceReply {
                request_id: request.request_id,
                source_plugin_id: request.source_plugin_id.clone(),
                target_plugin_id: request.target_plugin_id.clone(),
                service: request.service.clone(),
                outcome: PluginServiceOutcome::Accepted {
                    payload: serde_json::Value::Null,
                },
            }
        }
    }

    #[derive(Default)]
    struct DummyCombinedPlugin;

    impl Plugin for DummyCombinedPlugin {
        fn name(&self) -> &'static str {
            "dummy-combined"
        }

        fn reset(&mut self) {}

        fn process_frame(
            &mut self,
            _frame: &PluginFrame<'_>,
            _output: &mut HostOutput<'_>,
            _context: &mut HostContext<'_>,
            _event_store: &EventStoreHandle<'_>,
        ) {
        }
    }

    impl ControlPlugin for DummyCombinedPlugin {
        fn handle_service_request_binary(
            &mut self,
            request: &PluginServiceRequest,
            binary_payload: &[u8],
            _execution: &ExecutionContext,
        ) -> PluginServiceReply {
            PluginServiceReply {
                request_id: request.request_id,
                source_plugin_id: request.source_plugin_id.clone(),
                target_plugin_id: request.target_plugin_id.clone(),
                service: request.service.clone(),
                outcome: PluginServiceOutcome::Accepted {
                    payload: serde_json::json!({"binary": binary_payload}),
                },
            }
        }
    }

    impl CameraSourcePlugin for DummyCombinedPlugin {
        fn source_descriptor(&self) -> CameraSourceDescriptorV1 {
            CameraSourceDescriptorV1 {
                driver_id: "dummy".into(),
                display_name: "Dummy Camera".into(),
                is_virtual: true,
            }
        }

        fn source_capabilities(&self) -> CameraSourceCapabilitiesV1 {
            CameraSourceCapabilitiesV1 {
                default_pixel_pitch_nm: Some(4_860.0),
                ..CameraSourceCapabilitiesV1::generic_unknown(320, 240)
            }
        }

        fn list_devices(&self) -> Vec<CameraSourceDeviceV1> {
            vec![CameraSourceDeviceV1 {
                device_id: "device-1".into(),
                display_name: Some("Dummy Device 1".into()),
                info: crate::CameraSourceDeviceInfoV1 {
                    vendor: "Augur".into(),
                    model: "Dummy".into(),
                    serial: Some("D-1".into()),
                    ..Default::default()
                },
                capabilities: Some(self.source_capabilities()),
            }]
        }

        fn open_source(&mut self, device_id: &str) -> Result<Box<dyn CameraSourceSession>, String> {
            match device_id {
                "device-1" => Ok(Box::<DummySourceSession>::default()),
                "start-panic" | "stop-panic" | "configure-panic" => {
                    let panic_operation = match device_id {
                        "start-panic" => "start-panic",
                        "stop-panic" => "stop-panic",
                        "configure-panic" => "configure-panic",
                        _ => unreachable!(),
                    };
                    Ok(Box::new(DummySourceSession {
                        panic_operation: Some(panic_operation),
                        ..Default::default()
                    }))
                }
                "open-error" => Err("device unavailable".into()),
                "open-panic" => panic!("open panic"),
                _ => Err(format!("unknown device: {device_id}")),
            }
        }
    }

    #[derive(Default)]
    struct DummySourceSession {
        batch_index: u8,
        started: bool,
        configured: bool,
        panic_operation: Option<&'static str>,
    }

    impl CameraSourceSession for DummySourceSession {
        fn start(&mut self) -> Result<(), String> {
            if self.panic_operation == Some("start-panic") {
                panic!("start panic");
            }
            self.started = true;
            Ok(())
        }

        fn stop(&mut self) -> Result<(), String> {
            if self.panic_operation == Some("stop-panic") {
                panic!("stop panic");
            }
            assert!(self.started);
            Ok(())
        }

        fn configure(&mut self, config: &CameraConfigurationSnapshotV1) -> Result<(), String> {
            if self.panic_operation == Some("configure-panic") {
                panic!("configure panic");
            }
            assert_eq!(config.schema_version, 1);
            assert_eq!(config.roi.width, 640);
            self.configured = true;
            Ok(())
        }

        fn read_batch(
            &mut self,
            timeout_ms: u32,
            sink: &mut EventBatchSink<'_>,
        ) -> Result<BatchReadStatus, String> {
            assert_eq!(timeout_ms, 25);
            assert!(self.started && self.configured);
            let index = self.batch_index;
            self.batch_index += 1;
            match index {
                0 => {
                    sink.emit(
                        &[FfiCdEvent::new(3, 4, 100, 1)],
                        &[FfiExternalTriggerEvent::new(101, 2, true)],
                    );
                    Ok(BatchReadStatus::Ready)
                }
                1 => Ok(BatchReadStatus::Timeout),
                2 => Ok(BatchReadStatus::Eof),
                3 => Err("read failed".into()),
                _ => panic!("read panic"),
            }
        }

        fn read_monitoring(
            &mut self,
            selection: MonitoringSelectionV1,
        ) -> Result<SensorMonitoringV1, String> {
            assert!(!self.started || self.configured);
            if selection.biases {
                panic!("monitoring panic");
            }
            Ok(SensorMonitoringV1 {
                temperature_c: selection.temperature.then_some(41.5),
                age_s: 0.25,
                ..Default::default()
            })
        }
    }

    crate::export_plugin!(DummyCombinedPlugin, control, source);

    fn camera_configuration() -> CameraConfigurationSnapshotV1 {
        CameraConfigurationSnapshotV1 {
            schema_version: 1,
            driver_id: Some("dummy".into()),
            biases: Default::default(),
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
                nm_per_pixel: 4_860.0,
                pixel_scale_calibrated: true,
                sensor_width: 640,
                sensor_height: 480,
                acq_time_ms: 50,
                event_store_budget_mib: 100,
                preview_interval_ms: 33,
                point_cloud_interval_ms: 67,
                disk_writer_buffer_mib: 4,
                record_sensor_telemetry: true,
            },
        }
    }

    unsafe fn output_bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
        if ptr.is_null() || len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(ptr, len) }
        }
    }

    unsafe fn output_string(ptr: *const u8, len: usize) -> String {
        std::str::from_utf8(unsafe { output_bytes(ptr, len) })
            .expect("error output must be UTF-8")
            .to_owned()
    }

    #[derive(Default)]
    struct CapturedBatch {
        cd_events: Vec<FfiCdEvent>,
        trigger_events: Vec<FfiExternalTriggerEvent>,
    }

    unsafe extern "C" fn capture_batch(
        ctx: *mut c_void,
        cd_events: FfiSlice<FfiCdEvent>,
        trigger_events: FfiSlice<FfiExternalTriggerEvent>,
    ) {
        let captured = unsafe { &mut *ctx.cast::<CapturedBatch>() };
        captured.cd_events = unsafe { cd_events.as_slice() }.to_vec();
        captured.trigger_events = unsafe { trigger_events.as_slice() }.to_vec();
    }

    #[derive(Default)]
    struct CapturedService {
        request_json: Vec<u8>,
        binary_payload: Vec<u8>,
    }

    unsafe extern "C" fn capture_binary_service(
        ctx: *mut c_void,
        request_json: FfiSlice<u8>,
        binary_payload: FfiSlice<u8>,
    ) {
        let captured = unsafe { &mut *ctx.cast::<RefCell<CapturedService>>() };
        let mut captured = captured.borrow_mut();
        captured.request_json = unsafe { request_json.as_slice() }.to_vec();
        captured.binary_payload = unsafe { binary_payload.as_slice() }.to_vec();
    }

    unsafe extern "C" fn ignore_control_emit(_ctx: *mut c_void, _json: FfiSlice<u8>) {}

    #[test]
    fn host_view_dataset_generation_defaults_and_overrides_are_preserved() {
        let plugin = GenerationPlugin;
        assert_eq!(plugin.host_view_dataset_generation("table.a"), 41);
        assert_eq!(plugin.host_view_dataset_generation("table.b"), 42);
        assert_eq!(plugin.host_view_dataset_generation("missing"), 0);
    }

    #[test]
    fn non_control_plugin_exports_null_control_vtable_and_dispatches_on_action() {
        let vt = build_vtable::<GenerationPlugin>(std::ptr::null(), std::ptr::null());
        assert!(vt.control_vtable.is_null());
        assert!(vt.source_vtable.is_null());

        let instance = unsafe { (vt.create)() };
        assert!(!instance.is_null());

        let ok_req = serde_json::to_vec(&PluginActionRequest {
            request_id: 1,
            action_id: "ping".into(),
            scope: ActionScopePayload::Plugin,
            params: serde_json::Value::Null,
        })
        .unwrap();
        let mut err_ptr: *const u8 = std::ptr::null();
        let mut err_len = 0usize;
        let ok = unsafe {
            (vt.on_action)(
                instance,
                FfiSlice::from_slice(&ok_req),
                FfiExecutionContext::fail_closed(),
                &mut err_ptr,
                &mut err_len,
            )
        };
        assert!(ok);
        assert_eq!(err_len, 0);

        let bad_req = serde_json::to_vec(&PluginActionRequest {
            request_id: 2,
            action_id: "nope".into(),
            scope: ActionScopePayload::Plugin,
            params: serde_json::Value::Null,
        })
        .unwrap();
        let bad = unsafe {
            (vt.on_action)(
                instance,
                FfiSlice::from_slice(&bad_req),
                FfiExecutionContext {
                    mode: ExecutionMode::LiveCapture,
                    effects_allowed: 1,
                    _reserved: [0; 7],
                    session_id: FfiString::empty(),
                },
                &mut err_ptr,
                &mut err_len,
            )
        };
        assert!(!bad);
        assert!(err_len > 0);
        let msg = unsafe {
            std::str::from_utf8(std::slice::from_raw_parts(err_ptr, err_len)).expect("utf8 error")
        };
        assert!(msg.contains("unsupported action: nope"));

        unsafe { (vt.destroy)(instance) };
    }

    #[test]
    fn control_plugin_exports_control_vtable_and_handles_service_request() {
        let control_vt = build_control_vtable::<DummyControlPlugin>();
        let vt = build_vtable::<DummyControlPlugin>(&control_vt, std::ptr::null());
        assert!(!vt.control_vtable.is_null());

        let instance: *mut c_void = unsafe { (vt.create)() };
        assert!(!instance.is_null());

        let req_bytes = serde_json::to_vec(&PluginServiceRequest {
            request_id: 9,
            source_plugin_id: "caller".into(),
            target_plugin_id: "dummy".into(),
            service: "ping".into(),
            payload: serde_json::Value::Null,
        })
        .unwrap();
        let mut out_ptr: *const u8 = std::ptr::null();
        let mut out_len = 0usize;
        unsafe {
            let cvt = &*vt.control_vtable;
            (cvt.handle_service_request)(
                instance,
                FfiSlice::from_slice(&req_bytes),
                FfiSlice::empty(),
                FfiExecutionContext::fail_closed(),
                &mut out_ptr,
                &mut out_len,
            );
        }
        assert!(out_len > 0);
        let reply: PluginServiceReply = unsafe {
            serde_json::from_slice(std::slice::from_raw_parts(out_ptr, out_len))
                .expect("reply json")
        };
        assert_eq!(reply.request_id, 9);
        assert!(matches!(
            reply.outcome,
            PluginServiceOutcome::Accepted { .. }
        ));

        unsafe { (vt.destroy)(instance) };
    }

    #[test]
    fn service_request_rejects_invalid_execution_utf8_without_invoking_plugin() {
        let control_vt = build_control_vtable::<ServiceCallProbe>();
        let vt = build_vtable::<ServiceCallProbe>(&control_vt, std::ptr::null());
        let instance = unsafe { (vt.create)() };
        assert!(!instance.is_null());
        let request = serde_json::to_vec(&PluginServiceRequest {
            request_id: 10,
            source_plugin_id: "caller".into(),
            target_plugin_id: "service-call-probe".into(),
            service: "effects".into(),
            payload: serde_json::Value::Null,
        })
        .unwrap();
        let invalid_utf8 = [0xf0, 0x28, 0x8c, 0x28];
        let stale_output = [1_u8];
        let mut out_ptr = stale_output.as_ptr();
        let mut out_len = stale_output.len();

        unsafe {
            (control_vt.handle_service_request)(
                instance,
                FfiSlice::from_slice(&request),
                FfiSlice::empty(),
                FfiExecutionContext {
                    mode: ExecutionMode::LiveCapture,
                    effects_allowed: 1,
                    _reserved: [0; 7],
                    session_id: FfiString {
                        ptr: invalid_utf8.as_ptr(),
                        len: invalid_utf8.len(),
                    },
                },
                &mut out_ptr,
                &mut out_len,
            );
        }

        assert!(out_ptr.is_null());
        assert_eq!(out_len, 0);
        let exported =
            unsafe { &*instance.cast::<crate::__private::ExportedPlugin<ServiceCallProbe>>() };
        assert_eq!(exported.plugin.calls, 0);
        unsafe { (vt.destroy)(instance) };
    }

    struct PacketSession(u8);

    impl CameraSourceSession for PacketSession {
        fn read_packet(
            &mut self,
            _timeout_ms: u32,
            buffer: &mut [u8],
        ) -> Result<PacketReadStatus, String> {
            self.0 += 1;
            match self.0 {
                1 => {
                    buffer[..2].copy_from_slice(&[7, 8]);
                    Ok(PacketReadStatus::Ready(2))
                }
                2 => Ok(PacketReadStatus::Timeout),
                3 => Ok(PacketReadStatus::Ready(buffer.len() + 1)),
                4 => Err("cable pulled".into()),
                5 => Ok(PacketReadStatus::Eof),
                _ => panic!("packet panic"),
            }
        }

        fn loss(&mut self) -> Option<SourceLoss> {
            Some(SourceLoss { dropped_packets: 9 })
        }
    }

    #[test]
    fn source_vtable_reads_packets_into_the_host_buffer_and_reports_loss() {
        let source_vt = build_source_vtable::<DummyCombinedPlugin>();
        let open = |session: Box<dyn CameraSourceSession>| -> *mut c_void {
            Box::into_raw(Box::new(crate::__private::ExportedSourceSession::new(
                session,
            )))
            .cast()
        };
        let read = |session: *mut c_void, buffer: &mut [u8]| {
            let mut written = usize::MAX;
            let (mut err_ptr, mut err_len) = (std::ptr::null(), 0);
            let status = unsafe {
                (source_vt.read_packet)(
                    session,
                    25,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut written,
                    &mut err_ptr,
                    &mut err_len,
                )
            };
            let error = if err_len == 0 {
                String::new()
            } else {
                String::from_utf8(unsafe { std::slice::from_raw_parts(err_ptr, err_len) }.to_vec())
                    .unwrap()
            };
            (status, written, error)
        };

        let session = open(Box::new(PacketSession(0)));
        let mut buffer = [0_u8; 4];
        assert_eq!(
            read(session, &mut buffer),
            (FfiBatchReadStatus::Ready, 2, String::new())
        );
        assert_eq!(buffer, [7, 8, 0, 0]);
        assert_eq!(read(session, &mut buffer).0, FfiBatchReadStatus::Timeout);
        let (status, written, error) = read(session, &mut buffer);
        assert_eq!((status, written), (FfiBatchReadStatus::Error, 0));
        assert!(error.contains("5 bytes for a 4-byte buffer"), "{error}");
        assert_eq!(
            read(session, &mut buffer),
            (FfiBatchReadStatus::Error, 0, "cable pulled".into())
        );
        assert_eq!(read(session, &mut buffer).0, FfiBatchReadStatus::Eof);
        let (status, _, error) = read(session, &mut buffer);
        assert_eq!(status, FfiBatchReadStatus::Error);
        assert!(error.contains("panicked"), "{error}");
        let mut loss = SourceLoss::default();
        assert!(unsafe { (source_vt.read_loss)(session, &mut loss) });
        assert_eq!(loss.dropped_packets, 9);
        unsafe { (source_vt.destroy_session)(session) };

        // A session that delivers decoded events has neither.
        let session = open(Box::<DummySourceSession>::default());
        let (status, _, error) = read(session, &mut buffer);
        assert_eq!(status, FfiBatchReadStatus::Error);
        assert!(error.contains("does not deliver raw packets"), "{error}");
        assert!(!unsafe { (source_vt.read_loss)(session, &mut loss) });
        unsafe { (source_vt.destroy_session)(session) };
    }

    #[test]
    fn combined_source_vtable_covers_the_full_session_lifecycle() {
        let source_vt = build_source_vtable::<DummyCombinedPlugin>();
        let control_vt = build_control_vtable::<DummyCombinedPlugin>();
        let vt = build_vtable::<DummyCombinedPlugin>(&control_vt, &source_vt);
        assert!(!vt.source_vtable.is_null());
        assert_eq!(source_vt.vtable_size, std::mem::size_of_val(&source_vt));

        let instance = unsafe { (vt.create)() };
        assert!(!instance.is_null());
        let mut out_ptr: *const u8 = std::ptr::null();
        let mut out_len = 0usize;

        unsafe { (source_vt.descriptor)(instance, &mut out_ptr, &mut out_len) };
        let descriptor: CameraSourceDescriptorV1 =
            serde_json::from_slice(unsafe { output_bytes(out_ptr, out_len) }).unwrap();
        assert_eq!(descriptor.driver_id, "dummy");
        assert!(descriptor.is_virtual);

        unsafe { (source_vt.capabilities)(instance, &mut out_ptr, &mut out_len) };
        let capabilities: CameraSourceCapabilitiesV1 =
            serde_json::from_slice(unsafe { output_bytes(out_ptr, out_len) }).unwrap();
        assert_eq!((capabilities.width, capabilities.height), (320, 240));
        assert_eq!(capabilities.default_pixel_pitch_nm, Some(4_860.0));

        unsafe { (source_vt.list_devices)(instance, &mut out_ptr, &mut out_len) };
        let devices: Vec<CameraSourceDeviceV1> =
            serde_json::from_slice(unsafe { output_bytes(out_ptr, out_len) }).unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_id, "device-1");
        assert_eq!(devices[0].info.serial.as_deref(), Some("D-1"));

        let session = unsafe {
            (source_vt.open_session)(
                instance,
                FfiString::from("device-1"),
                &mut out_ptr,
                &mut out_len,
            )
        };
        assert!(!session.is_null());
        assert_eq!(out_len, 0);

        assert!(unsafe { (source_vt.start_session)(session, &mut out_ptr, &mut out_len) });
        assert_eq!(out_len, 0);

        let config_json = serde_json::to_vec(&camera_configuration()).unwrap();
        assert!(unsafe {
            (source_vt.configure_session)(
                session,
                FfiSlice::from_slice(&config_json),
                &mut out_ptr,
                &mut out_len,
            )
        });
        assert_eq!(out_len, 0);

        assert!(!unsafe {
            (source_vt.configure_session)(
                session,
                FfiSlice::from_slice(b"not json"),
                &mut out_ptr,
                &mut out_len,
            )
        });
        assert!(unsafe { output_string(out_ptr, out_len) }.contains("invalid"));

        let mut captured = CapturedBatch::default();
        let mut sink = FfiEventBatchSink {
            ctx: (&mut captured as *mut CapturedBatch).cast(),
            emit_events: capture_batch,
        };
        let status =
            unsafe { (source_vt.read_batch)(session, 25, &mut sink, &mut out_ptr, &mut out_len) };
        assert_eq!(status, FfiBatchReadStatus::Ready);
        assert_eq!(out_len, 0);
        assert_eq!(captured.cd_events, [FfiCdEvent::new(3, 4, 100, 1)]);
        assert_eq!(
            captured.trigger_events,
            [FfiExternalTriggerEvent::new(101, 2, true)]
        );

        let status =
            unsafe { (source_vt.read_batch)(session, 25, &mut sink, &mut out_ptr, &mut out_len) };
        assert_eq!(status, FfiBatchReadStatus::Timeout);
        let status =
            unsafe { (source_vt.read_batch)(session, 25, &mut sink, &mut out_ptr, &mut out_len) };
        assert_eq!(status, FfiBatchReadStatus::Eof);

        let selection = serde_json::to_vec(&MonitoringSelectionV1 {
            temperature: true,
            ..Default::default()
        })
        .unwrap();
        assert!(unsafe {
            (source_vt.read_monitoring)(
                session,
                FfiSlice::from_slice(&selection),
                &mut out_ptr,
                &mut out_len,
            )
        });
        let monitoring: SensorMonitoringV1 =
            serde_json::from_slice(unsafe { output_bytes(out_ptr, out_len) }).unwrap();
        assert_eq!(monitoring.temperature_c, Some(41.5));
        assert_eq!(monitoring.age_s, 0.25);

        assert!(unsafe { (source_vt.stop_session)(session, &mut out_ptr, &mut out_len) });
        assert_eq!(out_len, 0);
        unsafe {
            (source_vt.destroy_session)(session);
            (vt.destroy)(instance);
        }
    }

    #[test]
    fn source_ffi_fails_closed_on_errors_invalid_utf8_and_panics() {
        let source_vt = build_source_vtable::<DummyCombinedPlugin>();
        let vt = build_vtable::<DummyCombinedPlugin>(std::ptr::null(), &source_vt);
        let instance = unsafe { (vt.create)() };
        let mut out_ptr: *const u8 = std::ptr::null();
        let mut out_len = 0usize;

        let session = unsafe {
            (source_vt.open_session)(
                instance,
                FfiString::from("open-error"),
                &mut out_ptr,
                &mut out_len,
            )
        };
        assert!(session.is_null());
        assert_eq!(
            unsafe { output_string(out_ptr, out_len) },
            "device unavailable"
        );

        let session = unsafe {
            (source_vt.open_session)(
                instance,
                FfiString::from("open-panic"),
                &mut out_ptr,
                &mut out_len,
            )
        };
        assert!(session.is_null());
        assert!(unsafe { output_string(out_ptr, out_len) }.contains("panicked"));

        let invalid_utf8 = [0xff];
        let session = unsafe {
            (source_vt.open_session)(
                instance,
                FfiString {
                    ptr: invalid_utf8.as_ptr(),
                    len: invalid_utf8.len(),
                },
                &mut out_ptr,
                &mut out_len,
            )
        };
        assert!(session.is_null());
        assert!(unsafe { output_string(out_ptr, out_len) }.contains("UTF-8"));

        let session = unsafe {
            (source_vt.open_session)(
                instance,
                FfiString::from("device-1"),
                &mut out_ptr,
                &mut out_len,
            )
        };
        assert!(!session.is_null());
        assert!(unsafe { (source_vt.start_session)(session, &mut out_ptr, &mut out_len) });
        let config_json = serde_json::to_vec(&camera_configuration()).unwrap();
        assert!(unsafe {
            (source_vt.configure_session)(
                session,
                FfiSlice::from_slice(&config_json),
                &mut out_ptr,
                &mut out_len,
            )
        });

        let mut captured = CapturedBatch::default();
        let mut sink = FfiEventBatchSink {
            ctx: (&mut captured as *mut CapturedBatch).cast(),
            emit_events: capture_batch,
        };
        assert_eq!(
            unsafe { (source_vt.read_batch)(session, 25, &mut sink, &mut out_ptr, &mut out_len) },
            FfiBatchReadStatus::Ready
        );
        assert_eq!(
            unsafe { (source_vt.read_batch)(session, 25, &mut sink, &mut out_ptr, &mut out_len) },
            FfiBatchReadStatus::Timeout
        );
        assert_eq!(
            unsafe { (source_vt.read_batch)(session, 25, &mut sink, &mut out_ptr, &mut out_len) },
            FfiBatchReadStatus::Eof
        );
        assert_eq!(
            unsafe { (source_vt.read_batch)(session, 25, &mut sink, &mut out_ptr, &mut out_len) },
            FfiBatchReadStatus::Error
        );
        assert_eq!(unsafe { output_string(out_ptr, out_len) }, "read failed");
        assert_eq!(
            unsafe { (source_vt.read_batch)(session, 25, &mut sink, &mut out_ptr, &mut out_len) },
            FfiBatchReadStatus::Error
        );
        assert!(unsafe { output_string(out_ptr, out_len) }.contains("read_batch panicked"));

        let panicking_selection = serde_json::to_vec(&MonitoringSelectionV1 {
            biases: true,
            ..Default::default()
        })
        .unwrap();
        assert!(!unsafe {
            (source_vt.read_monitoring)(
                session,
                FfiSlice::from_slice(&panicking_selection),
                &mut out_ptr,
                &mut out_len,
            )
        });
        assert!(unsafe { output_string(out_ptr, out_len) }.contains("read_monitoring panicked"));

        assert!(!unsafe {
            (source_vt.read_monitoring)(
                session,
                FfiSlice::from_slice(b"invalid"),
                &mut out_ptr,
                &mut out_len,
            )
        });
        assert!(unsafe { output_string(out_ptr, out_len) }.contains("invalid"));

        assert!(unsafe { (source_vt.stop_session)(session, &mut out_ptr, &mut out_len) });
        unsafe {
            (source_vt.destroy_session)(session);
            (vt.destroy)(instance);
        }
    }

    #[test]
    fn source_ffi_contains_start_stop_and_configure_panics() {
        let source_vt = build_source_vtable::<DummyCombinedPlugin>();
        let vt = build_vtable::<DummyCombinedPlugin>(std::ptr::null(), &source_vt);
        let instance = unsafe { (vt.create)() };
        let mut out_ptr: *const u8 = std::ptr::null();
        let mut out_len = 0usize;

        for (device_id, start, expected) in [
            ("start-panic", true, "start_session panicked"),
            ("stop-panic", false, "stop_session panicked"),
        ] {
            let session = unsafe {
                (source_vt.open_session)(
                    instance,
                    FfiString::from(device_id),
                    &mut out_ptr,
                    &mut out_len,
                )
            };
            assert!(!session.is_null());
            let ok = unsafe {
                if start {
                    (source_vt.start_session)(session, &mut out_ptr, &mut out_len)
                } else {
                    (source_vt.stop_session)(session, &mut out_ptr, &mut out_len)
                }
            };
            assert!(!ok);
            assert!(unsafe { output_string(out_ptr, out_len) }.contains(expected));
            unsafe { (source_vt.destroy_session)(session) };
        }

        let session = unsafe {
            (source_vt.open_session)(
                instance,
                FfiString::from("configure-panic"),
                &mut out_ptr,
                &mut out_len,
            )
        };
        assert!(!session.is_null());
        let config_json = serde_json::to_vec(&camera_configuration()).unwrap();
        assert!(!unsafe {
            (source_vt.configure_session)(
                session,
                FfiSlice::from_slice(&config_json),
                &mut out_ptr,
                &mut out_len,
            )
        });
        assert!(unsafe { output_string(out_ptr, out_len) }.contains("configure_session panicked"));
        unsafe {
            (source_vt.destroy_session)(session);
            (vt.destroy)(instance);
        }
    }

    #[test]
    fn binary_service_requests_round_trip_through_context_and_control_vtable() {
        let captured = RefCell::new(CapturedService::default());
        let mut raw = FfiPluginControlContext {
            ctx: (&captured as *const RefCell<CapturedService>)
                .cast_mut()
                .cast(),
            inbox_json: FfiSlice::empty(),
            execution: FfiExecutionContext::fail_closed(),
            emit_service_request: ignore_control_emit,
            emit_service_request_binary: capture_binary_service,
            emit_host_command: ignore_control_emit,
        };
        let request = PluginServiceRequest {
            request_id: 77,
            source_plugin_id: "caller".into(),
            target_plugin_id: "dummy-combined".into(),
            service: "binary.v1".into(),
            payload: serde_json::json!({"mode": "raw"}),
        };
        let binary = [0, 1, 127, 128, 255];
        PluginControlContext::new(&mut raw)
            .request_service_with_binary(&request, &binary)
            .unwrap();

        let (request_json, binary_payload) = {
            let captured = captured.borrow();
            assert_eq!(captured.binary_payload, binary);
            assert_eq!(
                serde_json::from_slice::<PluginServiceRequest>(&captured.request_json).unwrap(),
                request
            );
            (
                captured.request_json.clone(),
                captured.binary_payload.clone(),
            )
        };

        let control_vt = build_control_vtable::<DummyCombinedPlugin>();
        let vt = build_vtable::<DummyCombinedPlugin>(&control_vt, std::ptr::null());
        let instance = unsafe { (vt.create)() };
        let mut out_ptr: *const u8 = std::ptr::null();
        let mut out_len = 0usize;
        unsafe {
            (control_vt.handle_service_request)(
                instance,
                FfiSlice::from_slice(&request_json),
                FfiSlice::from_slice(&binary_payload),
                FfiExecutionContext::fail_closed(),
                &mut out_ptr,
                &mut out_len,
            );
        }
        let reply: PluginServiceReply =
            serde_json::from_slice(unsafe { output_bytes(out_ptr, out_len) }).unwrap();
        assert_eq!(reply.request_id, 77);
        assert!(matches!(
            reply.outcome,
            PluginServiceOutcome::Accepted { payload }
                if payload["binary"] == serde_json::json!([0, 1, 127, 128, 255])
        ));
        unsafe { (vt.destroy)(instance) };
    }
}
