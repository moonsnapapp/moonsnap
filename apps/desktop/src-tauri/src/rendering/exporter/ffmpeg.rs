//! FFmpeg encoder setup and helpers.

use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};

use moonsnap_domain::video_export::{ExportProgress, ExportStage};
use moonsnap_export::encoder_selection::select_encoder_with_probe;
use moonsnap_export::ffmpeg_plan::{
    build_encoder_args, build_video_copy_audio_mux_args, collect_source_audio_segments,
    prepare_audio_input_request, AudioInputBuildRequest, EncoderArgsBuildRequest,
    RawVideoPixelFormat, VideoCopyAudioMuxArgsBuildRequest,
};
use moonsnap_export::temp_file::stage_embedded_temp_file;
use tauri::{AppHandle, Emitter};

use moonsnap_domain::video_project::{ExportFormat, VideoProject};

const TYPEWRITER_LOOP_AUDIO_BYTES: &[u8] =
    include_bytes!("../../../../public/sounds/fast_typing_loop_001.wav");
const TYPEWRITER_LOOP_AUDIO_FILE_NAME: &str = "moonsnap_fast_typing_loop_001.wav";

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EncodedOutputTiming {
    pub video_duration_secs: f64,
    pub audio_duration_secs: Option<f64>,
    pub video_frames: Option<u32>,
}

fn parse_ffprobe_duration(value: &serde_json::Value) -> Option<f64> {
    value
        .as_str()?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

fn parse_ffprobe_frame_count(value: &serde_json::Value) -> Option<u32> {
    value.as_str()?.parse::<u32>().ok()
}

pub fn parse_encoded_output_timing(
    json: &serde_json::Value,
) -> Result<EncodedOutputTiming, String> {
    let streams = json["streams"]
        .as_array()
        .ok_or_else(|| "ffprobe returned no stream list".to_string())?;
    let video = streams
        .iter()
        .find(|stream| stream["codec_type"].as_str() == Some("video"))
        .ok_or_else(|| "encoded output has no video stream".to_string())?;
    let audio = streams
        .iter()
        .find(|stream| stream["codec_type"].as_str() == Some("audio"));

    let video_duration_secs = parse_ffprobe_duration(&video["duration"])
        .or_else(|| parse_ffprobe_duration(&json["format"]["duration"]))
        .ok_or_else(|| "encoded output has no measurable video duration".to_string())?;

    Ok(EncodedOutputTiming {
        video_duration_secs,
        audio_duration_secs: audio.and_then(|stream| parse_ffprobe_duration(&stream["duration"])),
        video_frames: parse_ffprobe_frame_count(&video["nb_read_frames"])
            .or_else(|| parse_ffprobe_frame_count(&video["nb_frames"])),
    })
}

pub fn validate_encoded_output_timing(
    timing: EncodedOutputTiming,
    expected_frames: u32,
    fps: u32,
) -> Result<(), String> {
    let fps = fps.max(1);
    let expected_video_duration = expected_frames as f64 / fps as f64;
    // Allow two video frames plus container/audio packet rounding. Anything larger is
    // a real timeline mismatch, not ordinary muxer precision.
    let tolerance_secs = (2.0 / fps as f64).max(0.1);
    let video_delta = (timing.video_duration_secs - expected_video_duration).abs();

    if video_delta > tolerance_secs {
        return Err(format!(
            "video duration {:.3}s differs from planned {:.3}s by {:.3}s",
            timing.video_duration_secs, expected_video_duration, video_delta
        ));
    }

    if let Some(actual_frames) = timing.video_frames {
        let frame_delta = actual_frames.abs_diff(expected_frames);
        if frame_delta > 1 {
            return Err(format!(
                "video contains {actual_frames} frames but {expected_frames} were planned"
            ));
        }
    }

    if let Some(audio_duration_secs) = timing.audio_duration_secs {
        let av_delta = (audio_duration_secs - timing.video_duration_secs).abs();
        if av_delta > tolerance_secs {
            return Err(format!(
                "audio/video durations differ by {:.3}s (video {:.3}s, audio {:.3}s)",
                av_delta, timing.video_duration_secs, audio_duration_secs
            ));
        }
    }

    Ok(())
}

pub fn probe_and_validate_encoded_output(
    output_path: &Path,
    expected_frames: u32,
    fps: u32,
) -> Result<EncodedOutputTiming, String> {
    let ffprobe_path = moonsnap_media::ffmpeg::find_ffprobe()
        .ok_or_else(|| "FFprobe not found for export validation".to_string())?;
    let output = moonsnap_media::ffmpeg::create_hidden_command(&ffprobe_path)
        .args([
            "-v",
            "error",
            "-count_frames",
            "-show_entries",
            "stream=codec_type,duration,nb_frames,nb_read_frames:format=duration",
            "-of",
            "json",
        ])
        .arg(output_path)
        .output()
        .map_err(|e| format!("Failed to run FFprobe on encoded output: {e}"))?;

    if !output.status.success() {
        return Err(format!(
            "FFprobe failed for encoded output: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("Failed to parse encoded output metadata: {e}"))?;
    let timing = parse_encoded_output_timing(&json)?;
    validate_encoded_output_timing(timing, expected_frames, fps)?;
    Ok(timing)
}

fn ensure_typewriter_loop_sound_file() -> Result<PathBuf, String> {
    stage_embedded_temp_file(TYPEWRITER_LOOP_AUDIO_FILE_NAME, TYPEWRITER_LOOP_AUDIO_BYTES)
}

fn prepare_export_audio_input_request(
    project: &VideoProject,
    start_input_index: usize,
) -> Result<AudioInputBuildRequest, String> {
    prepare_audio_input_request(project, start_input_index, || {
        Ok(ensure_typewriter_loop_sound_file()?
            .to_string_lossy()
            .to_string())
    })
}

/// Add the project's shared audio mix to a native-encoded video without re-encoding video.
/// Returns `false` when the project is silent and no mux is needed.
pub fn mux_native_video_with_audio(
    project: &VideoProject,
    native_video_path: &Path,
    output_path: &Path,
) -> Result<bool, String> {
    let ffmpeg_path = moonsnap_media::ffmpeg::find_ffmpeg().ok_or("FFmpeg not found")?;
    let audio_input_request = prepare_export_audio_input_request(project, 1)?;
    let Some(args) = build_video_copy_audio_mux_args(&VideoCopyAudioMuxArgsBuildRequest {
        video_input_path: native_video_path.to_string_lossy().into_owned(),
        output_path: output_path.to_string_lossy().into_owned(),
        audio_input_request,
        source_audio_segments: collect_source_audio_segments(project),
    })?
    else {
        return Ok(false);
    };

    log::info!(
        "[EXPORT] Native audio mux (video stream copy): ffmpeg {}",
        args.join(" ")
    );
    let output = moonsnap_media::ffmpeg::create_hidden_command(&ffmpeg_path)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("Failed to start FFmpeg audio mux: {error}"))?;

    if !output.status.success() {
        return Err(format!(
            "FFmpeg audio mux failed with status {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(true)
}

/// Start FFmpeg process for encoding raw stdin frames.
pub fn start_ffmpeg_encoder(
    project: &VideoProject,
    output_path: &Path,
    width: u32,
    height: u32,
    fps: u32,
    input_pixel_format: RawVideoPixelFormat,
) -> Result<Child, String> {
    let ffmpeg_path = moonsnap_media::ffmpeg::find_ffmpeg().ok_or("FFmpeg not found")?;

    // Track audio inputs for filter graph. Input 0 is always video (stdin).
    let audio_input_request = prepare_export_audio_input_request(project, 1)?;
    let mp4_encoder_config = if matches!(project.export.format, ExportFormat::Mp4) {
        let prefer_hardware = project.export.prefer_hardware_encoding.unwrap_or(false);
        let encoder_config = select_encoder_with_probe(
            &ffmpeg_path,
            project.export.quality,
            prefer_hardware,
            moonsnap_export::ffmpeg_plan::quality_to_crf(project.export.quality),
        );
        log::info!(
            "[EXPORT] Encoder: {} (preset: {}, {}: {})",
            encoder_config.codec,
            encoder_config.preset,
            encoder_config.quality_param,
            encoder_config.quality_value
        );
        Some(encoder_config)
    } else {
        None
    };

    let args = build_encoder_args(&EncoderArgsBuildRequest {
        width,
        height,
        fps,
        output_path: output_path.to_string_lossy().into_owned(),
        format: project.export.format,
        quality: project.export.quality,
        input_pixel_format,
        mp4_encoder_config,
        audio_input_request,
        source_audio_segments: collect_source_audio_segments(project),
    })?;

    log::info!("[EXPORT] FFmpeg encoder: ffmpeg {}", args.join(" "));

    moonsnap_media::ffmpeg::create_hidden_command(&ffmpeg_path)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to start FFmpeg: {}", e))
}

/// Emit export progress event to frontend.
pub fn emit_progress(
    app: &AppHandle,
    job_id: &str,
    progress: f32,
    stage: ExportStage,
    message: &str,
) {
    let _ = app.emit(
        "export-progress",
        ExportProgress {
            job_id: job_id.to_string(),
            progress,
            stage,
            message: message.to_string(),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_frame_accurate_audio_video_timing() {
        let timing = EncodedOutputTiming {
            video_duration_secs: 37.4,
            audio_duration_secs: Some(37.35),
            video_frames: Some(1_122),
        };

        assert!(validate_encoded_output_timing(timing, 1_122, 30).is_ok());
    }

    #[test]
    fn rejects_the_observed_short_video_long_audio_regression() {
        let timing = EncodedOutputTiming {
            video_duration_secs: 31.166_667,
            audio_duration_secs: Some(37.35),
            video_frames: Some(935),
        };

        let error = validate_encoded_output_timing(timing, 1_121, 30).unwrap_err();
        assert!(error.contains("video duration"));
        assert!(error.contains("planned"));
    }

    #[test]
    fn rejects_audio_video_duration_divergence_even_when_video_matches_plan() {
        let timing = EncodedOutputTiming {
            video_duration_secs: 10.0,
            audio_duration_secs: Some(10.5),
            video_frames: Some(300),
        };

        let error = validate_encoded_output_timing(timing, 300, 30).unwrap_err();
        assert!(error.contains("audio/video durations differ"));
    }

    #[test]
    fn parses_stream_specific_durations_instead_of_masking_with_container_duration() {
        let json = serde_json::json!({
            "streams": [
                {"codec_type": "video", "duration": "52.000000", "nb_frames": "1560"},
                {"codec_type": "audio", "duration": "62.397000"}
            ],
            "format": {"duration": "62.397000"}
        });

        let timing = parse_encoded_output_timing(&json).unwrap();
        assert_eq!(timing.video_duration_secs, 52.0);
        assert_eq!(timing.audio_duration_secs, Some(62.397));
        assert_eq!(timing.video_frames, Some(1_560));
    }
}
