//! Optional pass-boundary GPU timing. Readbacks are bounded and never block UI work.
use std::{sync::mpsc, time::Duration};

use egui_wgpu::wgpu;

struct TimingSlot {
    query: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    readback: wgpu::Buffer,
    pending: Option<mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>>,
}

pub(crate) struct GpuPassTimer {
    slots: Vec<TimingSlot>,
    period_ns: f64,
}

impl GpuPassTimer {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        Some(Self {
            slots: (0..3)
                .map(|_| TimingSlot {
                    query: device.create_query_set(&wgpu::QuerySetDescriptor {
                        label: Some("preview pass timestamps"),
                        ty: wgpu::QueryType::Timestamp,
                        count: 2,
                    }),
                    resolve: device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("preview timestamp resolve"),
                        size: 16,
                        usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                        mapped_at_creation: false,
                    }),
                    readback: device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("preview timestamp readback"),
                        size: 16,
                        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                        mapped_at_creation: false,
                    }),
                    pending: None,
                })
                .collect(),
            period_ns: f64::from(queue.get_timestamp_period()),
        })
    }

    pub fn available_slot(&self) -> Option<usize> {
        self.slots.iter().position(|slot| slot.pending.is_none())
    }

    pub fn writes(&self, index: usize) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            query_set: &self.slots[index].query,
            beginning_of_pass_write_index: Some(0),
            end_of_pass_write_index: Some(1),
        }
    }

    pub fn resolve(&self, encoder: &mut wgpu::CommandEncoder, index: usize) {
        let slot = &self.slots[index];
        encoder.resolve_query_set(&slot.query, 0..2, &slot.resolve, 0);
        encoder.copy_buffer_to_buffer(&slot.resolve, 0, &slot.readback, 0, 16);
    }

    pub fn map(&mut self, index: usize, repaint: egui::Context) {
        let (tx, rx) = mpsc::sync_channel(1);
        self.slots[index]
            .readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
                repaint.request_repaint();
            });
        self.slots[index].pending = Some(rx);
    }

    pub fn collect(&mut self) -> Vec<Duration> {
        let mut completed = Vec::new();
        for slot in &mut self.slots {
            let Some(receiver) = &slot.pending else {
                continue;
            };
            match receiver.try_recv() {
                Ok(Ok(())) => {
                    let mapped = slot.readback.slice(..).get_mapped_range();
                    let timestamps = bytemuck::cast_slice::<u8, u64>(&mapped);
                    let elapsed = timestamps[1].wrapping_sub(timestamps[0]) as f64 * self.period_ns;
                    completed.push(Duration::from_secs_f64((elapsed * 1e-9).max(0.0)));
                    drop(mapped);
                }
                Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {}
                Err(mpsc::TryRecvError::Empty) => continue,
            }
            slot.readback.unmap();
            slot.pending = None;
        }
        completed
    }
}
