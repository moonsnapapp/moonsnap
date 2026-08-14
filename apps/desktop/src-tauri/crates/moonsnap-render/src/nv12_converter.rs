//! GPU-based NV12 → RGBA conversion with optional crop.
//!
//! Uploads Y (R8Unorm) and UV (Rg8Unorm) planes to separate textures,
//! then runs a lightweight BT.709 limited-range YCbCr→RGB fragment shader.
//! The GPU does bilinear upscaling of the half-resolution UV plane for free.
//!
//! Crop is applied during conversion via viewport + UV offset, eliminating
//! the CPU `crop_decoded_frame` path for NV12 frames.

use std::collections::VecDeque;
use std::sync::{mpsc, Arc, Mutex};
use wgpu::{Device, Queue};

const UPLOAD_RING_SIZE: usize = 3;
const COPY_ROW_ALIGNMENT: u32 = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;

/// Crop rectangle in source video pixel coordinates.
#[derive(Debug, Clone, Copy)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Uniform buffer layout for the NV12 conversion shader.
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Nv12Params {
    /// Source texture dimensions (width, height, 0, 0).
    source_size: [f32; 4],
    /// Crop offset in pixels (x, y, 0, 0). Zero when no crop.
    crop_offset: [f32; 4],
    /// Crop size in pixels (width, height, 0, 0). Equals source_size when no crop.
    crop_size: [f32; 4],
}

/// WGSL shader for NV12 → RGBA conversion (BT.709 limited range).
const NV12_SHADER: &str = r#"
struct Params {
    source_size: vec4<f32>,   // width, height, 0, 0
    crop_offset: vec4<f32>,   // x, y, 0, 0
    crop_size: vec4<f32>,     // width, height, 0, 0
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var y_texture: texture_2d<f32>;
@group(0) @binding(2) var uv_texture: texture_2d<f32>;
@group(0) @binding(3) var tex_sampler: sampler;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

// Fullscreen triangle (covers clip space with a single triangle)
@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOutput {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0)
    );
    var uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(2.0, 1.0),
        vec2<f32>(0.0, -1.0)
    );

    var output: VertexOutput;
    output.position = vec4<f32>(positions[vertex_index], 0.0, 1.0);
    output.uv = uvs[vertex_index];
    return output;
}

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    // Map fragment UV (0-1 within viewport) to source texture coordinates
    // accounting for crop offset
    let src_uv = (input.uv * params.crop_size.xy + params.crop_offset.xy) / params.source_size.xy;

    // Sample Y plane (R8Unorm → float in r channel)
    let y_sample = textureSample(y_texture, tex_sampler, src_uv).r;

    // Sample UV plane (Rg8Unorm → float in rg channels)
    // Hardware bilinear filtering handles the half-resolution upscale
    let uv_sample = textureSample(uv_texture, tex_sampler, src_uv);

    // BT.709 limited range YCbCr → RGB
    let y = (y_sample - 16.0 / 255.0) * (255.0 / 219.0);
    let cb = (uv_sample.r - 128.0 / 255.0) * (255.0 / 224.0);
    let cr = (uv_sample.g - 128.0 / 255.0) * (255.0 / 224.0);

    // BT.709 matrix
    let r = y + 1.5748 * cr;
    let g = y - 0.1873 * cb - 0.4681 * cr;
    let b = y + 1.8556 * cb;

    // Output sRGB values directly (target view is Rgba8Unorm, no linear→sRGB on write).
    // The compositor reads via the default Rgba8UnormSrgb view (sRGB→linear on read),
    // matching the existing RGBA upload path exactly.
    return vec4<f32>(clamp(r, 0.0, 1.0), clamp(g, 0.0, 1.0), clamp(b, 0.0, 1.0), 1.0);
}
"#;

/// GPU NV12 → RGBA converter.
///
/// Pre-allocates Y and UV textures at source resolution. Call `convert()`
/// each frame to upload NV12 data and render RGBA into the target texture.
pub struct Nv12Converter {
    device: Arc<Device>,
    queue: Arc<Queue>,
    y_texture: wgpu::Texture,
    uv_texture: wgpu::Texture,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    params_buffer: wgpu::Buffer,
    upload_ring: Mutex<Nv12UploadRing>,
    source_width: u32,
    source_height: u32,
}

struct Nv12UploadSlot {
    buffer: wgpu::Buffer,
}

struct Nv12UploadRing {
    slots: Vec<Nv12UploadSlot>,
    available: VecDeque<usize>,
    completion_tx: mpsc::Sender<Result<usize, String>>,
    completion_rx: mpsc::Receiver<Result<usize, String>>,
    padded_bytes_per_row: u32,
    uv_offset: u64,
    params_offset: u64,
    buffer_size: u64,
}

impl Nv12Converter {
    /// Create a new NV12 converter for the given source dimensions.
    pub fn new(
        device: &Arc<Device>,
        queue: &Arc<Queue>,
        source_width: u32,
        source_height: u32,
    ) -> Self {
        let device = Arc::clone(device);
        let queue = Arc::clone(queue);

        // Y plane: full resolution, R8Unorm (1 byte per pixel)
        let y_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("NV12 Y Plane"),
            size: wgpu::Extent3d {
                width: source_width,
                height: source_height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        // UV plane: half resolution, Rg8Unorm (2 bytes per pixel pair)
        let uv_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("NV12 UV Plane"),
            size: wgpu::Extent3d {
                width: source_width / 2,
                height: source_height / 2,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rg8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        // Linear sampler for bilinear UV upscaling
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("NV12 Sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("NV12 Converter Shader"),
            source: wgpu::ShaderSource::Wgsl(NV12_SHADER.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("NV12 Bind Group Layout"),
            entries: &[
                // Params uniform
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // Y texture
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                // UV texture
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                // Sampler
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("NV12 Pipeline Layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        // Target format is Rgba8Unorm (NOT Rgba8UnormSrgb) to avoid double-gamma.
        // The shader writes sRGB values directly; the compositor later reads via
        // the default Rgba8UnormSrgb view which applies sRGB→linear on read.
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("NV12 Converter Pipeline"),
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
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let params_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("NV12 Params"),
            size: std::mem::size_of::<Nv12Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let y_view = y_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let uv_view = uv_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("NV12 Bind Group"),
            layout: &bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&y_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&uv_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let padded_bytes_per_row = source_width.div_ceil(COPY_ROW_ALIGNMENT) * COPY_ROW_ALIGNMENT;
        let uv_offset = u64::from(padded_bytes_per_row) * u64::from(source_height);
        let pixel_bytes =
            u64::from(padded_bytes_per_row) * u64::from(source_height + source_height / 2);
        let upload_alignment = u64::from(COPY_ROW_ALIGNMENT);
        let params_offset = pixel_bytes.div_ceil(upload_alignment) * upload_alignment;
        let buffer_size = params_offset + std::mem::size_of::<Nv12Params>() as u64;
        let slots = (0..UPLOAD_RING_SIZE)
            .map(|_| Nv12UploadSlot {
                buffer: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("NV12 Persistent Upload Buffer"),
                    size: buffer_size,
                    usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: true,
                }),
            })
            .collect();
        let (completion_tx, completion_rx) = mpsc::channel();
        let upload_ring = Mutex::new(Nv12UploadRing {
            slots,
            available: (0..UPLOAD_RING_SIZE).collect(),
            completion_tx,
            completion_rx,
            padded_bytes_per_row,
            uv_offset,
            params_offset,
            buffer_size,
        });

        Self {
            device,
            queue,
            y_texture,
            uv_texture,
            pipeline,
            bind_group,
            params_buffer,
            upload_ring,
            source_width,
            source_height,
        }
    }

    /// Convert NV12 data to RGBA, writing into `target_texture`.
    ///
    /// `nv12_data`: raw NV12 bytes (Y plane followed by interleaved UV plane).
    /// `target_texture`: must have been created with `RENDER_ATTACHMENT` usage
    ///   and `view_formats: &[Rgba8Unorm]` (base format Rgba8UnormSrgb).
    /// `crop`: optional crop rectangle in source pixel coordinates.
    ///   When Some, only the cropped region is rendered (viewport sized to crop).
    ///   When None, the full source is rendered.
    pub fn convert(
        &self,
        nv12_data: &[u8],
        target_texture: &wgpu::Texture,
        crop: Option<CropRect>,
    ) -> Result<(), String> {
        let w = self.source_width;
        let h = self.source_height;
        let y_plane_size = (w * h) as usize;

        let uv_w = w / 2;
        let uv_h = h / 2;
        let expected_size = y_plane_size + (w * uv_h) as usize;
        if nv12_data.len() < expected_size {
            return Err(format!(
                "NV12 frame is too small: received {} bytes, expected at least {expected_size}",
                nv12_data.len()
            ));
        }

        // Compute crop parameters
        let (crop_x, crop_y, crop_w, crop_h) = match crop {
            Some(c) => (c.x as f32, c.y as f32, c.width as f32, c.height as f32),
            None => (0.0, 0.0, w as f32, h as f32),
        };

        let params = Nv12Params {
            source_size: [w as f32, h as f32, 0.0, 0.0],
            crop_offset: [crop_x, crop_y, 0.0, 0.0],
            crop_size: [crop_w, crop_h, 0.0, 0.0],
        };
        let mut upload_ring = self
            .upload_ring
            .lock()
            .map_err(|_| "NV12 upload ring lock was poisoned".to_string())?;
        let slot_index = acquire_upload_slot(&self.device, &mut upload_ring)?;
        let padded_bytes_per_row = upload_ring.padded_bytes_per_row;
        let uv_offset = upload_ring.uv_offset;
        let params_offset = upload_ring.params_offset;
        let buffer_size = upload_ring.buffer_size;
        let slot = &upload_ring.slots[slot_index];
        {
            let mut mapped = slot.buffer.slice(..).get_mapped_range_mut();
            write_nv12_upload(
                &mut mapped,
                nv12_data,
                w,
                h,
                padded_bytes_per_row,
                uv_offset as usize,
            )?;
            let params_bytes = bytemuck::bytes_of(&params);
            let params_start = params_offset as usize;
            mapped[params_start..params_start + params_bytes.len()].copy_from_slice(params_bytes);
        }
        slot.buffer.unmap();

        // Create Rgba8Unorm view of target texture (avoids double-gamma)
        let target_view = target_texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(wgpu::TextureFormat::Rgba8Unorm),
            ..Default::default()
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("NV12 Convert Encoder"),
            });

        // One mapped upload buffer feeds both texture planes and the uniform,
        // then conversion renders in the same queue submission.
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: &slot.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::TexelCopyTextureInfo {
                texture: &self.y_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: &slot.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: uv_offset,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(uv_h),
                },
            },
            wgpu::TexelCopyTextureInfo {
                texture: &self.uv_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: uv_w,
                height: uv_h,
                depth_or_array_layers: 1,
            },
        );
        encoder.copy_buffer_to_buffer(
            &slot.buffer,
            params_offset,
            &self.params_buffer,
            0,
            std::mem::size_of::<Nv12Params>() as u64,
        );

        {
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("NV12 Convert Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            // Set viewport to crop dimensions (renders only the cropped region)
            let target_size = target_texture.size();
            render_pass.set_viewport(
                0.0,
                0.0,
                target_size.width as f32,
                target_size.height as f32,
                0.0,
                1.0,
            );

            render_pass.set_pipeline(&self.pipeline);
            render_pass.set_bind_group(0, &self.bind_group, &[]);
            render_pass.draw(0..3, 0..1);
        }

        self.queue.submit(Some(encoder.finish()));
        let completion_tx = upload_ring.completion_tx.clone();
        slot.buffer
            .slice(..buffer_size)
            .map_async(wgpu::MapMode::Write, move |result| {
                let result = result
                    .map(|()| slot_index)
                    .map_err(|error| format!("Failed to remap NV12 upload buffer: {error}"));
                let _ = completion_tx.send(result);
            });
        Ok(())
    }
}

fn acquire_upload_slot(device: &wgpu::Device, ring: &mut Nv12UploadRing) -> Result<usize, String> {
    while let Ok(completion) = ring.completion_rx.try_recv() {
        ring.available.push_back(completion?);
    }
    if let Some(slot_index) = ring.available.pop_front() {
        return Ok(slot_index);
    }

    let _ = device.poll(wgpu::PollType::Poll);
    while let Ok(completion) = ring.completion_rx.try_recv() {
        ring.available.push_back(completion?);
    }
    if let Some(slot_index) = ring.available.pop_front() {
        return Ok(slot_index);
    }

    // The three-buffer ring normally hides GPU upload latency. Only wait when
    // conversion has caught all three in-flight buffers.
    let _ = device.poll(wgpu::PollType::Wait);
    let completion = ring
        .completion_rx
        .recv()
        .map_err(|_| "NV12 upload completion channel disconnected".to_string())??;
    Ok(completion)
}

fn write_nv12_upload(
    destination: &mut [u8],
    source: &[u8],
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
    uv_offset: usize,
) -> Result<(), String> {
    let row_bytes = width as usize;
    let stride = padded_bytes_per_row as usize;
    let y_rows = height as usize;
    let uv_rows = (height / 2) as usize;
    let y_bytes = row_bytes
        .checked_mul(y_rows)
        .ok_or_else(|| "NV12 Y plane dimensions overflowed".to_string())?;
    let expected_source = y_bytes
        .checked_add(row_bytes.saturating_mul(uv_rows))
        .ok_or_else(|| "NV12 UV plane dimensions overflowed".to_string())?;
    let expected_destination = uv_offset
        .checked_add(stride.saturating_mul(uv_rows))
        .ok_or_else(|| "NV12 upload dimensions overflowed".to_string())?;
    if source.len() < expected_source || destination.len() < expected_destination {
        return Err(format!(
            "NV12 upload buffers are too small: source={}/{expected_source}, destination={}/{expected_destination}",
            source.len(),
            destination.len(),
        ));
    }

    if stride == row_bytes {
        destination[..expected_source].copy_from_slice(&source[..expected_source]);
        return Ok(());
    }

    for row in 0..y_rows {
        let source_start = row * row_bytes;
        let destination_start = row * stride;
        destination[destination_start..destination_start + row_bytes]
            .copy_from_slice(&source[source_start..source_start + row_bytes]);
    }
    for row in 0..uv_rows {
        let source_start = y_bytes + row * row_bytes;
        let destination_start = uv_offset + row * stride;
        destination[destination_start..destination_start + row_bytes]
            .copy_from_slice(&source[source_start..source_start + row_bytes]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::write_nv12_upload;

    #[test]
    fn packs_nv12_planes_into_padded_gpu_rows() {
        let source = (1u8..=12).collect::<Vec<_>>();
        let mut destination = vec![0u8; 18];

        write_nv12_upload(&mut destination, &source, 4, 2, 6, 12).expect("pack NV12");

        assert_eq!(
            destination,
            vec![1, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0, 9, 10, 11, 12, 0, 0]
        );
    }

    #[test]
    fn copies_aligned_nv12_frame_contiguously() {
        let source = (1u8..=12).collect::<Vec<_>>();
        let mut destination = vec![0u8; 12];

        write_nv12_upload(&mut destination, &source, 4, 2, 4, 8).expect("copy NV12");

        assert_eq!(destination, source);
    }
}
