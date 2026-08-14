//! GPU RGBA-to-NV12 conversion and compact export readback.
//!
//! The compositor renders RGBA, but video encoders consume YUV. Converting on
//! GPU before readback reduces transfer and pipe bandwidth from 4 bytes/pixel
//! to 1.5 bytes/pixel while preserving BT.709 limited-range output.

use std::sync::Arc;

use wgpu::{Device, Queue};

const RGBA_TO_NV12_SHADER: &str = r#"
@group(0) @binding(0) var rgba_texture: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> nv12_words: array<u32>;

fn quantize(value: f32) -> u32 {
    return u32(round(clamp(value, 0.0, 1.0) * 255.0));
}

fn luma(rgb: vec3<f32>) -> u32 {
    let y = (16.0 / 255.0)
        + (219.0 / 255.0) * dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    return quantize(y);
}

fn chroma(rgb: vec3<f32>) -> vec2<u32> {
    let u = (128.0 / 255.0)
        + (224.0 / 255.0) * dot(rgb, vec3<f32>(-0.114572, -0.385428, 0.5));
    let v = (128.0 / 255.0)
        + (224.0 / 255.0) * dot(rgb, vec3<f32>(0.5, -0.454153, -0.045847));
    return vec2<u32>(quantize(u), quantize(v));
}

fn load_rgb(x: u32, y: u32) -> vec3<f32> {
    return textureLoad(rgba_texture, vec2<i32>(i32(x), i32(y)), 0).rgb;
}

fn pack_bytes(a: u32, b: u32, c: u32, d: u32) -> u32 {
    return a | (b << 8u) | (c << 16u) | (d << 24u);
}

@compute @workgroup_size(8, 8)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dimensions = textureDimensions(rgba_texture);
    let width = dimensions.x;
    let height = dimensions.y;
    let block_x = gid.x;
    let row_pair = gid.y;
    let x = block_x * 4u;
    let y = row_pair * 2u;
    if (x >= width || y >= height) {
        return;
    }

    let stride_words = (width + 3u) / 4u;
    let uv_offset_words = stride_words * height;

    var top = array<u32, 4>(0u, 0u, 0u, 0u);
    var bottom = array<u32, 4>(0u, 0u, 0u, 0u);
    var top_rgb = array<vec3<f32>, 4>();
    var bottom_rgb = array<vec3<f32>, 4>();
    for (var column = 0u; column < 4u; column = column + 1u) {
        if (x + column < width) {
            top_rgb[column] = load_rgb(x + column, y);
            top[column] = luma(top_rgb[column]);
            if (y + 1u < height) {
                bottom_rgb[column] = load_rgb(x + column, y + 1u);
                bottom[column] = luma(bottom_rgb[column]);
            }
        }
    }
    nv12_words[y * stride_words + block_x] =
        pack_bytes(top[0], top[1], top[2], top[3]);
    if (y + 1u < height) {
        nv12_words[(y + 1u) * stride_words + block_x] =
            pack_bytes(bottom[0], bottom[1], bottom[2], bottom[3]);
    }

    var packed_uv = 0u;
    for (var pair = 0u; pair < 2u; pair = pair + 1u) {
        let pair_x = x + pair * 2u;
        if (pair_x + 1u < width && y + 1u < height) {
            let average = (
                top_rgb[pair * 2u]
                + top_rgb[pair * 2u + 1u]
                + bottom_rgb[pair * 2u]
                + bottom_rgb[pair * 2u + 1u]
            ) * 0.25;
            let uv = chroma(average);
            packed_uv = packed_uv | (uv.x << (pair * 16u));
            packed_uv = packed_uv | (uv.y << (pair * 16u + 8u));
        }
    }
    nv12_words[uv_offset_words + row_pair * stride_words + block_x] = packed_uv;
}
"#;

fn align_to_u32(value: u32) -> u32 {
    (value + 3) & !3
}

/// GPU storage-buffer row stride for packed NV12 bytes.
pub fn nv12_padded_bytes_per_row(width: u32) -> u32 {
    align_to_u32(width)
}

/// Compact NV12 byte count without GPU row padding.
pub fn nv12_frame_size(width: u32, height: u32) -> usize {
    (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(3)
        / 2
}

/// Identifies the exact GPU submission that produced one staging-buffer frame.
#[derive(Debug)]
pub struct Nv12ReadbackTicket {
    submission_index: wgpu::SubmissionIndex,
}

/// Converts a fixed RGBA compositor target into a reusable packed NV12 buffer.
pub struct RgbaToNv12Converter {
    device: Arc<Device>,
    queue: Arc<Queue>,
    pipeline: wgpu::ComputePipeline,
    bind_group: wgpu::BindGroup,
    nv12_buffer: wgpu::Buffer,
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
    padded_buffer_size: u64,
}

impl RgbaToNv12Converter {
    pub fn new(
        device: &Arc<Device>,
        queue: &Arc<Queue>,
        rgba_texture: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(format!(
                "NV12 output requires non-zero even dimensions, received {width}x{height}"
            ));
        }

        let padded_bytes_per_row = align_to_u32(width);
        let padded_buffer_size = u64::from(padded_bytes_per_row) * u64::from(height + height / 2);
        let nv12_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Export GPU NV12 Buffer"),
            size: padded_buffer_size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("RGBA to NV12 Compute Shader"),
            source: wgpu::ShaderSource::Wgsl(RGBA_TO_NV12_SHADER.into()),
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("RGBA to NV12 Bind Group Layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("RGBA to NV12 Pipeline Layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("RGBA to NV12 Pipeline"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some("cs_main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let rgba_view = rgba_texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("Export RGBA Raw View"),
            format: Some(wgpu::TextureFormat::Rgba8Unorm),
            ..Default::default()
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("RGBA to NV12 Bind Group"),
            layout: &bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&rgba_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: nv12_buffer.as_entire_binding(),
                },
            ],
        });

        Ok(Self {
            device: Arc::clone(device),
            queue: Arc::clone(queue),
            pipeline,
            bind_group,
            nv12_buffer,
            width,
            height,
            padded_bytes_per_row,
            padded_buffer_size,
        })
    }

    pub fn frame_size(&self) -> usize {
        nv12_frame_size(self.width, self.height)
    }

    pub fn create_staging_buffer(&self) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Export NV12 Staging Buffer"),
            size: self.padded_buffer_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
    }

    /// Submit conversion and copy without waiting for GPU completion.
    pub fn submit_readback(&self, staging_buffer: &wgpu::Buffer) -> Nv12ReadbackTicket {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("RGBA to NV12 Export Encoder"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("RGBA to NV12 Export Pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            let horizontal_blocks = self.width.div_ceil(4);
            let row_pairs = self.height / 2;
            pass.dispatch_workgroups(horizontal_blocks.div_ceil(8), row_pairs.div_ceil(8), 1);
        }
        encoder.copy_buffer_to_buffer(
            &self.nv12_buffer,
            0,
            staging_buffer,
            0,
            self.padded_buffer_size,
        );
        Nv12ReadbackTicket {
            submission_index: self.queue.submit(Some(encoder.finish())),
        }
    }

    /// Complete a submitted readback into a recyclable compact NV12 vector.
    pub async fn map_readback(
        &self,
        staging_buffer: &wgpu::Buffer,
        ticket: Nv12ReadbackTicket,
    ) -> Result<(), String> {
        let slice = staging_buffer.slice(..);
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        let _ = self.device.poll(wgpu::PollType::Poll);
        let map_result = match rx.try_recv() {
            Ok(result) => result,
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                // Wait only for the copy that produced this buffer. A generic
                // `Wait` would also stall on newer frames already in the GPU
                // queue, reducing the benefit of triple buffering.
                let _ = self
                    .device
                    .poll(wgpu::PollType::wait_for(ticket.submission_index));
                rx.await
                    .map_err(|error| format!("NV12 staging map callback closed: {error}"))?
            },
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                return Err("NV12 staging map callback closed before completion".to_string());
            },
        };
        map_result.map_err(|error| format!("Failed to map NV12 staging buffer: {error}"))
    }

    /// Complete a submitted readback into a recyclable compact NV12 vector.
    pub async fn complete_readback_into(
        &self,
        staging_buffer: &wgpu::Buffer,
        ticket: Nv12ReadbackTicket,
        mut output: Vec<u8>,
    ) -> Vec<u8> {
        if let Err(error) = self.map_readback(staging_buffer, ticket).await {
            log::error!("{error}");
            output.clear();
            return output;
        }

        let slice = staging_buffer.slice(..);
        let mapped = slice.get_mapped_range();
        output.clear();
        output.reserve(self.frame_size());
        let stride = self.padded_bytes_per_row as usize;
        let row_bytes = self.width as usize;
        for row in 0..self.height as usize {
            let start = row * stride;
            output.extend_from_slice(&mapped[start..start + row_bytes]);
        }
        let uv_base = stride * self.height as usize;
        for row in 0..(self.height / 2) as usize {
            let start = uv_base + row * stride;
            output.extend_from_slice(&mapped[start..start + row_bytes]);
        }
        drop(mapped);
        staging_buffer.unmap();
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_size_is_three_halves_of_rgba_dimensions() {
        assert_eq!(nv12_frame_size(1920, 1080), 3_110_400);
        assert_eq!(nv12_frame_size(3840, 2160), 12_441_600);
    }

    #[test]
    fn u32_alignment_only_pads_non_multiple_widths() {
        assert_eq!(align_to_u32(1920), 1920);
        assert_eq!(align_to_u32(1918), 1920);
    }
}
