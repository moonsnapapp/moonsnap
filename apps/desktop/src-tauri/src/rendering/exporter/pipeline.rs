//! Pipeline parallelism for video export.
//!
//! Provides blocking/async tasks for decoding and encoding that run concurrently
//! with the main render loop via bounded channels.

use std::io::Write;
use std::process::ChildStdin;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::rendering::stream_decoder::StreamDecoder;
use moonsnap_export::pipeline as shared_pipeline;
use moonsnap_render::types::DecodedFrame;

/// Bundle of decoded frames for a single frame index.
pub type DecodedFrameBundle = shared_pipeline::DecodedFrameBundle<DecodedFrame>;

/// Spawns a decode task that pre-fetches frames into a bounded channel.
///
/// Runs on a dedicated blocking thread via `spawn_blocking` since the
/// decoder now uses synchronous I/O. The tight read loop avoids async overhead.
///
/// Returns the receiver and task handle for cleanup.
pub fn spawn_decode_task(
    mut screen_decoder: StreamDecoder,
    mut webcam_decoder: Option<StreamDecoder>,
    total_frames: u32,
) -> (
    mpsc::Receiver<DecodedFrameBundle>,
    JoinHandle<Result<(), String>>,
) {
    shared_pipeline::spawn_decode_task(
        move || screen_decoder.next_frame(),
        move || {
            if let Some(ref mut decoder) = webcam_decoder {
                decoder.next_frame()
            } else {
                Ok(None)
            }
        },
        total_frames,
    )
}

/// A mapped GPU staging buffer ready to be written to FFmpeg.
pub struct MappedNv12Frame {
    pub buffer: wgpu::Buffer,
    pub buffer_index: usize,
}

/// Channel endpoints and worker handle for mapped NV12 encoding.
pub type MappedNv12EncodePipeline = (
    mpsc::Sender<MappedNv12Frame>,
    mpsc::UnboundedReceiver<usize>,
    JoinHandle<Result<(), String>>,
);

pub(super) fn write_packed_nv12_rows<W: Write>(
    writer: &mut W,
    mapped_data: &[u8],
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
) -> Result<(), String> {
    let row_bytes = width as usize;
    let stride = padded_bytes_per_row as usize;
    let row_count = (height + height / 2) as usize;
    let padded_size = stride
        .checked_mul(row_count)
        .ok_or_else(|| "Mapped NV12 dimensions overflowed".to_string())?;
    if mapped_data.len() < padded_size {
        return Err(format!(
            "Mapped NV12 buffer is too small: received {} bytes, expected at least {}",
            mapped_data.len(),
            padded_size
        ));
    }

    if stride == row_bytes {
        writer
            .write_all(&mapped_data[..padded_size])
            .map_err(|error| format!("FFmpeg write failed: {error}"))?;
        return Ok(());
    }

    for row in 0..row_count {
        let start = row * stride;
        writer
            .write_all(&mapped_data[start..start + row_bytes])
            .map_err(|error| format!("FFmpeg write failed: {error}"))?;
    }
    Ok(())
}

/// Spawns an encode task that writes mapped GPU NV12 frames to FFmpeg.
///
/// The worker writes directly from each mapped staging buffer, then unmaps and
/// recycles its ring index. This avoids copying every frame into a host `Vec`.
///
/// Returns the sender and task handle for cleanup.
pub fn spawn_mapped_nv12_encode_task(
    mut stdin: ChildStdin,
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
) -> MappedNv12EncodePipeline {
    let (tx, mut rx) = mpsc::channel::<MappedNv12Frame>(shared_pipeline::PIPELINE_BUFFER_SIZE);
    let (recycle_tx, recycle_rx) = mpsc::unbounded_channel::<usize>();

    let handle = tokio::task::spawn_blocking(move || {
        let mut frame_count = 0u32;
        while let Some(frame) = rx.blocking_recv() {
            let slice = frame.buffer.slice(..);
            let mapped = slice.get_mapped_range();
            let write_result =
                write_packed_nv12_rows(&mut stdin, &mapped, width, height, padded_bytes_per_row);
            drop(mapped);
            frame.buffer.unmap();
            let _ = recycle_tx.send(frame.buffer_index);

            if let Err(error) = write_result {
                log::error!("[PIPELINE] Encode write error: {error}");
                return Err(error);
            }
            frame_count += 1;
        }

        log::debug!("[PIPELINE] Encode task complete: {frame_count} frames");
        Ok(())
    });

    (tx, recycle_rx, handle)
}

#[cfg(test)]
mod tests {
    use super::write_packed_nv12_rows;

    #[test]
    fn mapped_nv12_writer_removes_gpu_row_padding() {
        let mut output = Vec::new();
        let mapped = [
            1, 2, 3, 4, 90, 90, 5, 6, 7, 8, 91, 91, 9, 10, 11, 12, 92, 92,
        ];

        write_packed_nv12_rows(&mut output, &mapped, 4, 2, 6).expect("write padded NV12");

        assert_eq!(output, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    }

    #[test]
    fn mapped_nv12_writer_uses_contiguous_fast_path() {
        let mut output = Vec::new();
        let mapped = [1, 2, 3, 4, 5, 6];

        write_packed_nv12_rows(&mut output, &mapped, 2, 2, 2).expect("write packed NV12");

        assert_eq!(output, mapped);
    }
}
