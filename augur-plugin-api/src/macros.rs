#[macro_export]
macro_rules! export_plugin {
    ($plugin_ty:ty) => {
        const _: () = {
            static __AUGUR_PLUGIN_VTABLE: $crate::PluginVTable =
                $crate::__private::build_vtable::<$plugin_ty>(::std::ptr::null());

            #[no_mangle]
            pub extern "C" fn augur_plugin_vtable() -> *const $crate::PluginVTable {
                &__AUGUR_PLUGIN_VTABLE
            }
        };
    };
}

#[macro_export]
macro_rules! export_control_plugin {
    ($plugin_ty:ty) => {
        const _: () = {
            static __AUGUR_CONTROL_VTABLE: $crate::PluginControlVTable =
                $crate::__private::build_control_vtable::<$plugin_ty>();
            static __AUGUR_PLUGIN_VTABLE: $crate::PluginVTable =
                $crate::__private::build_vtable::<$plugin_ty>(&__AUGUR_CONTROL_VTABLE);

            #[no_mangle]
            pub extern "C" fn augur_plugin_vtable() -> *const $crate::PluginVTable {
                &__AUGUR_PLUGIN_VTABLE
            }
        };
    };
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;

    use crate::{
        __private::{build_control_vtable, build_vtable},
        ActionScopePayload, ControlPlugin, EventStoreHandle, ExecutionContext, ExecutionMode,
        FfiExecutionContext, FfiSlice, FfiString, HostContext, HostOutput, Plugin,
        PluginActionRequest, PluginFrame, PluginInput, PluginServiceOutcome, PluginServiceReply,
        PluginServiceRequest,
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

    crate::export_plugin!(GenerationPlugin);

    #[test]
    fn host_view_dataset_generation_defaults_and_overrides_are_preserved() {
        let plugin = GenerationPlugin;
        assert_eq!(plugin.host_view_dataset_generation("table.a"), 41);
        assert_eq!(plugin.host_view_dataset_generation("table.b"), 42);
        assert_eq!(plugin.host_view_dataset_generation("missing"), 0);
    }

    #[test]
    fn non_control_plugin_exports_null_control_vtable_and_dispatches_on_action() {
        let vt = build_vtable::<GenerationPlugin>(std::ptr::null());
        assert!(vt.control_vtable.is_null());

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
        let vt = build_vtable::<DummyControlPlugin>(&control_vt);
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
}
