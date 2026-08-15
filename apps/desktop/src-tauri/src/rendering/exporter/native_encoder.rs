//! Windows Media Foundation export fed from wgpu through D3D11On12.
//!
//! Final compositor textures stay on the GPU. A small BGRA surface ring lets
//! wgpu render upcoming frames while Media Foundation retains older samples.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::Path;
use std::sync::mpsc;

use moonsnap_domain::video_project::{ExportFormat, VideoProject};
use windows::core::{IUnknown, Interface};
use windows::Graphics::DirectX::Direct3D11::IDirect3DSurface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Resource, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
};
use windows::Win32::Graphics::Direct3D11on12::{
    D3D11On12CreateDevice, ID3D11On12Device, D3D11_RESOURCE_FLAGS,
};
use windows::Win32::Graphics::Direct3D12::{
    ID3D12CommandQueue, ID3D12Device, D3D12_RESOURCE_STATE_RENDER_TARGET,
};
use windows::Win32::Graphics::Dxgi::IDXGISurface;
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11SurfaceFromDXGISurface;
use windows_capture::encoder::{
    AudioSettingsBuilder, ContainerSettingsBuilder, VideoEncoder, VideoSettingsBuilder,
    VideoSettingsSubType,
};

const SURFACE_RING_SIZE: usize = 5;
const GPU_PIPELINE_DEPTH: usize = 2;

const BGRA_BLIT_SHADER: &str = r#"
@group(0) @binding(0) var source_texture: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> @builtin(position) vec4<f32> {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    return vec4<f32>(positions[vertex_index], 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(source_texture, vec2<i32>(position.xy), 0);
}
"#;

struct SurfaceSlot {
    texture: wgpu::Texture,
    wrapped_resource: ID3D11Resource,
    surface: SendDirect3DSurface,
}

struct SendDirect3DSurface(IDirect3DSurface);

// IDirect3DSurface wraps the same thread-safe D3D11 resource that is retained
// by the Media Foundation sample. WinRT metadata does not mark the projection
// Send/Sync, so preserve the COM object behind this narrow audited wrapper.
unsafe impl Send for SendDirect3DSurface {}
unsafe impl Sync for SendDirect3DSurface {}

struct PendingFrame {
    slot_index: usize,
    submission_index: wgpu::SubmissionIndex,
    timestamp_100ns: i64,
}

struct SurfaceCompletionLease {
    on12_device: ID3D11On12Device,
    context: ID3D11DeviceContext,
    resource: ID3D11Resource,
    recycled_tx: mpsc::Sender<usize>,
    slot_index: usize,
}

impl Drop for SurfaceCompletionLease {
    fn drop(&mut self) {
        unsafe {
            self.on12_device
                .ReleaseWrappedResources(&[Some(self.resource.clone())]);
            self.context.Flush();
        }
        let _ = self.recycled_tx.send(self.slot_index);
    }
}

/// Hardware H.264 encoder that consumes compositor frames without CPU readback.
pub struct NativeSurfaceEncoder {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bind_group_layout: wgpu::BindGroupLayout,
    blit_pipeline: wgpu::RenderPipeline,
    _d3d11_device: ID3D11Device,
    on12_device: ID3D11On12Device,
    d3d11_context: ID3D11DeviceContext,
    encoder: Option<VideoEncoder>,
    slots: Vec<SurfaceSlot>,
    available_slots: VecDeque<usize>,
    pending_frames: VecDeque<PendingFrame>,
    recycled_tx: mpsc::Sender<usize>,
    recycled_rx: mpsc::Receiver<usize>,
}

impl NativeSurfaceEncoder {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        output_path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
    ) -> Result<Self, String> {
        let d3d12_queue = raw_d3d12_queue(queue)?;
        let d3d12_device = d3d12_device(&d3d12_queue)?;
        let (d3d11_device, d3d11_context, on12_device) =
            create_d3d11on12_device(&d3d12_device, &d3d12_queue)?;

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Native Export BGRA Blit Bind Group Layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Native Export BGRA Blit Shader"),
            source: wgpu::ShaderSource::Wgsl(BGRA_BLIT_SHADER.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Native Export BGRA Blit Pipeline Layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        let blit_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Native Export BGRA Blit Pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Bgra8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let mut slots = Vec::with_capacity(SURFACE_RING_SIZE);
        for slot_index in 0..SURFACE_RING_SIZE {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Native Export BGRA Surface"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            slots.push(wrap_texture(&on12_device, texture).map_err(|error| {
                format!("Failed to wrap native export surface {slot_index}: {error}")
            })?);
        }

        let video_settings = VideoSettingsBuilder::new(width, height)
            .sub_type(VideoSettingsSubType::H264)
            .bitrate(bitrate)
            .frame_rate(fps.max(1));
        let encoder = VideoEncoder::new(
            video_settings,
            AudioSettingsBuilder::default().disabled(true),
            ContainerSettingsBuilder::default(),
            output_path,
        )
        .map_err(|error| format!("Failed to start Media Foundation encoder: {error}"))?;

        let (recycled_tx, recycled_rx) = mpsc::channel();
        Ok(Self {
            device: device.clone(),
            queue: queue.clone(),
            bind_group_layout,
            blit_pipeline,
            _d3d11_device: d3d11_device,
            on12_device,
            d3d11_context,
            encoder: Some(encoder),
            slots,
            available_slots: (0..SURFACE_RING_SIZE).collect(),
            pending_frames: VecDeque::new(),
            recycled_tx,
            recycled_rx,
        })
    }

    pub fn submit_frame(
        &mut self,
        source_texture: &wgpu::Texture,
        frame_index: u32,
        fps: u32,
    ) -> Result<(), String> {
        self.collect_recycled_slots();
        while self.available_slots.is_empty() {
            self.send_oldest_pending()?;
            self.collect_recycled_slots();
            if self.available_slots.is_empty() {
                let slot_index = self.recycled_rx.recv().map_err(|_| {
                    "Media Foundation stopped recycling export surfaces".to_string()
                })?;
                self.available_slots.push_back(slot_index);
            }
        }

        let slot_index = self
            .available_slots
            .pop_front()
            .ok_or_else(|| "Native export surface ring is empty".to_string())?;
        let source_view = source_texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("Native Export Raw RGBA View"),
            format: Some(wgpu::TextureFormat::Rgba8Unorm),
            ..Default::default()
        });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Native Export BGRA Blit Bind Group"),
            layout: &self.bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&source_view),
            }],
        });
        let target_view = self.slots[slot_index]
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut command_encoder =
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("Native Export BGRA Blit Encoder"),
                });
        {
            let mut pass = command_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Native Export BGRA Blit Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.blit_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        let submission_index = self.queue.submit(Some(command_encoder.finish()));
        let timestamp_100ns = (i64::from(frame_index) * 10_000_000) / i64::from(fps.max(1));
        self.pending_frames.push_back(PendingFrame {
            slot_index,
            submission_index,
            timestamp_100ns,
        });

        if self.pending_frames.len() > GPU_PIPELINE_DEPTH {
            self.send_oldest_pending()?;
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<(), String> {
        while !self.pending_frames.is_empty() {
            self.send_oldest_pending()?;
        }
        self.encoder
            .take()
            .ok_or_else(|| "Media Foundation encoder already finalized".to_string())?
            .finish()
            .map_err(|error| format!("Media Foundation finalization failed: {error}"))
    }

    fn send_oldest_pending(&mut self) -> Result<(), String> {
        let Some(pending) = self.pending_frames.pop_front() else {
            return Ok(());
        };
        self.device
            .poll(wgpu::PollType::wait_for(pending.submission_index))
            .map_err(|error| format!("Failed waiting for native export GPU submission: {error}"))?;

        let slot = &self.slots[pending.slot_index];
        unsafe {
            self.on12_device
                .AcquireWrappedResources(&[Some(slot.wrapped_resource.clone())]);
        }
        let lease = SurfaceCompletionLease {
            on12_device: self.on12_device.clone(),
            context: self.d3d11_context.clone(),
            resource: slot.wrapped_resource.clone(),
            recycled_tx: self.recycled_tx.clone(),
            slot_index: pending.slot_index,
        };
        let surface_ptr = Interface::as_raw(&slot.surface.0);
        let send_result = unsafe {
            self.encoder
                .as_mut()
                .ok_or_else(|| "Media Foundation encoder already finalized".to_string())?
                .send_frame_surface_raw(
                    surface_ptr.cast::<c_void>(),
                    pending.timestamp_100ns,
                    Box::new(lease),
                )
        };
        send_result.map_err(|error| format!("Media Foundation rejected export frame: {error}"))
    }

    fn collect_recycled_slots(&mut self) {
        while let Ok(slot_index) = self.recycled_rx.try_recv() {
            self.available_slots.push_back(slot_index);
        }
    }
}

fn raw_d3d12_queue(queue: &wgpu::Queue) -> Result<ID3D12CommandQueue, String> {
    unsafe {
        queue
            .as_hal::<wgpu::hal::api::Dx12, _, _>(|hal_queue| {
                hal_queue.map(|queue| queue.as_raw().clone())
            })
            .ok_or_else(|| "wgpu export queue is not using the DX12 backend".to_string())
    }
}

fn d3d12_device(queue: &ID3D12CommandQueue) -> Result<ID3D12Device, String> {
    let mut device = None;
    unsafe {
        queue
            .GetDevice(&mut device)
            .map_err(|error| format!("Failed to get DX12 device from export queue: {error}"))?;
    }
    device.ok_or_else(|| "DX12 command queue returned no device".to_string())
}

fn create_d3d11on12_device(
    d3d12_device: &ID3D12Device,
    d3d12_queue: &ID3D12CommandQueue,
) -> Result<(ID3D11Device, ID3D11DeviceContext, ID3D11On12Device), String> {
    let queue_unknown: IUnknown = d3d12_queue
        .cast()
        .map_err(|error| format!("Failed to expose DX12 queue to D3D11On12: {error}"))?;
    let mut d3d11_device = None;
    let mut d3d11_context = None;
    unsafe {
        D3D11On12CreateDevice(
            d3d12_device,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT.0,
            None,
            Some(&[Some(queue_unknown)]),
            0,
            Some(&mut d3d11_device),
            Some(&mut d3d11_context),
            None,
        )
        .map_err(|error| format!("D3D11On12 device creation failed: {error}"))?;
    }
    let d3d11_device = d3d11_device.ok_or_else(|| "D3D11On12 returned no device".to_string())?;
    let d3d11_context =
        d3d11_context.ok_or_else(|| "D3D11On12 returned no immediate context".to_string())?;
    let on12_device = d3d11_device
        .cast()
        .map_err(|error| format!("D3D11 device does not expose ID3D11On12Device: {error}"))?;
    Ok((d3d11_device, d3d11_context, on12_device))
}

fn wrap_texture(
    on12_device: &ID3D11On12Device,
    texture: wgpu::Texture,
) -> Result<SurfaceSlot, String> {
    let resource12 = unsafe {
        texture
            .as_hal::<wgpu::hal::api::Dx12, _, _>(|hal_texture| {
                hal_texture.map(|texture| texture.raw_resource().clone())
            })
            .ok_or_else(|| "wgpu export texture is not backed by DX12".to_string())?
    };
    let flags = D3D11_RESOURCE_FLAGS {
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        ..Default::default()
    };
    let mut wrapped_resource = None;
    unsafe {
        on12_device
            .CreateWrappedResource::<_, ID3D11Resource>(
                &resource12,
                &flags,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                &mut wrapped_resource,
            )
            .map_err(|error| format!("D3D11On12 CreateWrappedResource failed: {error}"))?;
    }
    let wrapped_resource =
        wrapped_resource.ok_or_else(|| "D3D11On12 returned no wrapped resource".to_string())?;
    let dxgi_surface: IDXGISurface = wrapped_resource
        .cast()
        .map_err(|error| format!("Wrapped texture is not an IDXGISurface: {error}"))?;
    let inspectable = unsafe { CreateDirect3D11SurfaceFromDXGISurface(&dxgi_surface) }
        .map_err(|error| format!("Failed to create WinRT Direct3D surface: {error}"))?;
    let surface = inspectable
        .cast()
        .map_err(|error| format!("Failed to cast WinRT Direct3D surface: {error}"))?;

    Ok(SurfaceSlot {
        texture,
        wrapped_resource,
        surface: SendDirect3DSurface(surface),
    })
}

pub fn export_bitrate(width: u32, height: u32, fps: u32, quality: u32) -> u32 {
    let quality_scale = 0.04 + (quality.min(100) as f64 / 100.0) * 0.08;
    ((width as f64 * height as f64 * fps.max(1) as f64 * quality_scale) as u64)
        .clamp(2_000_000, 80_000_000) as u32
}

pub fn native_export_compatibility(
    project: &VideoProject,
    backend: wgpu::Backend,
) -> Result<(), String> {
    if project.export.format != ExportFormat::Mp4 {
        return Err("native Media Foundation export currently supports MP4 only".to_string());
    }
    if backend != wgpu::Backend::Dx12 {
        return Err(format!(
            "native export requires DX12, selected backend is {backend:?}"
        ));
    }
    if project.export.prefer_hardware_encoding != Some(true) {
        return Err("hardware encoding preference is disabled".to_string());
    }

    // MediaTranscoder may retain every submitted Direct3D sample until EOS.
    // A bounded reusable surface pool then deadlocks once it fills, while an
    // unbounded pool can exhaust GPU memory on long exports. Keep the direct
    // surface experiment off the production route until encoding uses an MFT
    // with explicit bounded sample ownership. The caller keeps hardware
    // preference enabled and routes GPU-converted NV12 through FFmpeg/NVENC.
    Err("native Media Foundation surface export is disabled because sample ownership is not bounded".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rendering::renderer::Renderer;

    #[test]
    fn native_export_bitrate_scales_with_resolution_and_quality() {
        let low = export_bitrate(1280, 720, 30, 50);
        let high_quality = export_bitrate(1280, 720, 30, 100);
        let high_resolution = export_bitrate(3840, 2160, 30, 50);

        assert!(high_quality > low);
        assert!(high_resolution > high_quality);
        assert!((2_000_000..=80_000_000).contains(&low));
        assert!((2_000_000..=80_000_000).contains(&high_resolution));
    }

    #[test]
    fn native_surface_export_stays_off_the_production_route() {
        let mut project = VideoProject::new("screen.mp4", 1920, 1080, 1_000, 30);
        project.export.format = ExportFormat::Mp4;
        project.export.prefer_hardware_encoding = Some(true);

        let error = native_export_compatibility(&project, wgpu::Backend::Dx12)
            .expect_err("unbounded native surface ownership must not be selected");

        assert!(error.contains("sample ownership is not bounded"));
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "requires a Windows DX12 adapter and Media Foundation H.264 encoder"]
    async fn native_surface_ring_encodes_gpu_frames_to_mp4() {
        use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

        struct WinRtGuard;
        impl Drop for WinRtGuard {
            fn drop(&mut self) {
                unsafe { RoUninitialize() };
            }
        }

        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.expect("initialize WinRT");
        let _winrt_guard = WinRtGuard;
        let renderer = Renderer::new().await.expect("create DX12 renderer");
        assert_eq!(renderer.backend(), wgpu::Backend::Dx12);

        let width = 640;
        let height = 360;
        let texture = renderer.create_output_texture(width, height);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut command_encoder =
            renderer
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("Native Export Smoke Test Clear"),
                });
        {
            let _pass = command_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Native Export Smoke Test Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::RED),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
        }
        renderer.queue().submit(Some(command_encoder.finish()));

        let temp = tempfile::tempdir().expect("create temp directory");
        let output_path = temp.path().join("native-surface-ring.mp4");
        let mut encoder = NativeSurfaceEncoder::new(
            renderer.device(),
            renderer.queue(),
            &output_path,
            width,
            height,
            30,
            2_000_000,
        )
        .expect("create native encoder");
        for frame_index in 0..6 {
            encoder
                .submit_frame(&texture, frame_index, 30)
                .expect("submit GPU frame");
        }
        encoder.finish().expect("finalize native encoder");

        let metadata = std::fs::metadata(&output_path).expect("native MP4 output");
        assert!(metadata.len() > 0);

        let ffmpeg = moonsnap_media::ffmpeg::find_ffmpeg().expect("find FFmpeg");
        let decoded = moonsnap_media::ffmpeg::create_hidden_command(&ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(&output_path)
            .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
            .output()
            .expect("decode native MP4 frame");
        assert!(decoded.status.success());
        let pixel = decoded.stdout.get(..4).expect("decoded RGBA pixel");
        assert!(pixel[0] > 200, "red channel should survive BGRA interop");
        assert!(pixel[2] < 50, "blue channel must not be swapped with red");
    }
}
