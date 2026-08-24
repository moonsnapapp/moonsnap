//! GPU-based video export pipeline.
//!
//! Like Cap, we:
//! 1. Decode frames with FFmpeg (streaming - ONE process, not per-frame)
//! 2. Render on GPU with zoom/webcam effects
//! 3. Convert final RGBA compositions to NV12 on GPU
//! 4. Pipe compact NV12 frames to FFmpeg for encoding only

mod ffmpeg;
#[cfg(target_os = "windows")]
mod native_encoder;
mod pipeline;

#[cfg(target_os = "windows")]
use native_encoder::{export_bitrate, native_export_compatibility, NativeSurfaceEncoder};
use pipeline::{spawn_decode_task, spawn_mapped_nv12_encode_task, MappedNv12Frame};

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use moonsnap_domain::video_export::{ExportResult, ExportStage};
use moonsnap_export::caption_timeline::remap_captions_to_timeline;
use moonsnap_export::cursor_overlay::{
    plan_cursor_overlay_pipeline, CursorFrameSample, CursorOverlayContext,
    CursorOverlayFrameRequest,
};
use moonsnap_export::export_job::{
    run_export_loop_with_context, ExportLoopDirective, ExportLoopExit,
};
use moonsnap_export::export_plan::plan_video_export;
use moonsnap_export::ffmpeg_plan::RawVideoPixelFormat;
use moonsnap_export::frame_composition::{build_frame_composition, FrameCompositionRequest};
use moonsnap_export::frame_context::{
    build_frame_scene_context, build_frame_timeline_context, should_log_camera_transition_debug,
    should_log_frame_debug,
};
use moonsnap_export::frame_overlays::{
    build_frame_overlay_plan, build_frame_text_overlay_quads, FrameOverlayRequest,
    FrameTextOverlayRequest,
};
use moonsnap_export::frame_path_plan::{plan_frame_render, CropRectPlan};
use moonsnap_export::frame_pipeline_state::{ExportLoopState, PendingFrameWork};
use moonsnap_export::frame_prepare::{prepare_base_screen_frame, PrepareFrameRequest};
use moonsnap_export::job_control::{
    is_export_cancelled, request_cancel_export as request_job_cancel, FINALIZING_PROGRESS,
};
use moonsnap_export::job_finalize::{
    finalize_cancelled_export, finalize_completed_export_with_decode_shutdown, EncoderFinalizeError,
};
use moonsnap_export::job_runner::{ExportJobRunner, ExportJobRunnerConfig, LoopControl};
use moonsnap_export::timeline_plan::timeline_time_ms_for_output_frame;
use moonsnap_export::timing::FrameTimingAverages;
use tauri::{AppHandle, Manager};

/// Request cancellation of the specified export when it is still active.
pub fn request_cancel_export(job_id: &str) -> bool {
    let accepted = request_job_cancel(job_id);
    log::info!("[EXPORT] Cancel requested for job {job_id}: accepted={accepted}");
    accepted
}

use super::compositor::Compositor;
use super::cursor::{CursorInterpolator, VideoContentBounds};
use super::renderer::Renderer;
use super::stream_decoder::StreamDecoder;
use super::svg_cursor::get_svg_cursor;
use crate::commands::text_prerender::PreRenderedTextState;
use crate::commands::video_recording::cursor::events::load_cursor_recording;
use crate::commands::video_recording::cursor::events::WindowsCursorShape;
use moonsnap_domain::video_project::{
    AnnotationSegment, CursorType, TextAnimation, TextSegment, TrimSegment, VideoProject, XY,
};
use moonsnap_render::nv12_converter::{CropRect, Nv12Converter};
use moonsnap_render::rgba_to_nv12::{
    nv12_frame_size, nv12_padded_bytes_per_row, Nv12ReadbackTicket, RgbaToNv12Converter,
};
use moonsnap_render::scene::SceneInterpolator;
use moonsnap_render::types::{BackgroundStyle, PixelFormat, TextOverlayQuad};
use moonsnap_render::webcam_overlay::is_webcam_visible_at;
use moonsnap_render::zoom::{
    calculate_zoom_motion_blur, ZoomInterpolator, ZOOM_MOTION_BLUR_WINDOW_MS,
};

// Re-export submodule functions used externally
pub use ffmpeg::emit_progress;

use ffmpeg::{
    mux_native_video_with_audio, probe_and_validate_encoded_output, start_ffmpeg_encoder,
};

const EXPORT_OUTPUT_VALIDATION_ERROR_PREFIX: &str = "Export output validation failed: ";
const EXPORT_ENCODER_FAILURE_PREFIX: &str = "FFmpeg encoding failed";
const NATIVE_ENCODER_FAILURE_PREFIX: &str = "Native Media Foundation encoding failed";

fn emit_job_progress(
    app: &AppHandle,
    job_id: &str,
    progress: f32,
    stage: ExportStage,
    message: &str,
) {
    emit_progress(app, job_id, progress, stage, message);
}

fn log_text_overlay_quad_trace(
    label: &str,
    quads: &[TextOverlayQuad],
    composition_w: u32,
    composition_h: u32,
    frame_index: u32,
    frame_time_secs: f64,
    zoom_scale: f32,
) {
    if quads.is_empty() {
        return;
    }

    log::info!(
        "[TextOverlayTrace] {} frame={} t={:.3}s zoom={:.3} quads={}",
        label,
        frame_index,
        frame_time_secs,
        zoom_scale,
        quads.len()
    );

    for quad in quads.iter().take(4) {
        let left = ((quad.quad_min[0] as f64 + 1.0) / 2.0) * composition_w as f64;
        let right = ((quad.quad_max[0] as f64 + 1.0) / 2.0) * composition_w as f64;
        let bottom = ((1.0 - quad.quad_min[1] as f64) / 2.0) * composition_h as f64;
        let top = ((1.0 - quad.quad_max[1] as f64) / 2.0) * composition_h as f64;

        log::info!(
            "[TextOverlayTrace] {} texture={} px=({:.1},{:.1})-({:.1},{:.1}) size={:.1}x{:.1} opacity={:.3}",
            label,
            quad.texture_index,
            left,
            top,
            right,
            bottom,
            right - left,
            bottom - top,
            quad.opacity
        );
    }
}

fn normalized_segment_speed(speed: f32) -> f64 {
    if speed.is_finite() {
        (speed as f64).clamp(1.0, 10.0)
    } else {
        1.0
    }
}

#[derive(Debug, Clone, PartialEq)]
struct SegmentedVideoDecodePlan {
    input_args: Vec<String>,
    filter: String,
}

fn build_segmented_video_decode_plan(
    path: &Path,
    segments: &[TrimSegment],
    fps: u32,
    target_frames: u32,
) -> Option<SegmentedVideoDecodePlan> {
    if segments.is_empty() || target_frames == 0 {
        return None;
    }

    let fps = fps.max(1);
    let path = path.to_string_lossy().into_owned();
    let mut input_args = Vec::new();
    let mut parts = Vec::new();
    let mut labels = Vec::new();

    for (idx, segment) in segments.iter().enumerate() {
        if segment.source_end_ms <= segment.source_start_ms {
            continue;
        }

        let label = format!("v{}", idx);
        let start_sec = segment.source_start_ms as f64 / 1000.0;
        let duration_sec = segment
            .source_end_ms
            .saturating_sub(segment.source_start_ms) as f64
            / 1000.0;
        let speed = normalized_segment_speed(segment.speed);
        let setpts = if (speed - 1.0).abs() < f64::EPSILON {
            "PTS-STARTPTS".to_string()
        } else {
            format!("(PTS-STARTPTS)/{:.6}", speed)
        };

        input_args.extend([
            "-ss".to_string(),
            format!("{:.3}", start_sec),
            "-t".to_string(),
            format!("{:.3}", duration_sec),
            "-i".to_string(),
            path.clone(),
        ]);
        parts.push(format!("[{}:v]setpts={}[{}]", labels.len(), setpts, label));
        labels.push(format!("[{}]", label));
    }

    if labels.is_empty() {
        return None;
    }

    // Millisecond seeks and speed-adjusted timestamps can leave the filtered
    // stream a few frames short at segment boundaries. Pad the final decoded
    // frame, then cap the stream at the timeline planner's exact frame count.
    if labels.len() == 1 {
        let label = labels[0].trim_start_matches('[').trim_end_matches(']');
        parts.push(format!(
            "[{}]fps={},tpad=stop_mode=clone:stop=-1,trim=end_frame={},setpts=N/({}*TB)[vout]",
            label, fps, target_frames, fps
        ));
    } else {
        parts.push(format!(
            "{}concat=n={}:v=1:a=0,fps={},tpad=stop_mode=clone:stop=-1,trim=end_frame={},setpts=N/({}*TB)[vout]",
            labels.join(""),
            labels.len(),
            fps,
            target_frames,
            fps
        ));
    }

    Some(SegmentedVideoDecodePlan {
        input_args,
        filter: parts.join(";"),
    })
}

/// Constant cursor layout context shared across all export frames.
struct CursorLayoutCtx<'a> {
    composition_w: u32,
    composition_h: u32,
    crop_enabled: bool,
    crop_x: u32,
    crop_y: u32,
    crop_width: u32,
    crop_height: u32,
    original_width: u32,
    original_height: u32,
    video_content_bounds: VideoContentBounds,
    cursor_type: CursorType,
    cursor_scale: f32,
    cursor_motion_blur: f32,
    cursor_interpolator: Option<&'a CursorInterpolator>,
}

struct ExportRenderLoopContext<'a> {
    loop_state: ExportLoopState<Result<usize, String>>,
    compositor: &'a mut Compositor,
    recycled_staging_rx: Option<tokio::sync::mpsc::UnboundedReceiver<usize>>,
    staging_in_encoder: [bool; 3],
    readback_tickets: [Option<Nv12ReadbackTicket>; 3],
    #[cfg(target_os = "windows")]
    native_encoder: Option<NativeSurfaceEncoder>,
}

fn build_annotation_overlay_segments(segments: &[AnnotationSegment]) -> Vec<TextSegment> {
    segments
        .iter()
        .map(|segment| TextSegment {
            start: segment.start_ms as f64 / 1000.0,
            end: segment.end_ms as f64 / 1000.0,
            enabled: segment.enabled,
            content: format!("annotation-{}", segment.id),
            center: XY { x: 0.5, y: 0.5 },
            size: XY { x: 1.0, y: 1.0 },
            font_family: "sans-serif".to_string(),
            font_size: 1.0,
            font_weight: 400.0,
            italic: false,
            color: "#ffffff".to_string(),
            background_color: None,
            background_stroke_color: None,
            background_stroke_width: 0.0,
            stroke_color: None,
            stroke_width: 0.0,
            fade_duration: 0.0,
            animation: TextAnimation::None,
            typewriter_chars_per_second: 1.0,
            typewriter_sound_enabled: false,
        })
        .collect()
}

const EXPORT_TIMING_TOTAL_WARN_FACTOR: f64 = 1.10;

fn log_export_timing_window(summary: FrameTimingAverages, fps: u32) {
    let safe_fps = fps.max(1);
    let frame_budget_ms = 1000.0 / safe_fps as f64;
    let effective_fps = 1000.0 / summary.wall_ms.max(0.001);
    let realtime_factor = frame_budget_ms / summary.wall_ms.max(0.001);
    let unaccounted_ms = (summary.wall_ms - summary.total_ms).max(0.0);

    log::info!(
        "[EXPORT_TIMING] window_frames={} target_fps={} effective_fps={:.1} realtime_x={:.2} frame_budget_ms={:.2} decode_ms={:.2} cpu_prepare_ms={:.2} gpu_compose_ms={:.2} readback_ms={:.2} encode_ms={:.2} stage_total_ms={:.2} wall_ms={:.2} unaccounted_ms={:.2}",
        summary.frame_count,
        safe_fps,
        effective_fps,
        realtime_factor,
        frame_budget_ms,
        summary.decode_ms,
        summary.cpu_ms,
        summary.gpu_ms,
        summary.readback_ms,
        summary.encode_ms,
        summary.total_ms,
        summary.wall_ms,
        unaccounted_ms,
    );

    let total_warn_threshold_ms = frame_budget_ms * EXPORT_TIMING_TOTAL_WARN_FACTOR;
    if summary.wall_ms > total_warn_threshold_ms {
        log::warn!(
            "[EXPORT_TIMING_SLOW] stage=wall avg_ms={:.2} budget_ms={:.2} threshold_ms={:.2} window_frames={}",
            summary.wall_ms,
            frame_budget_ms,
            total_warn_threshold_ms,
            summary.frame_count
        );
    }

    for (stage, stage_ms) in [
        ("decode", summary.decode_ms),
        ("cpu_prepare", summary.cpu_ms),
        ("gpu_compose", summary.gpu_ms),
        ("readback", summary.readback_ms),
        ("encode", summary.encode_ms),
    ] {
        if stage_ms > frame_budget_ms {
            log::warn!(
                "[EXPORT_TIMING_SLOW] stage={} avg_ms={:.2} budget_ms={:.2} window_frames={}",
                stage,
                stage_ms,
                frame_budget_ms,
                summary.frame_count
            );
        }
    }
}

fn mark_recycled_staging_buffers(
    recycled_staging_rx: &mut tokio::sync::mpsc::UnboundedReceiver<usize>,
    staging_in_encoder: &mut [bool; 3],
) -> Result<(), String> {
    while let Ok(buffer_index) = recycled_staging_rx.try_recv() {
        let Some(in_encoder) = staging_in_encoder.get_mut(buffer_index) else {
            return Err(format!(
                "Encoder recycled invalid staging buffer index {buffer_index}"
            ));
        };
        *in_encoder = false;
    }
    Ok(())
}

async fn wait_for_staging_buffer(
    buffer_index: usize,
    recycled_staging_rx: &mut tokio::sync::mpsc::UnboundedReceiver<usize>,
    staging_in_encoder: &mut [bool; 3],
) -> Result<(), String> {
    mark_recycled_staging_buffers(recycled_staging_rx, staging_in_encoder)?;
    while staging_in_encoder
        .get(buffer_index)
        .copied()
        .ok_or_else(|| format!("Invalid staging buffer index {buffer_index}"))?
    {
        let recycled_index = recycled_staging_rx.recv().await.ok_or_else(|| {
            "NV12 encoder stopped before recycling its staging buffer".to_string()
        })?;
        let Some(in_encoder) = staging_in_encoder.get_mut(recycled_index) else {
            return Err(format!(
                "Encoder recycled invalid staging buffer index {recycled_index}"
            ));
        };
        *in_encoder = false;
    }
    Ok(())
}

async fn send_mapped_nv12_frame(
    pending: PendingFrameWork<Result<usize, String>>,
    staging_buffers: &[wgpu::Buffer; 3],
    encode_tx: &tokio::sync::mpsc::Sender<MappedNv12Frame>,
    staging_in_encoder: &mut [bool; 3],
) -> Result<(), String> {
    let buffer_index = pending.frame_data?;
    let buffer = staging_buffers
        .get(buffer_index)
        .ok_or_else(|| format!("Invalid mapped staging buffer index {buffer_index}"))?
        .clone();
    staging_in_encoder[buffer_index] = true;

    if let Err(error) = encode_tx
        .send(MappedNv12Frame {
            buffer,
            buffer_index,
        })
        .await
    {
        staging_in_encoder[buffer_index] = false;
        error.0.buffer.unmap();
        return Err("Encode channel closed unexpectedly".to_string());
    }
    Ok(())
}

async fn finalize_ffmpeg_export<T>(
    decode_rx: tokio::sync::mpsc::Receiver<T>,
    decode_handle: tokio::task::JoinHandle<Result<(), String>>,
    encode_handle: Option<tokio::task::JoinHandle<Result<(), String>>>,
    ffmpeg: Option<&mut std::process::Child>,
    output_path: &Path,
) -> Result<u64, String> {
    let encode_handle =
        encode_handle.ok_or_else(|| "FFmpeg encode task is unavailable".to_string())?;
    let ffmpeg = ffmpeg.ok_or_else(|| "FFmpeg process is unavailable".to_string())?;
    let completed_summary = match finalize_completed_export_with_decode_shutdown(
        decode_rx,
        decode_handle,
        encode_handle,
        ffmpeg,
        output_path,
        20,
    )
    .await
    {
        Ok(summary) => summary,
        Err(EncoderFinalizeError::Wait(msg) | EncoderFinalizeError::Metadata(msg)) => {
            return Err(msg);
        },
        Err(EncoderFinalizeError::EncodeFailure(failure)) => {
            if let Some(tail) = failure.stderr_tail {
                log::error!("[EXPORT] FFmpeg stderr (last 20 lines):\n{tail}");
            }
            return Err(format!(
                "FFmpeg encoding failed with status: {:?}",
                failure.status_code
            ));
        },
    };
    for warning in completed_summary.pipeline_warnings {
        log::warn!("[EXPORT] {} task issue: {}", warning.stage, warning.message);
    }
    Ok(completed_summary.file_size_bytes)
}

pub async fn export_video_gpu(
    app: AppHandle,
    project: VideoProject,
    output_path: String,
    job_id: String,
) -> Result<ExportResult, String> {
    let mut attempt_project = project;
    let mut retried = false;

    loop {
        let result = export_video_gpu_once(
            app.clone(),
            attempt_project.clone(),
            output_path.clone(),
            job_id.clone(),
        )
        .await;

        match result {
            Ok(result) => return Ok(result),
            Err(error) if !retried && error.starts_with(EXPORT_OUTPUT_VALIDATION_ERROR_PREFIX) => {
                retried = true;
                log::warn!(
                    "[EXPORT] Encoded output was incomplete; retrying once with a fresh GPU renderer: {error}"
                );
                emit_job_progress(
                    &app,
                    &job_id,
                    0.0,
                    ExportStage::Preparing,
                    "Retrying after an incomplete render...",
                );
            },
            Err(error)
                if !retried
                    && attempt_project.export.prefer_hardware_encoding == Some(true)
                    && error.starts_with(NATIVE_ENCODER_FAILURE_PREFIX) =>
            {
                retried = true;
                attempt_project.export.prefer_hardware_encoding = Some(false);
                let _ = std::fs::remove_file(&output_path);
                log::warn!(
                    "[EXPORT] Native zero-copy encode failed; retrying with FFmpeg NV12: {error}"
                );
                emit_job_progress(
                    &app,
                    &job_id,
                    0.0,
                    ExportStage::Preparing,
                    "Native encoding failed; retrying with FFmpeg...",
                );
            },
            Err(error)
                if !retried
                    && attempt_project.export.prefer_hardware_encoding == Some(true)
                    && error.starts_with(EXPORT_ENCODER_FAILURE_PREFIX) =>
            {
                retried = true;
                attempt_project.export.prefer_hardware_encoding = Some(false);
                let _ = std::fs::remove_file(&output_path);
                log::warn!("[EXPORT] Hardware encode failed; retrying once with x264: {error}");
                emit_job_progress(
                    &app,
                    &job_id,
                    0.0,
                    ExportStage::Preparing,
                    "Hardware encoding failed; retrying with x264...",
                );
            },
            Err(error) => return Err(error),
        }
    }
}

fn export_video_segments(project: &VideoProject) -> Vec<TrimSegment> {
    if !project.timeline.segments.is_empty() {
        return project.timeline.segments.clone();
    }

    let speed = normalized_segment_speed(project.timeline.speed);
    if speed <= 1.0 || project.timeline.out_point <= project.timeline.in_point {
        return Vec::new();
    }

    vec![TrimSegment {
        id: "legacy-global-speed".to_string(),
        source_start_ms: project.timeline.in_point,
        source_end_ms: project.timeline.out_point,
        speed: speed as f32,
    }]
}

/// Export a video project using GPU rendering.
///
/// Uses streaming decoders (1 FFmpeg process each) instead of per-frame spawning.
async fn export_video_gpu_once(
    app: AppHandle,
    project: VideoProject,
    output_path: String,
    job_id: String,
) -> Result<ExportResult, String> {
    let start_time = std::time::Instant::now();

    // Get resource directory for wallpaper path resolution
    let resource_dir = app.path().resource_dir().ok();
    let output_path = PathBuf::from(&output_path);

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create output directory: {}", e))?;
    }

    emit_job_progress(
        &app,
        &job_id,
        0.0,
        ExportStage::Preparing,
        "Initializing GPU...",
    );

    // Initialize GPU
    let renderer = Renderer::new().await?;
    let mut compositor = Compositor::new(&renderer);

    // Get pre-rendered overlay stores (populated by frontend before export starts).
    // Text and annotations are intentionally separate layers so their segment
    // indices and bitmap geometry cannot affect each other.
    let (prerendered_text_store, prerendered_annotation_store) = {
        let state = app.state::<PreRenderedTextState>();
        (state.text_store.clone(), state.annotation_store.clone())
    };
    {
        let store = prerendered_text_store.lock();
        store.log_summary();
        compositor.upload_text_overlays(&store);
    }
    {
        let store = prerendered_annotation_store.lock();
        store.log_summary();
        compositor.upload_annotation_overlays(&store);
    }

    emit_job_progress(
        &app,
        &job_id,
        0.02,
        ExportStage::Preparing,
        "Loading video...",
    );

    // Calculate export parameters
    let export_plan = plan_video_export(&project);
    let fps = export_plan.output_fps;
    let original_width = project.sources.original_width;
    let original_height = project.sources.original_height;
    let timeline_plan = export_plan.timeline;
    let dimensions = export_plan.dimensions;
    let decode_plan = &export_plan.decode;
    let use_nv12_decode = export_plan.use_nv12_decode;
    // No-crop area captures can have odd source dimensions; this ensures
    // RGBA uploads match the pre-allocated even-sized export texture.
    let force_even_source_crop = export_plan.force_even_source_crop;

    let total_output_frames = timeline_plan.total_output_frames;
    let has_segments = timeline_plan.has_segments;
    let screen_path = Path::new(&decode_plan.screen_video_path);
    let video_segments = export_video_segments(&project);
    let segmented_video_plan =
        build_segmented_video_decode_plan(screen_path, &video_segments, fps, total_output_frames);
    let uses_segmented_video_filter = segmented_video_plan.is_some();
    if let Some(plan) = &segmented_video_plan {
        log::info!(
            "[EXPORT] Segmented video decode: using {} seeked input(s); filter={}",
            plan.input_args
                .iter()
                .filter(|arg| arg.as_str() == "-i")
                .count(),
            plan.filter
        );
    }
    let decode_start_ms = if uses_segmented_video_filter {
        0
    } else {
        decode_plan.decode_start_ms
    };
    let decode_end_ms = if uses_segmented_video_filter {
        timeline_plan.effective_duration_ms
    } else {
        decode_plan.decode_end_ms
    };
    let total_decode_frames = if uses_segmented_video_filter {
        total_output_frames
    } else {
        decode_plan.total_decode_frames
    };

    log::info!(
        "[EXPORT] Timeline: effective_duration={}ms, decode_range={}ms-{}ms, segments={}, decode_frames={}, output_frames={}",
        timeline_plan.effective_duration_ms,
        decode_start_ms,
        decode_end_ms,
        video_segments.len(),
        total_decode_frames,
        total_output_frames
    );
    if project.export.fps != fps {
        log::info!(
            "[EXPORT] Resampling export from source fps {} to requested fps {}",
            project.sources.fps,
            fps
        );
    }

    // Clone configs to avoid borrow issues with project
    let crop = project.export.crop.clone();
    let composition = project.export.composition.clone();
    log::info!(
        "[EXPORT] Composition config: mode={:?}, width={:?}, height={:?}, aspect_ratio={:?}",
        composition.mode,
        composition.width,
        composition.height,
        composition.aspect_ratio
    );
    let padding = dimensions.padding;
    let crop_enabled = dimensions.crop_enabled;
    let video_w = dimensions.video_width;
    let video_h = dimensions.video_height;
    let composition_w = dimensions.composition_width;
    let composition_h = dimensions.composition_height;
    let out_w = dimensions.output_width;
    let out_h = dimensions.output_height;
    let use_manual_composition = dimensions.use_manual_composition;

    if crop_enabled {
        log::info!(
            "[EXPORT] Video crop enabled: {}x{} at ({}, {})",
            video_w,
            video_h,
            crop.x,
            crop.y
        );
    }
    log::info!(
        "[EXPORT] Planned dimensions: video={}x{}, composition={}x{}, output={}x{}, padding={}, manual={}",
        video_w,
        video_h,
        composition_w,
        composition_h,
        out_w,
        out_h,
        padding,
        use_manual_composition
    );

    // Compute export-equivalent video content bounds once.
    // Cursor and pre-rendered text overlays must use the exact same frame bounds
    // as compositor composition to keep preview/export parity.
    let composition_bounds = moonsnap_render::parity::calculate_composition_bounds(
        video_w as f32,
        video_h as f32,
        padding as f32,
        if use_manual_composition {
            Some((composition_w as f32, composition_h as f32))
        } else {
            None
        },
    );
    let video_content_bounds = VideoContentBounds {
        x: composition_bounds.frame_x,
        y: composition_bounds.frame_y,
        width: composition_bounds.frame_width,
        height: composition_bounds.frame_height,
    };

    // Initialize streaming decoders (ONE FFmpeg process each!)
    // Use decode_range which respects segments (first seg start to last seg end).
    // NV12 fast path is disabled for odd source/crop alignment to avoid frame jitter.
    if !use_nv12_decode {
        log::info!(
            "[EXPORT] NV12 fast path disabled for source {}x{} crop=({},{} {}x{} enabled={}); using RGBA decode",
            original_width,
            original_height,
            crop.x,
            crop.y,
            crop.width,
            crop.height,
            crop_enabled
        );
    }
    // Resample to the export fps via an ffmpeg filter when it differs from
    // the source rate, so the decode task reads one source frame per output
    // frame. Segmented decode already bakes `fps={fps}` into its filter graph.
    let source_fps = project.sources.fps.max(1);
    let needs_fps_resample = fps != source_fps;
    let normalize_odd_source_nv12 = use_nv12_decode && force_even_source_crop;
    let mut screen_decoder = StreamDecoder::new(screen_path, decode_start_ms, decode_end_ms)?;
    if normalize_odd_source_nv12 {
        screen_decoder = screen_decoder.with_output_dimensions(video_w, video_h);
        log::info!(
            "[EXPORT] Normalizing odd source during decode: {}x{} -> {}x{} NV12",
            original_width,
            original_height,
            video_w,
            video_h,
        );
    }
    if use_nv12_decode {
        screen_decoder = screen_decoder.with_pixel_format(PixelFormat::Nv12);
    }
    if let Some(plan) = &segmented_video_plan {
        screen_decoder.start_with_inputs(
            plan.input_args.clone(),
            Some(&plan.filter),
            fps as f64,
        )?;
    } else {
        let mut decode_filters = Vec::new();
        if normalize_odd_source_nv12 {
            decode_filters.push(format!("crop={video_w}:{video_h}:0:0"));
        }
        if needs_fps_resample {
            decode_filters.push(format!("fps={}", fps.max(1)));
        }
        if decode_filters.is_empty() {
            screen_decoder.start(screen_path)?;
        } else {
            screen_decoder.start_with_video_filter(
                screen_path,
                &decode_filters.join(","),
                fps as f64,
            )?;
        }
    }

    // Webcam decoder if planned and available.
    let webcam_decoder = if let Some(ref path) = decode_plan.webcam_video_path {
        let webcam_path = Path::new(path);
        let mut decoder = StreamDecoder::new(webcam_path, decode_start_ms, decode_end_ms)?;
        if uses_segmented_video_filter {
            if let Some(plan) = build_segmented_video_decode_plan(
                webcam_path,
                &video_segments,
                fps,
                total_output_frames,
            ) {
                decoder.start_with_inputs(plan.input_args, Some(&plan.filter), fps as f64)?;
            } else {
                decoder.start(webcam_path)?;
            }
        } else if needs_fps_resample {
            decoder.start_with_resample_fps(webcam_path, fps)?;
        } else {
            decoder.start(webcam_path)?;
        }
        Some(decoder)
    } else {
        None
    };

    let has_webcam = webcam_decoder.is_some();

    // Spawn decode task for pipeline parallelism
    // Use total_decode_frames (full range including gaps) for decoding
    let (mut decode_rx, decode_handle) =
        spawn_decode_task(screen_decoder, webcam_decoder, total_decode_frames);

    log::info!(
        "[EXPORT] GPU export (streaming): {}x{} @ {}fps, decode={} frames, output={} frames, webcam={}",
        out_w,
        out_h,
        fps,
        total_decode_frames,
        total_output_frames,
        has_webcam
    );

    // Log scene configuration for debugging
    log::info!(
        "[EXPORT] Scene config: default_mode={:?}, {} segments, webcam.enabled={}, webcam.visibility_segments={}",
        project.scene.default_mode,
        project.scene.segments.len(),
        project.webcam.enabled,
        project.webcam.visibility_segments.len()
    );
    for seg in &project.scene.segments {
        log::info!(
            "[EXPORT]   Scene segment: {}ms-{}ms mode={:?}",
            seg.start_ms,
            seg.end_ms,
            seg.mode
        );
    }

    // Log zoom configuration
    log::info!(
        "[EXPORT] Zoom config: mode={:?}, {} regions",
        project.zoom.mode,
        project.zoom.regions.len()
    );

    emit_job_progress(
        &app,
        &job_id,
        0.05,
        ExportStage::Encoding,
        "Starting encoder...",
    );

    let expected_frame_size = nv12_frame_size(out_w, out_h);
    let rgba_frame_size = (out_w as usize)
        .saturating_mul(out_h as usize)
        .saturating_mul(4);
    log::info!(
        "[EXPORT] GPU NV12 output: {} bytes/frame (RGBA would be {}, {:.1}% less readback/pipe bandwidth)",
        expected_frame_size,
        rgba_frame_size,
        (1.0 - expected_frame_size as f64 / rgba_frame_size.max(1) as f64) * 100.0,
    );

    #[cfg(target_os = "windows")]
    let (native_encoder, mut native_video_path) = match native_export_compatibility(
        &project,
        renderer.backend(),
    ) {
        Ok(()) => {
            let bitrate = export_bitrate(out_w, out_h, fps, project.export.quality);
            let parent = output_path.parent().unwrap_or_else(|| Path::new("."));
            match tempfile::Builder::new()
                .prefix(".moonsnap-native-")
                .suffix(".mp4")
                .tempfile_in(parent)
            {
                Ok(staging_file) => {
                    let staging_path = staging_file.into_temp_path();
                    if let Err(error) = std::fs::remove_file(&staging_path) {
                        log::warn!(
                            "[EXPORT] Failed to prepare native staging path; falling back to FFmpeg NV12: {error}"
                        );
                        (None, None)
                    } else {
                        match NativeSurfaceEncoder::new(
                            renderer.device(),
                            renderer.queue(),
                            &staging_path,
                            out_w,
                            out_h,
                            fps,
                            bitrate,
                        ) {
                            Ok(encoder) => {
                                log::info!(
                                    "[EXPORT] Native zero-copy Media Foundation path active: D3D12 -> D3D11On12 ring -> H.264, bitrate={bitrate}"
                                );
                                (Some(encoder), Some(staging_path))
                            },
                            Err(error) => {
                                log::warn!(
                                    "[EXPORT] Native Media Foundation initialization failed; falling back to FFmpeg NV12: {error}"
                                );
                                (None, None)
                            },
                        }
                    }
                },
                Err(error) => {
                    log::warn!(
                        "[EXPORT] Failed to create native staging file; falling back to FFmpeg NV12: {error}"
                    );
                    (None, None)
                },
            }
        },
        Err(reason) => {
            log::debug!("[EXPORT] Native Media Foundation path unavailable: {reason}");
            (None, None)
        },
    };
    #[cfg(target_os = "windows")]
    let use_native_encoder = native_encoder.is_some();
    #[cfg(not(target_os = "windows"))]
    let use_native_encoder = false;

    let encoder_input_format = RawVideoPixelFormat::Nv12;
    let (mut ffmpeg, encode_tx, recycled_staging_rx, encode_handle) = if use_native_encoder {
        (None, None, None, None)
    } else {
        // FFmpeg fallback takes GPU-converted NV12 from stdin.
        let mut process = start_ffmpeg_encoder(
            &project,
            &output_path,
            out_w,
            out_h,
            fps,
            encoder_input_format,
        )?;
        let stdin = process.stdin.take().ok_or("Failed to get FFmpeg stdin")?;
        let (tx, recycled_rx, handle) =
            spawn_mapped_nv12_encode_task(stdin, out_w, out_h, nv12_padded_bytes_per_row(out_w));
        (Some(process), Some(tx), Some(recycled_rx), Some(handle))
    };

    // Create zoom interpolator
    let zoom_interpolator = ZoomInterpolator::new(&project.zoom);

    // Create scene interpolator for smooth scene transitions
    let scene_interpolator = SceneInterpolator::new(project.scene.segments.clone());

    // Remap captions from source time to timeline time (accounts for deleted segments)
    let timeline_captions =
        remap_captions_to_timeline(&project.caption_segments, &project.timeline);
    if !timeline_captions.is_empty() {
        log::info!(
            "[EXPORT] Captions: {} segments remapped to timeline time",
            timeline_captions.len()
        );
    }

    // Load cursor recording and create interpolator if cursor is visible
    let cursor_interpolator = if project.cursor.visible {
        if let Some(ref cursor_data_path) = project.sources.cursor_data {
            let cursor_path = std::path::Path::new(cursor_data_path);
            if cursor_path.exists() {
                match load_cursor_recording(cursor_path) {
                    Ok(recording) => {
                        log::info!(
                            "[EXPORT] Loaded cursor recording with {} events, {} images",
                            recording.events.len(),
                            recording.cursor_images.len()
                        );
                        // Debug: log cursor shapes for each cursor image
                        for (id, img) in &recording.cursor_images {
                            log::debug!(
                                "[EXPORT] Cursor image '{}': shape={:?}, size={}x{}",
                                id,
                                img.cursor_shape,
                                img.width,
                                img.height
                            );
                        }
                        Some(CursorInterpolator::new(&recording, &project.cursor))
                    },
                    Err(e) => {
                        log::warn!("[EXPORT] Failed to load cursor recording: {}", e);
                        None
                    },
                }
            } else {
                log::debug!("[EXPORT] Cursor data file not found: {}", cursor_data_path);
                None
            }
        } else {
            None
        }
    } else {
        log::debug!("[EXPORT] Cursor rendering disabled in project settings");
        None
    };

    let annotation_overlay_segments =
        build_annotation_overlay_segments(&project.annotations.segments);

    emit_job_progress(
        &app,
        &job_id,
        0.08,
        ExportStage::Encoding,
        "Rendering frames...",
    );

    // Pre-allocate GPU resources reused across all frames (avoids per-frame allocation)
    // Video texture: needs RENDER_ATTACHMENT for NV12 converter writes + COPY_DST for RGBA fallback.
    // view_formats includes Rgba8Unorm so the NV12 converter can write without double-gamma.
    let video_texture = renderer.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("Export Video Frame (reusable)"),
        size: wgpu::Extent3d {
            width: video_w,
            height: video_h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
    });
    // NV12 converter: converts NV12 frames to RGBA on GPU with optional crop
    let nv12_source_width = if normalize_odd_source_nv12 {
        video_w
    } else {
        original_width
    };
    let nv12_source_height = if normalize_odd_source_nv12 {
        video_h
    } else {
        original_height
    };
    let nv12_converter = Nv12Converter::new(
        renderer.device(),
        renderer.queue(),
        nv12_source_width,
        nv12_source_height,
    );
    let output_texture = renderer.create_output_texture(composition_w, composition_h);
    let rgba_to_nv12 = RgbaToNv12Converter::new(
        renderer.device(),
        renderer.queue(),
        &output_texture,
        composition_w,
        composition_h,
    )?;
    // Triple-buffered staging: we read from the buffer submitted 2 iterations
    // ago, giving the GPU two full frame times (~46ms) to finish render + copy.
    // This eliminates the GPU fence wait and leaves only the compact NV12
    // transfer (37.5% of the former RGBA readback size).
    let staging_buffers = [
        rgba_to_nv12.create_staging_buffer(),
        rgba_to_nv12.create_staging_buffer(),
        rgba_to_nv12.create_staging_buffer(),
    ];

    // Build constant cursor layout context shared across all frames.
    let cursor_ctx = CursorLayoutCtx {
        composition_w,
        composition_h,
        crop_enabled,
        crop_x: crop.x,
        crop_y: crop.y,
        crop_width: crop.width,
        crop_height: crop.height,
        original_width,
        original_height,
        video_content_bounds,
        cursor_type: project.cursor.cursor_type,
        cursor_scale: project.cursor.scale,
        cursor_motion_blur: project.cursor.motion_blur.clamp(0.0, 1.0),
        cursor_interpolator: cursor_interpolator.as_ref(),
    };

    // Background config is static for the export job; compute once.
    let background_style =
        BackgroundStyle::from_config(&project.export.background, resource_dir.as_deref());
    log::info!(
        "[EXPORT] Background: type={:?}, padding={}, rounding={}",
        background_style.background_type,
        background_style.padding,
        background_style.rounding
    );
    // Track output frames separately from decoded frames
    let job_runner = ExportJobRunner::new(ExportJobRunnerConfig {
        total_output_frames,
        progress_every_sent_frames: 10,
    });

    let mut render_ctx = ExportRenderLoopContext {
        loop_state: ExportLoopState::new(3, 30),
        compositor: &mut compositor,
        recycled_staging_rx,
        staging_in_encoder: [false; 3],
        readback_tickets: std::array::from_fn(|_| None),
        #[cfg(target_os = "windows")]
        native_encoder,
    };
    let app_ref = &app;
    let project_ref = &project;
    let renderer_ref = &renderer;
    let zoom_interpolator_ref = &zoom_interpolator;
    let scene_interpolator_ref = &scene_interpolator;
    let nv12_converter_ref = &nv12_converter;
    let video_texture_ref = &video_texture;
    let output_texture_ref = &output_texture;
    let rgba_to_nv12_ref = &rgba_to_nv12;
    let staging_buffers_ref = &staging_buffers;
    let background_style_ref = &background_style;
    let timeline_captions_ref = &timeline_captions;
    let prerendered_text_store_ref = &prerendered_text_store;
    let prerendered_annotation_store_ref = &prerendered_annotation_store;
    let cursor_ctx_ref = &cursor_ctx;
    let encode_tx_ref = encode_tx.as_ref();
    let text_segments_ref = &project.text.segments;
    let annotation_overlay_segments_ref = &annotation_overlay_segments;

    // Pipeline with triple-buffered staging (4-stage depth):
    //   1. complete_readback for frame N-2  → ~0ms fence (GPU done 2 iters ago) + data copy
    //   2. GPU render + submit_readback(buf[i]) for frame N
    //   3. Optional CPU fallback + encode frame N-3 → overlaps with GPU render of frame N
    // The readback queue holds up to 2 entries; we only complete the oldest
    // (submitted 2 iterations ago, guaranteed complete). This eliminates the
    // GPU fence wait entirely — readback is pure PCIe data transfer.
    // Two-deep readback queue: _old was submitted 2 iters ago, _new was submitted 1 iter ago

    // Render frames from decode pipeline, send to encode pipeline.
    let cancel_job_id = job_id.clone();
    let item_job_id = job_id.clone();
    let loop_exit = run_export_loop_with_context(
        &mut decode_rx,
        &mut render_ctx,
        move |_| is_export_cancelled(&cancel_job_id),
        |ctx, bundle| {
            let job_id = item_job_id.clone();
            Box::pin(async move {
        let loop_state = &mut ctx.loop_state;
        let app = app_ref;
        let project = project_ref;
        let renderer = renderer_ref;
        let compositor = &mut *ctx.compositor;
        let zoom_interpolator = zoom_interpolator_ref;
        let scene_interpolator = scene_interpolator_ref;
        let nv12_converter = nv12_converter_ref;
        let video_texture = video_texture_ref;
        let output_texture = output_texture_ref;
        let rgba_to_nv12 = rgba_to_nv12_ref;
        let staging_buffers = staging_buffers_ref;
        let background_style = background_style_ref;
        let timeline_captions = timeline_captions_ref;
        let prerendered_text_store = prerendered_text_store_ref;
        let prerendered_annotation_store = prerendered_annotation_store_ref;
        let cursor_ctx = cursor_ctx_ref;
        let encode_tx = encode_tx_ref;
        let staging_in_encoder = &mut ctx.staging_in_encoder;
        let readback_tickets = &mut ctx.readback_tickets;
        #[cfg(target_os = "windows")]
        let using_native_encoder = ctx.native_encoder.is_some();
        #[cfg(not(target_os = "windows"))]
        let using_native_encoder = false;
        loop_state
            .timing
            .add_decode_us(loop_state.t_decode_start.elapsed().as_micros() as u64);

        // === Complete readback for frame N-2 (submitted 2 iterations ago) ===
        // With triple-buffered staging, the oldest entry was submitted ~46ms ago.
        // The GPU is guaranteed to be done - readback is pure PCIe data transfer
        // with zero fence wait. Runs BEFORE any new GPU submissions so poll(Wait)
        // doesn't block on freshly-enqueued work.
        let t_readback_start = std::time::Instant::now();
        if !using_native_encoder
            && loop_state
                .promote_oldest_readback_to_pending_frame(|staging_buf_idx| {
                    let ticket = readback_tickets[staging_buf_idx]
                        .take()
                        .ok_or_else(|| {
                            format!("Missing NV12 readback ticket for buffer {staging_buf_idx}")
                        });
                    async move {
                        match ticket {
                            Ok(ticket) => rgba_to_nv12
                                .map_readback(&staging_buffers[staging_buf_idx], ticket)
                                .await
                                .map(|()| staging_buf_idx),
                            Err(error) => Err(error),
                        }
                    }
                })
                .await
        {
            loop_state
                .timing
                .add_readback_us(t_readback_start.elapsed().as_micros() as u64);
        }
        let t_cpu_start = std::time::Instant::now();

        let current_webcam_frame = bundle.webcam_frame;
        let decoded_source_time_ms = decode_start_ms.saturating_add(bundle.screen_frame.timestamp_ms);
        let (source_time_ms, relative_time_ms, should_skip_frame) = if uses_segmented_video_filter {
            let relative_time_ms = timeline_time_ms_for_output_frame(loop_state.output_frame_count, fps);
            let source_time_ms = project
                .timeline
                .timeline_to_source(relative_time_ms)
                .unwrap_or(decoded_source_time_ms);
            (source_time_ms, relative_time_ms, false)
        } else {
            let frame_timeline = build_frame_timeline_context(
                decoded_source_time_ms,
                loop_state.output_frame_count,
                fps,
                &project.timeline,
                has_segments,
            );
            (
                frame_timeline.source_time_ms,
                frame_timeline.relative_time_ms,
                frame_timeline.should_skip,
            )
        };

        // Skip decoded frames that fall in deleted regions.
        if should_skip_frame {
            loop_state
                .timing
                .add_cpu_us(t_cpu_start.elapsed().as_micros() as u64);
            if let Some(prev) = loop_state.pending_frame.take() {
                let t_encode_start = std::time::Instant::now();
                let sent_count = prev.output_frame_idx + 1;
                let encode_tx = encode_tx.ok_or_else(|| {
                    "FFmpeg encode channel missing while draining a pending frame".to_string()
                })?;
                send_mapped_nv12_frame(prev, staging_buffers, encode_tx, staging_in_encoder).await?;
                loop_state
                    .timing
                    .add_encode_us(t_encode_start.elapsed().as_micros() as u64);

                job_runner.on_frame_sent(sent_count, |progress| {
                    emit_job_progress(
                        app,
                        &job_id,
                        progress.stage_progress,
                        ExportStage::Encoding,
                        &format!("Rendering: {}%", progress.percent),
                    );
                });
            }
            loop_state.t_decode_start = std::time::Instant::now();
            return Ok(ExportLoopDirective::Continue);
        }

        // Use output frame index for user-defined timeline effects (zoom, scene, text, captions).
        // Why: when kept segment lengths are not exact frame multiples, source->timeline mapping
        // can be ahead/behind encoded frame pacing by up to ~1 frame per cut boundary.
        // Frame-index timing stays locked to what is actually encoded.
        // Use source_time_ms for recorded data (cursor position).
        let zoom_scale_for_cursor = zoom_interpolator.get_zoom_at(relative_time_ms).scale;
        let frame_scene = build_frame_scene_context(
            relative_time_ms,
            source_time_ms,
            zoom_interpolator,
            scene_interpolator,
            |source_time_ms| {
                cursor_ctx.cursor_interpolator.map(|interp| {
                    let cursor = interp.get_cursor_at(source_time_ms, zoom_scale_for_cursor);
                    (cursor.x as f64, cursor.y as f64)
                })
            },
            |timeline_time_ms| is_webcam_visible_at(project, timeline_time_ms),
        );
        let zoom_state = frame_scene.zoom_state;
        let interpolated_scene = frame_scene.interpolated_scene;
        let webcam_visible = frame_scene.webcam_visible;
        let camera_only_opacity = frame_scene.camera_only_opacity;
        let regular_camera_opacity = frame_scene.regular_camera_opacity;
        let is_in_camera_only_transition = frame_scene.in_camera_only_transition;

        // Apply source normalization BEFORE composition:
        // - With user crop: RGBA path crops on CPU (NV12 crop happens in converter).
        // - Without user crop: odd-sized RGBA sources are cropped to even export source size.
        let prepared_frame = prepare_base_screen_frame(PrepareFrameRequest {
            screen_frame: bundle.screen_frame,
            crop_enabled,
            crop: CropRectPlan {
                x: crop.x,
                y: crop.y,
                width: crop.width,
                height: crop.height,
            },
            force_even_source_crop,
            video_width: video_w,
            video_height: video_h,
            camera_only_opacity,
            has_webcam_frame: current_webcam_frame.is_some(),
        });
        let screen_frame = prepared_frame.screen_frame;
        let frame_path = prepared_frame.frame_path;
        let is_nv12 = prepared_frame.is_nv12;
        let use_nv12_gpu_path = prepared_frame.use_nv12_gpu_path;

        // Log first few frames for debugging
        if should_log_frame_debug(loop_state.output_frame_count, relative_time_ms) {
            log::debug!(
                "[EXPORT] Frame {}: timeline={}ms, source={}ms, scene_mode={:?}, transition_progress={:.2}",
                loop_state.output_frame_count,
                relative_time_ms,
                source_time_ms,
                interpolated_scene.scene_mode,
                interpolated_scene.transition_progress
            );
        }

        // Log transition state for debugging
        if should_log_camera_transition_debug(
            loop_state.output_frame_count,
            is_in_camera_only_transition,
        ) {
            log::debug!(
                "[EXPORT] Frame {}: cameraOnly transition - camera_only_opacity={:.2}, regular_camera_opacity={:.2}, screen_blur={:.2}",
                loop_state.output_frame_count, camera_only_opacity, regular_camera_opacity, interpolated_scene.screen_blur
            );
        }

        // Build the frame to render with proper blending.
        // NV12 fast path: for the common case (no camera-only transition), we skip
        // CPU frame manipulation entirely — the NV12 converter writes directly to GPU.
        // Camera-only transitions need RGBA for CPU blending (rare, ~1s per transition).
        // Run NV12→RGBA GPU conversion NOW, before screen_frame is moved.
        // This writes RGBA into video_texture; the compositor reads it later.
        if use_nv12_gpu_path {
            let gpu_crop = prepared_frame.nv12_gpu_crop.map(|c| CropRect {
                x: c.x,
                y: c.y,
                width: c.width,
                height: c.height,
            });
            nv12_converter.convert(&screen_frame.data, video_texture, gpu_crop)?;
        }

        let render_plan = plan_frame_render(
            interpolated_scene.scene_mode,
            frame_path,
            webcam_visible,
            regular_camera_opacity,
        );
        let composition = build_frame_composition(FrameCompositionRequest {
            project,
            render_plan,
            screen_frame,
            webcam_frame: current_webcam_frame.as_ref(),
            is_nv12,
            use_nv12_gpu_path,
            camera_only_opacity,
            zoom_state,
            crop_enabled,
            crop: CropRectPlan {
                x: crop.x,
                y: crop.y,
                width: crop.width,
                height: crop.height,
            },
            video_width: video_w,
            video_height: video_h,
            composition_width: composition_w,
            composition_height: composition_h,
        });
        let frame_to_render = composition.frame_to_render;
        let webcam_overlay = composition.webcam_overlay;
        let zoom_motion_blur = calculate_zoom_motion_blur(
            zoom_interpolator.get_zoom_at(relative_time_ms.saturating_sub(ZOOM_MOTION_BLUR_WINDOW_MS)),
            zoom_state,
            zoom_interpolator.get_zoom_at(relative_time_ms.saturating_add(ZOOM_MOTION_BLUR_WINDOW_MS)),
            zoom_interpolator.motion_blur_at(relative_time_ms),
        );

        let overlay_plan = build_frame_overlay_plan(FrameOverlayRequest {
            relative_time_ms,
            composition_width: composition_w,
            composition_height: composition_h,
            use_manual_composition,
            zoom_state,
            zoom_motion_blur,
            webcam_overlay,
            background_style,
            timeline_captions,
            caption_settings: &project.captions,
        });
        let render_options = overlay_plan.render_options;
        let frame_time_secs = overlay_plan.frame_time_secs;
        let prepared_captions = overlay_plan.prepared_captions;

        // Get GPU-ready overlay quads for this frame. Text and annotations are
        // separate logical layers, both normalized to the full composition and
        // both transformed by the active zoom state.
        let text_overlay_quads = {
            let store = prerendered_text_store.lock();
            build_frame_text_overlay_quads(
                &store,
                FrameTextOverlayRequest {
                    frame_time_secs,
                    text_segments: text_segments_ref,
                    composition_width: composition_w,
                    composition_height: composition_h,
                    video_frame_x: 0,
                    video_frame_y: 0,
                    video_frame_width: composition_w,
                    video_frame_height: composition_h,
                    zoom_state,
                    scale_with_zoom: true,
                },
            )
        };
        let annotation_overlay_quads = {
            let store = prerendered_annotation_store.lock();
            build_frame_text_overlay_quads(
                &store,
                FrameTextOverlayRequest {
                    frame_time_secs,
                    text_segments: annotation_overlay_segments_ref,
                    composition_width: composition_w,
                    composition_height: composition_h,
                    video_frame_x: 0,
                    video_frame_y: 0,
                    video_frame_width: composition_w,
                    video_frame_height: composition_h,
                    zoom_state,
                    scale_with_zoom: true,
                },
            )
        };
        if loop_state.output_frame_count < 3 || loop_state.output_frame_count % fps == 0 {
            log_text_overlay_quad_trace(
                "text",
                &text_overlay_quads,
                composition_w,
                composition_h,
                loop_state.output_frame_count,
                frame_time_secs,
                zoom_state.scale,
            );
            log_text_overlay_quad_trace(
                "annotation",
                &annotation_overlay_quads,
                composition_w,
                composition_h,
                loop_state.output_frame_count,
                frame_time_secs,
                zoom_state.scale,
            );
        }
        let cursor_overlay_plan = if let Some(cursor_interp) = cursor_ctx.cursor_interpolator {
            let cursor_overlay_ctx = CursorOverlayContext {
                composition_w: cursor_ctx.composition_w,
                composition_h: cursor_ctx.composition_h,
                crop_enabled: cursor_ctx.crop_enabled,
                crop_x: cursor_ctx.crop_x,
                crop_y: cursor_ctx.crop_y,
                crop_width: cursor_ctx.crop_width,
                crop_height: cursor_ctx.crop_height,
                original_width: cursor_ctx.original_width,
                original_height: cursor_ctx.original_height,
                video_bounds: cursor_ctx.video_content_bounds,
                cursor_type: cursor_ctx.cursor_type,
                cursor_scale: cursor_ctx.cursor_scale,
                cursor_motion_blur: cursor_ctx.cursor_motion_blur,
            };
            let cursor = cursor_interp.get_cursor_at(source_time_ms, zoom_scale_for_cursor);
            plan_cursor_overlay_pipeline(
                &cursor_overlay_ctx,
                CursorOverlayFrameRequest {
                    camera_only_opacity,
                    zoom_state,
                    sample: CursorFrameSample {
                        x: cursor.x,
                        y: cursor.y,
                        velocity_x: cursor.velocity_x,
                        velocity_y: cursor.velocity_y,
                        opacity: cursor.opacity,
                        scale: cursor.scale,
                        cursor_id: cursor.cursor_id.as_deref(),
                        cursor_shape: cursor.cursor_shape,
                    },
                    fallback_shape: WindowsCursorShape::Arrow,
                },
                |shape, target_height| {
                    get_svg_cursor(shape, target_height).map(|svg_cursor| {
                        super::cursor::DecodedCursorImage {
                            width: svg_cursor.width,
                            height: svg_cursor.height,
                            hotspot_x: svg_cursor.hotspot_x,
                            hotspot_y: svg_cursor.hotspot_y,
                            data: svg_cursor.data,
                        }
                    })
                },
                |cursor_id| cursor_interp.get_cursor_image(cursor_id),
            )
        } else {
            moonsnap_export::cursor_overlay::CursorOverlayPipelinePlan {
                gpu_overlay: None,
                skip_cpu_composite: true,
            }
        };

        // === GPU submit phase (non-blocking) ===
        loop_state
            .timing
            .add_cpu_us(t_cpu_start.elapsed().as_micros() as u64);
        let t_gpu_start = std::time::Instant::now();

        // Composite: base frame (background, video, webcam) + captions (glyphon)
        // NV12 path: video_texture was already populated by nv12_converter above.
        // RGBA path: compositor uploads frame_to_render into video_texture.
        compositor
            .composite_with_text_into(
                renderer,
                video_texture,
                frame_to_render.as_ref(),
                output_texture,
                &render_options,
                relative_time_ms as f32,
                &prepared_captions,
            )
            .await;

        // Render pre-rendered text overlays on GPU (after video/captions, before readback)
        compositor.render_text_overlays(output_texture, &text_overlay_quads);
        compositor.render_annotation_overlays(output_texture, &annotation_overlay_quads);

        if let Some(ref cursor_overlay) = cursor_overlay_plan.gpu_overlay {
            compositor.render_cursor_overlay(output_texture, cursor_overlay);
        }

        loop_state
            .timing
            .add_gpu_us(t_gpu_start.elapsed().as_micros() as u64);

        #[cfg(target_os = "windows")]
        if let Some(native_encoder) = ctx.native_encoder.as_mut() {
            let t_encode_start = std::time::Instant::now();
            native_encoder
                .submit_frame(output_texture, loop_state.output_frame_count, fps)
                .map_err(|error| format!("{NATIVE_ENCODER_FAILURE_PREFIX}: {error}"))?;
            loop_state
                .timing
                .add_encode_us(t_encode_start.elapsed().as_micros() as u64);
            let sent_count = loop_state.output_frame_count + 1;
            job_runner.on_frame_sent(sent_count, |progress| {
                emit_job_progress(
                    app,
                    &job_id,
                    progress.stage_progress,
                    ExportStage::Encoding,
                    &format!("Rendering: {}%", progress.percent),
                );
            });
        }

        if !using_native_encoder {

        // A staging buffer remains mapped until the encoder has written it.
        // Await reuse only when the three-frame ring actually catches up.
        let t_readback_submit_start = std::time::Instant::now();
        let recycled_staging_rx = ctx.recycled_staging_rx.as_mut().ok_or_else(|| {
            "FFmpeg staging recycle channel is unavailable".to_string()
        })?;
        wait_for_staging_buffer(
            loop_state.buf_idx,
            recycled_staging_rx,
            staging_in_encoder,
        )
        .await?;

        // Submit readback copy command (non-blocking — GPU will execute asynchronously)
        let readback_ticket =
            rgba_to_nv12.submit_readback(&staging_buffers[loop_state.buf_idx]);
        readback_tickets[loop_state.buf_idx] = Some(readback_ticket);
        loop_state
            .timing
            .add_readback_us(t_readback_submit_start.elapsed().as_micros() as u64);

        // Send frame N-2 to the encoder without copying its mapped bytes.
        if let Some(prev) = loop_state.pending_frame.take() {
            let t_encode_start = std::time::Instant::now();
            let sent_count = prev.output_frame_idx + 1;
            let encode_tx = encode_tx
                .ok_or_else(|| "FFmpeg encode channel is unavailable".to_string())?;
            send_mapped_nv12_frame(prev, staging_buffers, encode_tx, staging_in_encoder).await?;
            loop_state
                .timing
                .add_encode_us(t_encode_start.elapsed().as_micros() as u64);

            // Progress update (every 10 frames, based on frames sent to encoder)
            job_runner.on_frame_sent(sent_count, |progress| {
                emit_job_progress(
                    app,
                    &job_id,
                    progress.stage_progress,
                    ExportStage::Encoding,
                    &format!("Rendering: {}%", progress.percent),
                );
            });
        }

        // Shift readback queue: new → old, current frame → new
        loop_state.enqueue_submitted_readback(
            cursor_overlay_plan.skip_cpu_composite,
            camera_only_opacity,
            source_time_ms,
            zoom_state,
        );
        }

        loop_state.output_frame_count += 1;
        if let Some(summary) = loop_state.timing.finish_frame() {
            log_export_timing_window(summary, fps);
        }

        // Check if we've read back enough frames
        if matches!(
            job_runner.loop_control(loop_state.output_frame_count, false),
            LoopControl::StopTargetReached
        ) {
            return Ok(ExportLoopDirective::Stop);
        }

        // Reset decode timer for next iteration's recv() wait
        loop_state.t_decode_start = std::time::Instant::now();
        Ok(ExportLoopDirective::Continue)
            })
        },
    )
    .await?;
    if matches!(loop_exit, ExportLoopExit::Cancelled) {
        log::info!("[EXPORT] Export cancelled by user");
    }

    // Drain pipeline: up to 3 mapped frames may still be in-flight.
    let ExportRenderLoopContext {
        loop_state,
        staging_in_encoder,
        readback_tickets,
        ..
    } = &mut render_ctx;
    if !use_native_encoder && job_runner.should_drain_after_loop(is_export_cancelled(&job_id)) {
        let rgba_to_nv12_ref = &rgba_to_nv12;
        let staging_buffers_ref = &staging_buffers;
        let drain_work = loop_state
            .collect_drain_frame_work(|staging_buf_idx| {
                let ticket = readback_tickets[staging_buf_idx].take().ok_or_else(|| {
                    format!("Missing NV12 readback ticket for buffer {staging_buf_idx}")
                });
                async move {
                    match ticket {
                        Ok(ticket) => rgba_to_nv12_ref
                            .map_readback(&staging_buffers_ref[staging_buf_idx], ticket)
                            .await
                            .map(|()| staging_buf_idx),
                        Err(error) => Err(error),
                    }
                }
            })
            .await;
        for pending in drain_work {
            let encode_tx = encode_tx
                .as_ref()
                .ok_or_else(|| "FFmpeg encode channel is unavailable during drain".to_string())?;
            send_mapped_nv12_frame(pending, &staging_buffers, encode_tx, staging_in_encoder)
                .await?;
        }
    }

    let rendered_frames = loop_state.output_frame_count;
    let dropped_frames = total_output_frames.saturating_sub(rendered_frames);
    if dropped_frames > 0 && !is_export_cancelled(&job_id) {
        log::warn!(
            "[EXPORT_TIMING_SLOW] stage=output_shortfall dropped_frames={} rendered_frames={} target_frames={}",
            dropped_frames,
            rendered_frames,
            total_output_frames
        );
    }

    // Check if export was cancelled
    let was_cancelled = is_export_cancelled(&job_id);

    #[cfg(target_os = "windows")]
    let mut native_encoder = render_ctx.native_encoder.take();
    drop(render_ctx);

    // Signal end of render loop and wait for encode to finish
    drop(encode_tx);

    if was_cancelled {
        #[cfg(target_os = "windows")]
        if let Some(encoder) = native_encoder.take() {
            drop(decode_rx);
            if let Err(error) = encoder.finish() {
                log::warn!("[EXPORT] Native encoder issue during cancel: {error}");
            }
            match decode_handle.await {
                Ok(Ok(())) => {},
                Ok(Err(error)) => log::warn!("[EXPORT] Decode issue during cancel: {error}"),
                Err(error) => log::warn!("[EXPORT] Decode task join issue during cancel: {error}"),
            }
            emit_job_progress(
                &app,
                &job_id,
                0.0,
                ExportStage::Complete,
                "Export cancelled",
            );
            return Err("Export cancelled by user".to_string());
        }

        // Wait for pipeline tasks to complete
        drop(decode_rx);
        let encode_handle = encode_handle
            .ok_or_else(|| "FFmpeg encode task is unavailable during cancel".to_string())?;
        let ffmpeg = ffmpeg
            .as_mut()
            .ok_or_else(|| "FFmpeg process is unavailable during cancel".to_string())?;
        let cancelled_summary =
            finalize_cancelled_export(decode_handle, encode_handle, ffmpeg, &output_path).await;
        for warning in cancelled_summary.pipeline_warnings {
            log::warn!(
                "[EXPORT] {} task issue during cancel: {}",
                warning.stage,
                warning.message
            );
        }

        if cancelled_summary.removed_partial_output {
            log::info!("[EXPORT] Deleted partial output file: {:?}", output_path);
        }

        emit_job_progress(
            &app,
            &job_id,
            0.0,
            ExportStage::Complete,
            "Export cancelled",
        );

        return Err("Export cancelled by user".to_string());
    }

    emit_job_progress(
        &app,
        &job_id,
        FINALIZING_PROGRESS,
        ExportStage::Finalizing,
        "Finalizing...",
    );

    #[cfg(target_os = "windows")]
    let file_size_bytes = if let Some(encoder) = native_encoder.take() {
        encoder
            .finish()
            .map_err(|error| format!("{NATIVE_ENCODER_FAILURE_PREFIX}: {error}"))?;
        drop(decode_rx);
        match decode_handle.await {
            Ok(Ok(())) => {},
            Ok(Err(error)) => log::warn!("[EXPORT] Decode task issue: {error}"),
            Err(error) => log::warn!("[EXPORT] Decode task join issue: {error}"),
        }
        let native_video_path = native_video_path.take().ok_or_else(|| {
            format!("{NATIVE_ENCODER_FAILURE_PREFIX}: native staging path is unavailable")
        })?;
        let muxed = mux_native_video_with_audio(&project, &native_video_path, &output_path)
            .map_err(|error| format!("{NATIVE_ENCODER_FAILURE_PREFIX}: {error}"))?;
        if !muxed {
            if let Err(error) = std::fs::remove_file(&output_path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    return Err(format!(
                        "{NATIVE_ENCODER_FAILURE_PREFIX}: failed to replace existing output: {error}"
                    ));
                }
            }
            native_video_path.persist(&output_path).map_err(|error| {
                format!(
                    "{NATIVE_ENCODER_FAILURE_PREFIX}: failed to promote native output: {}",
                    error.error
                )
            })?;
        }
        std::fs::metadata(&output_path)
            .map_err(|error| format!("Failed to inspect native export output: {error}"))?
            .len()
    } else {
        finalize_ffmpeg_export(
            decode_rx,
            decode_handle,
            encode_handle,
            ffmpeg.as_mut(),
            &output_path,
        )
        .await?
    };
    #[cfg(not(target_os = "windows"))]
    let file_size_bytes = finalize_ffmpeg_export(
        decode_rx,
        decode_handle,
        encode_handle,
        ffmpeg.as_mut(),
        &output_path,
    )
    .await?;

    let output_timing = match probe_and_validate_encoded_output(
        &output_path,
        total_output_frames,
        fps,
    ) {
        Ok(timing) => timing,
        Err(error) => {
            log::error!(
                "[EXPORT] Rejecting incomplete output: {error}; planned_frames={total_output_frames}, fps={fps}"
            );
            if let Err(remove_error) = std::fs::remove_file(&output_path) {
                log::warn!(
                    "[EXPORT] Failed to remove invalid output '{}': {remove_error}",
                    output_path.display()
                );
            }
            return Err(format!("{EXPORT_OUTPUT_VALIDATION_ERROR_PREFIX}{error}"));
        },
    };

    log::info!(
        "[EXPORT] Validated output timing: video={:.3}s audio={:?} frames={:?}",
        output_timing.video_duration_secs,
        output_timing.audio_duration_secs,
        output_timing.video_frames
    );

    emit_job_progress(
        &app,
        &job_id,
        1.0,
        ExportStage::Complete,
        "Export complete!",
    );

    log::info!(
        "[EXPORT] Complete in {:.1}s: {} bytes",
        start_time.elapsed().as_secs_f32(),
        file_size_bytes
    );

    Ok(ExportResult {
        output_path: output_path.to_string_lossy().into_owned(),
        duration_secs: output_timing.video_duration_secs,
        file_size_bytes,
        format: project.export.format,
    })
}
