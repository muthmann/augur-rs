use std::{sync::mpsc, time::Instant};

use egui_wgpu::wgpu;

use crate::{
    preview::{PreparedPreviewFrame, PreviewDisplaySettings, PreviewMode, TIME_SURFACE_BINS},
    preview_perf::PreviewPerfStats,
    viewer_widget::PreviewHistogramRequest,
};

use super::{
    uniforms::{
        count_preview_uniforms, create_source_texture, create_storage_buffer, pack_count_event,
        pack_time_surface_event, preview_uniforms, time_surface_accumulate_uniforms,
        time_surface_histogram_uniforms, time_surface_render_uniforms, write_texture,
        CountAccumulationKey, HistogramTag, IntensityR16, PackedPreviewPayload,
        TimeSurfaceAccumulationKey,
    },
    wgpu_renderer::WgpuPreviewRenderer,
    PreviewDisplayTexture, TIME_SURFACE_AUTO_CONTRAST_TARGET_SAMPLES,
};

impl WgpuPreviewRenderer {
    pub(super) fn render_time_surface_accumulated(
        &mut self,
        frame: &augur_core::pipeline::PreviewFrame,
        settings: PreviewDisplaySettings,
        time_surface_tau_us: u64,
        perf: &mut PreviewPerfStats,
    ) -> Result<PreviewDisplayTexture, String> {
        self.ensure_time_surface_accumulation(frame)?;

        let size = [frame.width as usize, frame.height as usize];
        self.ensure_textures(size)?;
        self.ensure_time_surface_render_bind_group()?;
        self.queue().write_buffer(
            &self.time_surface_render_uniform_buffer,
            0,
            bytemuck::bytes_of(&time_surface_render_uniforms(
                size,
                settings,
                frame.window_end_us,
                time_surface_tau_us,
            )),
        );

        let submit_started = Instant::now();
        let bind_group = self
            .time_surface_render_bind_group
            .as_ref()
            .ok_or_else(|| "missing time-surface render bind group".to_owned())?;
        self.encode_and_submit_render_pass(
            "augur_time_surface_render",
            &self.time_surface_render_pipeline,
            bind_group,
        )?;
        perf.record_upload_submit(submit_started.elapsed());

        self.display_texture_result(size)
    }

    pub(super) fn compute_time_surface_histogram(
        &mut self,
        frame: &augur_core::pipeline::PreviewFrame,
        time_surface_tau_us: u64,
        histogram_request: PreviewHistogramRequest,
    ) -> Result<Option<Vec<u64>>, String> {
        let tag = HistogramTag {
            session: self.histogram_session,
            width: frame.width,
            height: frame.height,
            start_us: frame.window_start_us,
            end_us: frame.window_end_us,
            tau_us: time_surface_tau_us,
            request: histogram_request,
        };
        self.collect_histograms(tag)?;
        let completed = self
            .histogram_last_completed
            .as_ref()
            .filter(|(previous, _)| previous.accepted_by(tag))
            .map(|(_, histogram)| histogram.clone());
        if self.histogram_last_requested == Some(tag) {
            return Ok(completed);
        }
        let Some(slot_index) = self
            .histogram_readbacks
            .iter()
            .position(|slot| slot.pending.is_none())
        else {
            return Ok(completed);
        };
        self.ensure_time_surface_accumulation(frame)?;
        self.ensure_time_surface_histogram_bind_group()?;

        let size = [frame.width as usize, frame.height as usize];
        let pixel_count = size[0].saturating_mul(size[1]).max(1);
        let sample_stride = match histogram_request {
            PreviewHistogramRequest::AutoContrast => pixel_count
                .div_ceil(TIME_SURFACE_AUTO_CONTRAST_TARGET_SAMPLES)
                .max(1),
            PreviewHistogramRequest::Full | PreviewHistogramRequest::None => 1,
        };

        let sampled_items = pixel_count.div_ceil(sample_stride) as u32;
        let grid = self.dispatch_grid(sampled_items);
        self.queue().write_buffer(
            &self.time_surface_histogram_uniform_buffer,
            0,
            bytemuck::bytes_of(&time_surface_histogram_uniforms(
                size,
                frame.window_end_us,
                time_surface_tau_us,
                sample_stride,
                grid.span,
            )),
        );

        let histogram_bytes = (TIME_SURFACE_BINS * std::mem::size_of::<u32>()) as u64;
        let mut encoder = self
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("augur_time_surface_histogram_encoder"),
            });
        encoder.clear_buffer(&self.time_surface_histogram_buffer, 0, None);
        {
            let mut compute_pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("augur_time_surface_histogram_pass"),
                timestamp_writes: None,
            });
            compute_pass.set_pipeline(&self.time_surface_histogram_pipeline);
            compute_pass.set_bind_group(
                0,
                self.time_surface_histogram_bind_group
                    .as_ref()
                    .ok_or_else(|| "missing time-surface histogram bind group".to_owned())?,
                &[],
            );
            compute_pass.dispatch_workgroups(grid.x, grid.y, 1);
        }
        encoder.copy_buffer_to_buffer(
            &self.time_surface_histogram_buffer,
            0,
            &self.histogram_readbacks[slot_index].buffer,
            0,
            histogram_bytes,
        );
        self.queue().submit(Some(encoder.finish()));

        let (tx, rx) = mpsc::sync_channel(1);
        let repaint = self.histogram_repaint.clone();
        self.histogram_readbacks[slot_index]
            .buffer
            .slice(..histogram_bytes)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
                repaint.request_repaint();
            });
        self.histogram_readbacks[slot_index].pending = Some((tag, rx));
        self.histogram_last_requested = Some(tag);
        let _ = self.histogram_poller.try_send(());
        Ok(completed)
    }

    pub(super) fn collect_histograms(&mut self, current: HistogramTag) -> Result<(), String> {
        for slot in &mut self.histogram_readbacks {
            let Some((tag, receiver)) = slot.pending.as_ref() else {
                continue;
            };
            let result = match receiver.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    slot.pending = None;
                    slot.buffer.unmap();
                    continue;
                }
            };
            let tag = *tag;
            slot.pending = None;
            result.map_err(|err| format!("histogram readback failed: {err}"))?;
            if tag.accepted_by(current)
                && self
                    .histogram_last_completed
                    .as_ref()
                    .is_none_or(|(previous, _)| {
                        previous.end_us <= tag.end_us || !previous.accepted_by(current)
                    })
            {
                let mapped = slot.buffer.slice(..).get_mapped_range();
                let values = bytemuck::cast_slice::<u8, u32>(&mapped);
                let mut histogram: Vec<_> = values.iter().copied().map(u64::from).collect();
                histogram.truncate(
                    histogram
                        .iter()
                        .rposition(|&count| count != 0)
                        .map_or(1, |index| index + 1),
                );
                self.histogram_last_completed = Some((tag, histogram));
            }
            slot.buffer.unmap();
        }
        Ok(())
    }

    pub(super) fn render_count_accumulated(
        &mut self,
        frame: &augur_core::pipeline::PreviewFrame,
        settings: PreviewDisplaySettings,
        mode: PreviewMode,
        perf: &mut PreviewPerfStats,
    ) -> Result<PreviewDisplayTexture, String> {
        self.ensure_count_accumulation(frame, mode)?;

        let size = [frame.width as usize, frame.height as usize];
        self.ensure_textures(size)?;
        self.queue().write_buffer(
            &self.count_uniform_buffer,
            0,
            bytemuck::bytes_of(&count_preview_uniforms(
                mode,
                size,
                settings,
                frame.event_count().unwrap_or(0),
                // No compute pass follows this write — the render pipeline
                // reads the same buffer and never indexes by dispatch.
                0,
            )),
        );
        self.ensure_count_render_bind_group()?;

        let submit_started = Instant::now();
        let bind_group = self
            .count_render_bind_group
            .as_ref()
            .ok_or_else(|| "missing count render bind group".to_owned())?;
        self.encode_and_submit_render_pass(
            "augur_count_preview_render",
            &self.count_render_pipeline,
            bind_group,
        )?;
        perf.record_upload_submit(submit_started.elapsed());

        self.display_texture_result(size)
    }

    pub(super) fn render_packed_payload(
        &mut self,
        payload: PackedPreviewPayload<'_>,
        settings: PreviewDisplaySettings,
        mode: PreviewMode,
        time_surface_tau_us: u64,
        perf: &mut PreviewPerfStats,
    ) -> Result<PreviewDisplayTexture, String> {
        let size = match payload {
            PackedPreviewPayload::Intensity(data) => data.size,
            PackedPreviewPayload::Polarity { size, .. } => size,
        };
        self.ensure_textures(size)?;
        self.ensure_bind_group();

        let submit_started = Instant::now();
        self.upload_payload(payload);
        self.queue().write_buffer(
            &self.uniform_buffer,
            0,
            bytemuck::bytes_of(&preview_uniforms(mode, size, settings, time_surface_tau_us)),
        );

        let bind_group = self
            .bind_group
            .as_ref()
            .ok_or_else(|| "missing preview bind group".to_owned())?;
        self.encode_and_submit_render_pass("augur_preview_render", &self.pipeline, bind_group)?;
        perf.record_upload_submit(submit_started.elapsed());

        self.display_texture_result(size)
    }

    pub(super) fn ensure_count_accumulation(
        &mut self,
        frame: &augur_core::pipeline::PreviewFrame,
        mode: PreviewMode,
    ) -> Result<(), String> {
        let event_count = frame
            .event_count()
            .ok_or_else(|| "count accumulation requires raw preview events".to_owned())?;
        let key = CountAccumulationKey {
            width: frame.width,
            height: frame.height,
            window_start_us: frame.window_start_us,
            window_end_us: frame.window_end_us,
            event_count,
        };
        if self.count_accumulation_key == Some(key) {
            return Ok(());
        }

        let events = frame
            .events_snapshot()
            .ok_or_else(|| "count accumulation requires raw preview events".to_owned())?;
        let size = [frame.width as usize, frame.height as usize];
        self.ensure_count_buffers(size, events.len())?;

        self.count_packed_events.clear();
        self.count_packed_events.reserve(events.len());
        self.count_packed_events
            .extend(events.iter().map(pack_count_event));

        let event_buffer = self
            .count_event_buffer
            .as_ref()
            .ok_or_else(|| "missing count event buffer".to_owned())?;
        self.queue().write_buffer(
            event_buffer,
            0,
            bytemuck::cast_slice(&self.count_packed_events),
        );
        // One invocation per event. A high-contrast source can deliver
        // millions of events in a single preview frame.
        let grid = self.dispatch_grid(events.len() as u32);
        self.queue().write_buffer(
            &self.count_uniform_buffer,
            0,
            bytemuck::bytes_of(&count_preview_uniforms(
                mode,
                size,
                PreviewDisplaySettings::default(),
                events.len(),
                grid.span,
            )),
        );

        let mut encoder = self
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("augur_count_accumulate_encoder"),
            });
        encoder.clear_buffer(
            self.count_total_buffer
                .as_ref()
                .ok_or_else(|| "missing count total buffer".to_owned())?,
            0,
            None,
        );
        encoder.clear_buffer(
            self.count_on_buffer
                .as_ref()
                .ok_or_else(|| "missing count on buffer".to_owned())?,
            0,
            None,
        );
        encoder.clear_buffer(
            self.count_off_buffer
                .as_ref()
                .ok_or_else(|| "missing count off buffer".to_owned())?,
            0,
            None,
        );
        {
            let mut compute_pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("augur_count_accumulate_pass"),
                timestamp_writes: None,
            });
            compute_pass.set_pipeline(&self.count_compute_pipeline);
            compute_pass.set_bind_group(
                0,
                self.count_compute_bind_group
                    .as_ref()
                    .ok_or_else(|| "missing count compute bind group".to_owned())?,
                &[],
            );
            compute_pass.dispatch_workgroups(grid.x, grid.y, 1);
        }
        self.queue().submit(Some(encoder.finish()));
        self.count_accumulation_key = Some(key);
        Ok(())
    }

    pub(super) fn ensure_count_buffers(
        &mut self,
        size: [usize; 2],
        event_capacity: usize,
    ) -> Result<(), String> {
        let pixel_count = size[0].saturating_mul(size[1]).max(1);
        let count_buffer_size = (pixel_count * std::mem::size_of::<u32>()) as u64;
        let needs_count_buffers = self.size != Some(size)
            || self.count_total_buffer.is_none()
            || self.count_on_buffer.is_none()
            || self.count_off_buffer.is_none();
        if needs_count_buffers {
            let usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
            self.count_total_buffer = Some(create_storage_buffer(
                &self.render_state.device,
                count_buffer_size,
                "augur_count_total",
                usage,
            ));
            self.count_on_buffer = Some(create_storage_buffer(
                &self.render_state.device,
                count_buffer_size,
                "augur_count_on",
                usage,
            ));
            self.count_off_buffer = Some(create_storage_buffer(
                &self.render_state.device,
                count_buffer_size,
                "augur_count_off",
                usage,
            ));
            self.count_render_bind_group = None;
            self.count_compute_bind_group = None;
            self.count_accumulation_key = None;
        }

        if event_capacity > self.count_event_capacity || self.count_event_buffer.is_none() {
            let capacity = event_capacity.max(1).next_power_of_two();
            self.count_event_buffer = Some(self.render_state.device.create_buffer(
                &wgpu::BufferDescriptor {
                    label: Some("augur_count_events"),
                    size: (capacity * std::mem::size_of::<u32>()) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ));
            self.count_event_capacity = capacity;
            self.count_compute_bind_group = None;
            self.count_accumulation_key = None;
        }

        self.ensure_count_compute_bind_group()?;
        Ok(())
    }

    pub(super) fn ensure_count_compute_bind_group(&mut self) -> Result<(), String> {
        if self.count_compute_bind_group.is_some() {
            return Ok(());
        }
        self.count_compute_bind_group = Some(
            self.device().create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("augur_count_compute_bind_group"),
                layout: &self.count_compute_bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.count_uniform_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: self
                            .count_event_buffer
                            .as_ref()
                            .ok_or_else(|| "missing count event buffer".to_owned())?
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self
                            .count_total_buffer
                            .as_ref()
                            .ok_or_else(|| "missing count total buffer".to_owned())?
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: self
                            .count_on_buffer
                            .as_ref()
                            .ok_or_else(|| "missing count on buffer".to_owned())?
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: self
                            .count_off_buffer
                            .as_ref()
                            .ok_or_else(|| "missing count off buffer".to_owned())?
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: self.count_histogram_buffer.as_entire_binding(),
                    },
                ],
            }),
        );
        Ok(())
    }

    pub(super) fn ensure_count_render_bind_group(&mut self) -> Result<(), String> {
        if self.count_render_bind_group.is_some() {
            return Ok(());
        }
        self.count_render_bind_group = Some(
            self.device().create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("augur_count_render_bind_group"),
                layout: &self.count_render_bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.count_uniform_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: self
                            .count_total_buffer
                            .as_ref()
                            .ok_or_else(|| "missing count total buffer".to_owned())?
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self
                            .count_on_buffer
                            .as_ref()
                            .ok_or_else(|| "missing count on buffer".to_owned())?
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: self
                            .count_off_buffer
                            .as_ref()
                            .ok_or_else(|| "missing count off buffer".to_owned())?
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&self.lut_view),
                    },
                ],
            }),
        );
        Ok(())
    }

    pub(super) fn ensure_time_surface_accumulation(
        &mut self,
        frame: &augur_core::pipeline::PreviewFrame,
    ) -> Result<(), String> {
        let event_count = frame
            .event_count()
            .ok_or_else(|| "time-surface accumulation requires raw preview events".to_owned())?;
        let size = [frame.width as usize, frame.height as usize];
        self.ensure_time_surface_buffers(size, event_count)?;

        let accumulation_key = TimeSurfaceAccumulationKey {
            width: frame.width,
            height: frame.height,
            frame_end_us: frame.window_end_us,
        };
        let reset_needed = self.time_surface_accumulation_key.is_none_or(|key| {
            key.width != accumulation_key.width
                || key.height != accumulation_key.height
                || accumulation_key.frame_end_us < key.frame_end_us
        });
        if reset_needed {
            let mut encoder =
                self.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("augur_time_surface_reset_encoder"),
                    });
            encoder.clear_buffer(
                self.time_surface_tick_buffer
                    .as_ref()
                    .ok_or_else(|| "missing time-surface tick buffer".to_owned())?,
                0,
                None,
            );
            self.queue().submit(Some(encoder.finish()));
            self.time_surface_accumulation_key = None;
            self.time_surface_hover_cache = None;
        }

        if self.time_surface_accumulation_key == Some(accumulation_key) {
            return Ok(());
        }

        let events = frame
            .events_snapshot()
            .ok_or_else(|| "time-surface accumulation requires raw preview events".to_owned())?;
        self.time_surface_packed_events.clear();
        self.time_surface_packed_events.reserve(events.len() * 2);
        self.time_surface_packed_events
            .extend(events.iter().flat_map(pack_time_surface_event));

        self.queue().write_buffer(
            self.time_surface_event_buffer
                .as_ref()
                .ok_or_else(|| "missing time-surface event buffer".to_owned())?,
            0,
            bytemuck::cast_slice(&self.time_surface_packed_events),
        );
        // The time-surface accumulate is the same shape, and was the same bug.
        let grid = self.dispatch_grid(events.len() as u32);
        self.queue().write_buffer(
            &self.time_surface_accumulate_uniform_buffer,
            0,
            bytemuck::bytes_of(&time_surface_accumulate_uniforms(
                size,
                events.len(),
                grid.span,
            )),
        );

        let mut encoder = self
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("augur_time_surface_accumulate_encoder"),
            });
        {
            let mut compute_pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("augur_time_surface_accumulate_pass"),
                timestamp_writes: None,
            });
            compute_pass.set_pipeline(&self.time_surface_compute_pipeline);
            compute_pass.set_bind_group(
                0,
                self.time_surface_compute_bind_group
                    .as_ref()
                    .ok_or_else(|| "missing time-surface compute bind group".to_owned())?,
                &[],
            );
            compute_pass.dispatch_workgroups(grid.x, grid.y, 1);
        }
        self.queue().submit(Some(encoder.finish()));
        self.time_surface_accumulation_key = Some(accumulation_key);
        self.time_surface_hover_cache = None;
        Ok(())
    }

    pub(super) fn ensure_time_surface_buffers(
        &mut self,
        size: [usize; 2],
        event_capacity: usize,
    ) -> Result<(), String> {
        let pixel_count = size[0].saturating_mul(size[1]).max(1);
        let tick_buffer_size = (pixel_count * std::mem::size_of::<u32>()) as u64;
        if self.size != Some(size) || self.time_surface_tick_buffer.is_none() {
            self.time_surface_tick_buffer = Some(create_storage_buffer(
                &self.render_state.device,
                tick_buffer_size,
                "augur_time_surface_ticks",
                wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
            ));
            self.time_surface_compute_bind_group = None;
            self.time_surface_histogram_bind_group = None;
            self.time_surface_render_bind_group = None;
            self.time_surface_accumulation_key = None;
            self.time_surface_hover_cache = None;
        }

        if event_capacity > self.time_surface_event_capacity
            || self.time_surface_event_buffer.is_none()
        {
            let capacity = event_capacity.max(1).next_power_of_two();
            self.time_surface_event_buffer = Some(self.render_state.device.create_buffer(
                &wgpu::BufferDescriptor {
                    label: Some("augur_time_surface_events"),
                    size: (capacity * 2 * std::mem::size_of::<u32>()) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ));
            self.time_surface_event_capacity = capacity;
            self.time_surface_compute_bind_group = None;
            self.time_surface_accumulation_key = None;
            self.time_surface_hover_cache = None;
        }

        self.ensure_time_surface_compute_bind_group()?;
        self.ensure_time_surface_histogram_bind_group()?;
        self.ensure_time_surface_render_bind_group()?;
        Ok(())
    }

    pub(super) fn ensure_time_surface_compute_bind_group(&mut self) -> Result<(), String> {
        if self.time_surface_compute_bind_group.is_some() {
            return Ok(());
        }
        self.time_surface_compute_bind_group = Some(
            self.device().create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("augur_time_surface_compute_bind_group"),
                layout: &self.time_surface_compute_bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self
                            .time_surface_accumulate_uniform_buffer
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: self
                            .time_surface_event_buffer
                            .as_ref()
                            .ok_or_else(|| "missing time-surface event buffer".to_owned())?
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self
                            .time_surface_tick_buffer
                            .as_ref()
                            .ok_or_else(|| "missing time-surface tick buffer".to_owned())?
                            .as_entire_binding(),
                    },
                ],
            }),
        );
        Ok(())
    }

    pub(super) fn ensure_time_surface_histogram_bind_group(&mut self) -> Result<(), String> {
        if self.time_surface_histogram_bind_group.is_some() {
            return Ok(());
        }
        self.time_surface_histogram_bind_group = Some(
            self.device().create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("augur_time_surface_histogram_bind_group"),
                layout: &self.time_surface_histogram_bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self
                            .time_surface_histogram_uniform_buffer
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: self
                            .time_surface_tick_buffer
                            .as_ref()
                            .ok_or_else(|| "missing time-surface tick buffer".to_owned())?
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.time_surface_histogram_buffer.as_entire_binding(),
                    },
                ],
            }),
        );
        Ok(())
    }

    pub(super) fn ensure_time_surface_render_bind_group(&mut self) -> Result<(), String> {
        if self.time_surface_render_bind_group.is_some() {
            return Ok(());
        }
        self.time_surface_render_bind_group = Some(
            self.device().create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("augur_time_surface_render_bind_group"),
                layout: &self.time_surface_render_bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.time_surface_render_uniform_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: self
                            .time_surface_tick_buffer
                            .as_ref()
                            .ok_or_else(|| "missing time-surface tick buffer".to_owned())?
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&self.lut_view),
                    },
                ],
            }),
        );
        Ok(())
    }

    pub(super) fn pack_payload<'frame>(
        &mut self,
        prepared: PreparedPreviewFrame<'frame>,
    ) -> PackedPreviewPayload<'frame> {
        match prepared {
            PreparedPreviewFrame::IntensityR16 { size, values } => {
                PackedPreviewPayload::Intensity(IntensityR16 { size, values })
            }
            PreparedPreviewFrame::PolarityRg16 { size, on, off, .. } => {
                let pixel_count = size[0].saturating_mul(size[1]);
                self.polarity_payload.resize(pixel_count, [0_u16, 0_u16]);
                for ((packed, &on), &off) in self.polarity_payload.iter_mut().zip(on).zip(off) {
                    *packed = [on, off];
                }
                PackedPreviewPayload::Polarity { size }
            }
            PreparedPreviewFrame::TimeSurfaceR8 { .. } => {
                unreachable!("wgpu time-surface payloads should come from timestamp ticks")
            }
        }
    }

    pub(super) fn ensure_textures(&mut self, size: [usize; 2]) -> Result<(), String> {
        if self.size == Some(size) && self.display_texture_id.is_some() {
            return Ok(());
        }

        let device = self.device();
        let intensity_texture = create_source_texture(
            device,
            size,
            wgpu::TextureFormat::R16Uint,
            "augur_preview_intensity",
        );
        let polarity_texture = create_source_texture(
            device,
            size,
            wgpu::TextureFormat::Rg16Uint,
            "augur_preview_polarity",
        );
        let timesurface_texture = create_source_texture(
            device,
            size,
            wgpu::TextureFormat::R32Uint,
            "augur_preview_timesurface",
        );
        let display_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("augur_preview_display"),
            size: wgpu::Extent3d {
                width: size[0].max(1) as u32,
                height: size[1].max(1) as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[wgpu::TextureFormat::Rgba8UnormSrgb],
        });
        let display_view = display_texture.create_view(&wgpu::TextureViewDescriptor::default());

        let mut renderer = self.render_state.renderer.write();
        let display_texture_id = if let Some(existing) = self.display_texture_id {
            renderer.update_egui_texture_from_wgpu_texture(
                device,
                &display_view,
                wgpu::FilterMode::Linear,
                existing,
            );
            existing
        } else {
            renderer.register_native_texture(device, &display_view, wgpu::FilterMode::Linear)
        };
        drop(renderer);

        self.intensity_view =
            Some(intensity_texture.create_view(&wgpu::TextureViewDescriptor::default()));
        self.intensity_texture = Some(intensity_texture);
        self.polarity_view =
            Some(polarity_texture.create_view(&wgpu::TextureViewDescriptor::default()));
        self.polarity_texture = Some(polarity_texture);
        self.timesurface_view =
            Some(timesurface_texture.create_view(&wgpu::TextureViewDescriptor::default()));
        self.timesurface_texture = Some(timesurface_texture);
        self.display_view = Some(display_view);
        self.display_texture = Some(display_texture);
        self.display_texture_id = Some(display_texture_id);
        self.bind_group = None;
        self.size = Some(size);
        Ok(())
    }

    pub(super) fn ensure_bind_group(&mut self) {
        if self.bind_group.is_some() {
            return;
        }

        self.bind_group = Some(
            self.device().create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("augur_preview_bind_group"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.uniform_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(
                            self.intensity_view
                                .as_ref()
                                .unwrap_or(&self.dummy_intensity_view),
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(
                            self.polarity_view
                                .as_ref()
                                .unwrap_or(&self.dummy_polarity_view),
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(
                            self.timesurface_view
                                .as_ref()
                                .unwrap_or(&self.dummy_timesurface_view),
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&self.lut_view),
                    },
                ],
            }),
        );
    }

    pub(super) fn upload_payload(&self, payload: PackedPreviewPayload<'_>) {
        let queue = self.queue();
        match payload {
            PackedPreviewPayload::Intensity(data) => {
                if let Some(texture) = &self.intensity_texture {
                    write_texture(
                        queue,
                        texture,
                        data.size,
                        bytemuck::cast_slice(data.values),
                        2,
                    );
                }
            }
            PackedPreviewPayload::Polarity { size } => {
                if let Some(texture) = &self.polarity_texture {
                    write_texture(
                        queue,
                        texture,
                        size,
                        bytemuck::cast_slice(&self.polarity_payload),
                        4,
                    );
                }
            }
        }
    }
}
