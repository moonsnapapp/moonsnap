//! FFmpeg argument planning helpers for export pipelines.

use moonsnap_media::ffmpeg::{find_ffprobe, video_has_audio_stream};
use moonsnap_project_types::video_project::{ExportFormat, TextAnimation, VideoProject};

use crate::encoder_selection::{EncoderConfig, EncoderType};

const TYPEWRITER_SOUND_MIN_TAIL_TRIM_SECS: f64 = 0.10;
const EXPORT_AUDIO_SAMPLE_RATE: u32 = 48_000;

fn normalize_audio_segment_filter(filter: &mut String) {
    filter.push_str(&format!(
        ",aresample={}:async=1:first_pts=0,aformat=sample_fmts=fltp:sample_rates={}:channel_layouts=stereo",
        EXPORT_AUDIO_SAMPLE_RATE, EXPORT_AUDIO_SAMPLE_RATE
    ));
}

fn constrain_source_audio_segment_duration(filter: &mut String, duration_sec: f64) {
    normalize_audio_segment_filter(filter);
    // `atempo` can discard a partial processing window at the end of a fast
    // segment. Pad and trim every segment to its exact edited duration before
    // concat so that the following segment cannot start early.
    filter.push_str(&format!(",apad,atrim=end={:.6}", duration_sec.max(0.0)));
}

fn screen_video_has_embedded_audio(screen_video_path: &str) -> bool {
    let path = std::path::Path::new(screen_video_path);
    if !path.exists() {
        return false;
    }

    let Some(ffprobe_path) = find_ffprobe() else {
        return false;
    };

    video_has_audio_stream(&ffprobe_path, path)
}

/// Audio input info for building ffmpeg filter.
#[derive(Debug, Clone)]
pub struct AudioInput {
    pub input_index: usize,
    pub volume: f32,
    pub source: AudioInputSource,
    pub fade_in_secs: f32,
    pub fade_out_secs: f32,
}

/// How a given audio input should be aligned in the export timeline.
#[derive(Debug, Clone)]
pub enum AudioInputSource {
    /// Source-timeline audio (system/mic) that must follow kept trim segments.
    SourceTrack,
    /// Timeline-space windows (already in edited timeline coordinates).
    TimelineWindows(Vec<AudioSegment>),
}

/// Segment info for audio trimming (in seconds for FFmpeg).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioSegment {
    pub start_sec: f64,
    pub end_sec: f64,
    pub speed: f64,
}

impl AudioSegment {
    fn timeline_duration_sec(&self) -> f64 {
        (self.end_sec - self.start_sec).max(0.0) / self.speed.max(1.0)
    }
}

fn atempo_chain(speed: f64) -> Vec<f64> {
    let mut remaining = if speed.is_finite() {
        speed.clamp(1.0, 10.0)
    } else {
        1.0
    };
    let mut filters = Vec::new();

    while remaining > 2.0 {
        filters.push(2.0);
        remaining /= 2.0;
    }

    if remaining > 1.001 {
        filters.push(remaining);
    }

    filters
}

/// Inputs used to build ffmpeg audio `-i` args and filter-graph sources.
#[derive(Debug, Clone, Default)]
pub struct AudioInputBuildRequest {
    pub start_input_index: usize,
    pub system_audio_path: Option<String>,
    pub embedded_audio_path: Option<String>,
    pub microphone_audio_path: Option<String>,
    pub typewriter_loop_audio_path: Option<String>,
    pub typewriter_windows: Vec<AudioSegment>,
    pub system_muted: bool,
    pub microphone_muted: bool,
    pub system_volume: f32,
    pub microphone_volume: f32,
    /// Extensible timeline-aligned inputs such as music, sound effects, and voice-over.
    pub timeline_tracks: Vec<TimelineAudioTrackInput>,
}

/// A file-backed audio track placed in one or more output-timeline windows.
///
/// New sound-effect and voice-over project types should normalize into this
/// structure so every exporter shares the same trim/mix behavior.
#[derive(Debug, Clone)]
pub struct TimelineAudioTrackInput {
    pub path: String,
    pub volume: f32,
    pub windows: Vec<AudioSegment>,
    pub loop_input: bool,
    pub fade_in_secs: f32,
    pub fade_out_secs: f32,
}

/// Build audio-input request from project settings.
///
/// `stage_typewriter_loop_audio` is called only when typewriter sound windows
/// exist and system audio is eligible for export.
pub fn prepare_audio_input_request<F>(
    project: &VideoProject,
    start_input_index: usize,
    mut stage_typewriter_loop_audio: F,
) -> Result<AudioInputBuildRequest, String>
where
    F: FnMut() -> Result<String, String>,
{
    let system_audio_path = project
        .sources
        .system_audio
        .as_ref()
        .filter(|p| std::path::Path::new(p).exists())
        .cloned();
    let microphone_audio_path = project
        .sources
        .microphone_audio
        .as_ref()
        .filter(|p| std::path::Path::new(p).exists())
        .cloned();
    let embedded_audio_path = if system_audio_path.is_none() && microphone_audio_path.is_none() {
        if screen_video_has_embedded_audio(&project.sources.screen_video) {
            Some(project.sources.screen_video.clone())
        } else {
            None
        }
    } else {
        None
    };

    let typewriter_windows = if !project.audio.system_muted && project.audio.system_volume > 0.0 {
        collect_typewriter_sound_segments(project)
    } else {
        Vec::new()
    };
    let typewriter_loop_audio_path = if typewriter_windows.is_empty() {
        None
    } else {
        Some(stage_typewriter_loop_audio()?)
    };
    let timeline_duration_secs: f64 = collect_source_audio_segments(project)
        .iter()
        .map(AudioSegment::timeline_duration_sec)
        .sum();
    let timeline_tracks = project
        .sources
        .background_music
        .as_ref()
        .filter(|path| std::path::Path::new(path).exists())
        .filter(|_| !project.audio.music_muted && project.audio.music_volume > 0.0)
        .filter(|_| timeline_duration_secs > 0.0)
        .map(|path| {
            vec![TimelineAudioTrackInput {
                path: path.clone(),
                volume: project.audio.music_volume,
                windows: vec![AudioSegment {
                    start_sec: 0.0,
                    end_sec: timeline_duration_secs,
                    speed: 1.0,
                }],
                loop_input: true,
                fade_in_secs: project.audio.music_fade_in_secs,
                fade_out_secs: project.audio.music_fade_out_secs,
            }]
        })
        .unwrap_or_default();

    Ok(AudioInputBuildRequest {
        start_input_index,
        system_audio_path,
        embedded_audio_path,
        microphone_audio_path,
        typewriter_loop_audio_path,
        typewriter_windows,
        system_muted: project.audio.system_muted,
        microphone_muted: project.audio.microphone_muted,
        system_volume: project.audio.system_volume,
        microphone_volume: project.audio.microphone_volume,
        timeline_tracks,
    })
}

/// Count characters after normalising whitespace the same way the canvas
/// text renderer does (collapse runs of whitespace into single spaces,
/// drop leading/trailing whitespace).  This keeps sound timing aligned
/// with the visual character reveal.
fn count_rendered_chars(content: &str) -> usize {
    content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .count()
}

fn calculate_typewriter_typing_window_secs(
    segment_start_sec: f64,
    segment_end_sec: f64,
    fade_duration_sec: f64,
) -> f64 {
    let segment_duration = (segment_end_sec - segment_start_sec).max(0.0);
    let fade_duration = fade_duration_sec.max(0.0);
    let has_fade_out_window = fade_duration > 0.0 && segment_duration > fade_duration * 2.0;
    let outro_duration = if has_fade_out_window {
        fade_duration
    } else {
        0.0
    };
    (segment_duration - outro_duration).max(0.0)
}

fn calculate_effective_typewriter_chars_per_second(
    requested_chars_per_second: f32,
    total_chars: usize,
    typing_window_secs: f64,
) -> f64 {
    let requested = requested_chars_per_second.clamp(1.0, 60.0) as f64;
    if total_chars == 0 || typing_window_secs <= 0.0 {
        return requested;
    }

    let minimum_required = total_chars as f64 / typing_window_secs;
    requested.max(minimum_required)
}

fn calculate_typewriter_sound_end_sec(
    segment_start_sec: f64,
    segment_end_sec: f64,
    fade_duration_sec: f64,
    requested_chars_per_second: f32,
    total_chars: usize,
) -> f64 {
    if total_chars == 0 {
        return segment_start_sec;
    }

    let typing_window_secs = calculate_typewriter_typing_window_secs(
        segment_start_sec,
        segment_end_sec,
        fade_duration_sec,
    );
    let chars_per_second = calculate_effective_typewriter_chars_per_second(
        requested_chars_per_second,
        total_chars,
        typing_window_secs,
    );
    if chars_per_second <= 0.0 {
        return segment_end_sec;
    }

    let reveal_duration_sec = total_chars as f64 / chars_per_second;
    let capped_reveal_duration_sec = if typing_window_secs > 0.0 {
        reveal_duration_sec.min(typing_window_secs)
    } else {
        reveal_duration_sec
    };

    // Stop sound slightly before reveal completion:
    // - at least one keystroke interval, and
    // - at least a small fixed trim for very fast typing speeds.
    let keystroke_interval_sec = 1.0 / chars_per_second;
    let stop_buffer_sec = keystroke_interval_sec.max(TYPEWRITER_SOUND_MIN_TAIL_TRIM_SECS);
    let adjusted_duration = (capped_reveal_duration_sec - stop_buffer_sec).max(0.0);

    (segment_start_sec + adjusted_duration).min(segment_end_sec)
}

/// Collect timeline-space segments where typewriter loop sound should be active.
pub fn collect_typewriter_sound_segments(project: &VideoProject) -> Vec<AudioSegment> {
    let mut segments: Vec<AudioSegment> = project
        .text
        .segments
        .iter()
        .filter(|segment| {
            segment.enabled
                && segment.animation == TextAnimation::TypeWriter
                && segment.typewriter_sound_enabled
        })
        .filter_map(|segment| {
            let start_sec = segment.start.max(0.0);
            let total_chars = count_rendered_chars(&segment.content);
            let end_sec = calculate_typewriter_sound_end_sec(
                start_sec,
                segment.end.max(start_sec),
                segment.fade_duration,
                segment.typewriter_chars_per_second,
                total_chars,
            );
            if end_sec <= start_sec {
                return None;
            }
            Some(AudioSegment {
                start_sec,
                end_sec,
                speed: 1.0,
            })
        })
        .collect();

    segments.sort_by(|a, b| {
        a.start_sec
            .partial_cmp(&b.start_sec)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    segments
}

/// Build source-audio segments from project timeline cuts.
pub fn collect_source_audio_segments(project: &VideoProject) -> Vec<AudioSegment> {
    if project.timeline.segments.is_empty() {
        vec![AudioSegment {
            start_sec: project.timeline.in_point as f64 / 1000.0,
            end_sec: project.timeline.out_point as f64 / 1000.0,
            speed: project.timeline.speed.max(1.0) as f64,
        }]
    } else {
        project
            .timeline
            .segments
            .iter()
            .map(|s| AudioSegment {
                start_sec: s.source_start_ms as f64 / 1000.0,
                end_sec: s.source_end_ms as f64 / 1000.0,
                speed: s.speed.max(1.0) as f64,
            })
            .collect()
    }
}

/// Build audio filter graph for mixing multiple audio tracks with volume control.
/// Source tracks are trimmed to kept segments; timeline tracks use absolute windows.
/// Returns None when no usable audio graph can be built.
pub fn build_audio_filter(
    audio_inputs: &[AudioInput],
    source_segments: &[AudioSegment],
) -> Option<String> {
    if audio_inputs.is_empty() {
        return None;
    }

    let mut filter_parts: Vec<String> = Vec::new();
    let mut final_labels: Vec<String> = Vec::new();
    let total_dur: f64 = source_segments
        .iter()
        .map(AudioSegment::timeline_duration_sec)
        .sum();

    for (input_idx, input) in audio_inputs.iter().enumerate() {
        let base_label = format!("a{}_base", input_idx);
        let (fade_start_secs, fade_end_secs) = match &input.source {
            AudioInputSource::SourceTrack => (0.0, total_dur),
            AudioInputSource::TimelineWindows(windows) => windows
                .iter()
                .filter(|window| window.end_sec > window.start_sec)
                .fold((f64::INFINITY, 0.0_f64), |(start, end), window| {
                    (
                        start.min(window.start_sec.max(0.0)),
                        end.max(window.end_sec),
                    )
                }),
        };
        let fade_span_secs = (fade_end_secs - fade_start_secs).max(0.0);

        match &input.source {
            AudioInputSource::SourceTrack => {
                if source_segments.is_empty() {
                    continue;
                }

                let mut segment_labels: Vec<String> = Vec::new();
                for (seg_idx, segment) in source_segments.iter().enumerate() {
                    let label = format!("a{}s{}", input_idx, seg_idx);
                    let mut segment_filter = format!(
                        "[{}:a]atrim=start={:.3}:end={:.3},asetpts=PTS-STARTPTS",
                        input.input_index, segment.start_sec, segment.end_sec
                    );
                    for tempo in atempo_chain(segment.speed) {
                        segment_filter.push_str(&format!(",atempo={:.3}", tempo));
                    }
                    constrain_source_audio_segment_duration(
                        &mut segment_filter,
                        segment.timeline_duration_sec(),
                    );
                    segment_filter.push_str(&format!("[{}]", label));
                    filter_parts.push(segment_filter);
                    segment_labels.push(format!("[{}]", label));
                }

                if segment_labels.len() > 1 {
                    filter_parts.push(format!(
                        "{}concat=n={}:v=0:a=1[{}]",
                        segment_labels.join(""),
                        segment_labels.len(),
                        base_label
                    ));
                } else if let Some(single_label) = segment_labels.first() {
                    let inner_label = &single_label[1..single_label.len() - 1];
                    filter_parts.push(format!("[{}]anull[{}]", inner_label, base_label));
                }
            },
            AudioInputSource::TimelineWindows(windows) => {
                // Filter to valid windows (positive duration).
                let valid_windows: Vec<(usize, &AudioSegment)> = windows
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| (w.end_sec - w.start_sec) > 0.0)
                    .collect();

                if valid_windows.is_empty() {
                    continue;
                }

                if valid_windows.len() == 1 {
                    // Single window: use adelay (simple, no sync issues).
                    let (window_idx, window) = valid_windows[0];
                    let duration_sec = window.timeline_duration_sec();
                    let delay_ms = (window.start_sec.max(0.0) * 1000.0).round() as u64;
                    let label = format!("a{}w{}", input_idx, window_idx);
                    let mut window_filter = format!(
                        "[{}:a]atrim=start=0:end={:.3},asetpts=PTS-STARTPTS",
                        input.input_index, duration_sec
                    );
                    normalize_audio_segment_filter(&mut window_filter);
                    window_filter.push_str(&format!(",adelay={}:all=1[{}]", delay_ms, label));
                    filter_parts.push(window_filter);
                    filter_parts.push(format!("[{}]anull[{}]", label, base_label));
                } else {
                    // Multiple non-overlapping windows: use concat with silence
                    // gaps instead of amix. amix processes all inputs in parallel
                    // which creates synchronization overhead in FFmpeg's filter
                    // graph; concat processes them sequentially.
                    // Silence gaps use the same audio source (muted) to guarantee
                    // format compatibility for concat.
                    let mut concat_labels: Vec<String> = Vec::new();
                    let mut prev_end = 0.0_f64;

                    for (window_idx, window) in &valid_windows {
                        let duration_sec = window.timeline_duration_sec();

                        // Silence gap before this window (same source, muted).
                        let gap = window.start_sec - prev_end;
                        if gap > 0.001 {
                            let gap_label = format!("a{}g{}", input_idx, window_idx);
                            filter_parts.push(format!(
                                "[{}:a]atrim=start=0:end={:.3},volume=0,asetpts=PTS-STARTPTS,aresample={}:async=1:first_pts=0,aformat=sample_fmts=fltp:sample_rates={}:channel_layouts=stereo[{}]",
                                input.input_index,
                                gap,
                                EXPORT_AUDIO_SAMPLE_RATE,
                                EXPORT_AUDIO_SAMPLE_RATE,
                                gap_label
                            ));
                            concat_labels.push(format!("[{}]", gap_label));
                        }

                        let label = format!("a{}w{}", input_idx, window_idx);
                        let mut window_filter = format!(
                            "[{}:a]atrim=start=0:end={:.3},asetpts=PTS-STARTPTS",
                            input.input_index, duration_sec
                        );
                        normalize_audio_segment_filter(&mut window_filter);
                        window_filter.push_str(&format!("[{}]", label));
                        filter_parts.push(window_filter);
                        concat_labels.push(format!("[{}]", label));

                        prev_end = window.end_sec;
                    }

                    filter_parts.push(format!(
                        "{}concat=n={}:v=0:a=1[{}]",
                        concat_labels.join(""),
                        concat_labels.len(),
                        base_label
                    ));
                }
            },
        }

        let vol_label = format!("a{}_vol", input_idx);
        let mut volume_filter = format!("[{}]volume={:.2}", base_label, input.volume);
        if input.fade_in_secs > 0.0 && fade_span_secs > 0.0 {
            let fade_duration = f64::from(input.fade_in_secs).min(fade_span_secs);
            volume_filter.push_str(&format!(
                ",afade=t=in:st={:.3}:d={:.3}",
                fade_start_secs, fade_duration
            ));
        }
        if input.fade_out_secs > 0.0 && fade_span_secs > 0.0 {
            let fade_duration = f64::from(input.fade_out_secs).min(fade_span_secs);
            volume_filter.push_str(&format!(
                ",afade=t=out:st={:.3}:d={:.3}",
                fade_end_secs - fade_duration,
                fade_duration
            ));
        }
        volume_filter.push_str(&format!("[{}]", vol_label));
        filter_parts.push(volume_filter);
        final_labels.push(format!("[{}]", vol_label));
    }

    if final_labels.is_empty() {
        return None;
    }

    // Mix all audio tracks if multiple, otherwise just rename to aout_raw.
    // normalize=0: each track already has its own volume control applied,
    // so we don't want amix to divide by N (which halves volume with 2 tracks).
    if final_labels.len() > 1 {
        filter_parts.push(format!(
            "{}amix=inputs={}:duration=longest:normalize=0[aout_raw]",
            final_labels.join(""),
            final_labels.len()
        ));
    } else {
        // Single track - rename to aout_raw
        let single_label = &final_labels[0];
        let inner_label = &single_label[1..single_label.len() - 1];
        filter_parts.push(format!("[{}]anull[aout_raw]", inner_label));
    }

    // Pad with silence so sparse SFX tracks don't truncate the video when using -shortest.
    // Must specify whole_dur so apad doesn't produce infinite audio.
    filter_parts.push(format!("[aout_raw]apad=whole_dur={:.3}[aout]", total_dur));

    log::info!(
        "[EXPORT] Audio filter with {} track(s): {}",
        final_labels.len(),
        filter_parts.join(";")
    );

    Some(filter_parts.join(";"))
}

/// Convert quality percentage to CRF value.
pub fn quality_to_crf(quality: u32) -> u8 {
    (35 - ((quality as f32 / 100.0) * 20.0) as u8).clamp(15, 35)
}

/// Build ffmpeg `-i` args and corresponding audio input descriptors.
pub fn build_audio_input_args(request: &AudioInputBuildRequest) -> (Vec<String>, Vec<AudioInput>) {
    let mut args = Vec::new();
    let mut audio_inputs: Vec<AudioInput> = Vec::new();
    let mut next_input_index = request.start_input_index;

    // Add system audio if available and not muted.
    if let Some(ref audio_path) = request.system_audio_path {
        if !request.system_muted {
            args.extend(["-i".to_string(), audio_path.clone()]);
            audio_inputs.push(AudioInput {
                input_index: next_input_index,
                volume: request.system_volume,
                source: AudioInputSource::SourceTrack,
                fade_in_secs: 0.0,
                fade_out_secs: 0.0,
            });
            next_input_index += 1;
        }
    } else if let Some(ref embedded_audio_path) = request.embedded_audio_path {
        if !request.system_muted {
            args.extend(["-i".to_string(), embedded_audio_path.clone()]);
            audio_inputs.push(AudioInput {
                input_index: next_input_index,
                volume: request.system_volume,
                source: AudioInputSource::SourceTrack,
                fade_in_secs: 0.0,
                fade_out_secs: 0.0,
            });
            next_input_index += 1;
        }
    }

    // Add microphone audio if available and not muted.
    if let Some(ref mic_path) = request.microphone_audio_path {
        if !request.microphone_muted {
            args.extend(["-i".to_string(), mic_path.clone()]);
            audio_inputs.push(AudioInput {
                input_index: next_input_index,
                volume: request.microphone_volume,
                source: AudioInputSource::SourceTrack,
                fade_in_secs: 0.0,
                fade_out_secs: 0.0,
            });
            next_input_index += 1;
        }
    }

    // Add typewriter loop audio as timeline windows.
    if !request.system_muted
        && request.system_volume > 0.0
        && !request.typewriter_windows.is_empty()
        && request.typewriter_loop_audio_path.is_some()
    {
        let path = request
            .typewriter_loop_audio_path
            .clone()
            .unwrap_or_default();
        args.extend([
            "-stream_loop".to_string(),
            "-1".to_string(),
            "-i".to_string(),
            path,
        ]);
        audio_inputs.push(AudioInput {
            input_index: next_input_index,
            volume: request.system_volume,
            source: AudioInputSource::TimelineWindows(request.typewriter_windows.clone()),
            fade_in_secs: 0.0,
            fade_out_secs: 0.0,
        });
        next_input_index += 1;
    }

    for track in &request.timeline_tracks {
        if track.path.is_empty() || track.windows.is_empty() || track.volume <= 0.0 {
            continue;
        }
        if track.loop_input {
            args.extend(["-stream_loop".to_string(), "-1".to_string()]);
        }
        args.extend(["-i".to_string(), track.path.clone()]);
        audio_inputs.push(AudioInput {
            input_index: next_input_index,
            volume: track.volume,
            source: AudioInputSource::TimelineWindows(track.windows.clone()),
            fade_in_secs: track.fade_in_secs,
            fade_out_secs: track.fade_out_secs,
        });
        next_input_index += 1;
    }

    (args, audio_inputs)
}

/// Raw pixel layout sent to FFmpeg over stdin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawVideoPixelFormat {
    Rgba,
    Nv12,
}

impl RawVideoPixelFormat {
    pub const fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::Rgba => "rgba",
            Self::Nv12 => "nv12",
        }
    }
}

/// Request payload for building complete FFmpeg encoder args.
#[derive(Debug, Clone)]
pub struct EncoderArgsBuildRequest {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub output_path: String,
    pub format: ExportFormat,
    pub quality: u32,
    pub input_pixel_format: RawVideoPixelFormat,
    pub mp4_encoder_config: Option<EncoderConfig>,
    pub audio_input_request: AudioInputBuildRequest,
    pub source_audio_segments: Vec<AudioSegment>,
}

/// Request payload for adding mixed audio to an already-encoded video stream.
#[derive(Debug, Clone)]
pub struct VideoCopyAudioMuxArgsBuildRequest {
    pub video_input_path: String,
    pub output_path: String,
    pub audio_input_request: AudioInputBuildRequest,
    pub source_audio_segments: Vec<AudioSegment>,
}

/// Build FFmpeg args that copy video bit-for-bit while encoding the shared audio mix.
/// Returns `None` when the project has no audible audio inputs.
pub fn build_video_copy_audio_mux_args(
    request: &VideoCopyAudioMuxArgsBuildRequest,
) -> Result<Option<Vec<String>>, String> {
    let (audio_input_args, audio_inputs) = build_audio_input_args(&request.audio_input_request);
    let Some(audio_filter) = build_audio_filter(&audio_inputs, &request.source_audio_segments)
    else {
        return Ok(None);
    };

    let mut args = vec![
        "-y".to_string(),
        "-i".to_string(),
        request.video_input_path.clone(),
    ];
    args.extend(audio_input_args);
    args.extend(["-c:v".to_string(), "copy".to_string()]);
    args.extend(build_filtered_audio_output_args(
        &audio_filter,
        "aac",
        "192k",
    ));
    args.extend([
        "-movflags".to_string(),
        "+faststart".to_string(),
        "-shortest".to_string(),
        request.output_path.clone(),
    ]);
    Ok(Some(args))
}

/// Build complete FFmpeg args for export encode.
pub fn build_encoder_args(request: &EncoderArgsBuildRequest) -> Result<Vec<String>, String> {
    let mut args = vec![
        "-y".to_string(),
        // Raw GPU-composited frames from stdin.
        "-f".to_string(),
        "rawvideo".to_string(),
        "-pix_fmt".to_string(),
        request.input_pixel_format.ffmpeg_name().to_string(),
        "-s".to_string(),
        format!("{}x{}", request.width, request.height),
        "-r".to_string(),
        request.fps.to_string(),
    ];
    if matches!(request.input_pixel_format, RawVideoPixelFormat::Nv12) {
        // The GPU has already applied the BT.709 limited-range RGB conversion.
        // Mark the raw input so any subsequent FFmpeg format conversion (GIF,
        // WebM, software codecs) does not guess BT.601 or full range.
        args.extend([
            "-color_range".to_string(),
            "tv".to_string(),
            "-colorspace".to_string(),
            "bt709".to_string(),
            "-color_primaries".to_string(),
            "bt709".to_string(),
            "-color_trc".to_string(),
            "bt709".to_string(),
        ]);
    }
    args.extend(["-i".to_string(), "-".to_string()]);

    let (audio_input_args, audio_inputs) = build_audio_input_args(&request.audio_input_request);
    args.extend(audio_input_args);

    let audio_filter = build_audio_filter(&audio_inputs, &request.source_audio_segments);

    match request.format {
        ExportFormat::Mp4 => {
            let encoder = request
                .mp4_encoder_config
                .as_ref()
                .ok_or_else(|| "Missing MP4 encoder config".to_string())?;
            args.extend(build_mp4_video_args(encoder, request.fps));
            if let Some(ref filter) = audio_filter {
                args.extend(build_filtered_audio_output_args(filter, "aac", "192k"));
            }
        },
        ExportFormat::Webm => {
            args.extend(build_webm_video_args(request.quality, request.fps));
            if let Some(ref filter) = audio_filter {
                args.extend(build_filtered_audio_output_args(filter, "libopus", "128k"));
            }
        },
        ExportFormat::Gif => {
            args.extend(build_gif_video_args(request.fps));
        },
    }

    args.push(request.output_path.clone());
    Ok(args)
}

/// Build MP4 video-only ffmpeg args for selected encoder.
pub fn build_mp4_video_args(encoder_config: &EncoderConfig, fps: u32) -> Vec<String> {
    let mut args = vec![
        "-c:v".to_string(),
        encoder_config.codec.clone(),
        encoder_config.quality_param.clone(),
        encoder_config.quality_value.to_string(),
        "-preset".to_string(),
        encoder_config.preset.clone(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        // The compositor produces SDR sRGB content and the NV12 fast path uses
        // BT.709 limited-range conversion. Tag that contract explicitly so
        // players do not guess a different matrix/range.
        "-color_primaries".to_string(),
        "bt709".to_string(),
        "-color_trc".to_string(),
        "bt709".to_string(),
        "-colorspace".to_string(),
        "bt709".to_string(),
        "-color_range".to_string(),
        "tv".to_string(),
        // Keyframe every 1 second for precise seeking
        "-g".to_string(),
        fps.to_string(),
        // Move moov atom to start for fast playback start
        "-movflags".to_string(),
        "+faststart".to_string(),
    ];

    // Encoder-specific optimizations.
    if encoder_config.encoder_type == EncoderType::Nvenc {
        // NVENC: add b-frames and lookahead for better quality.
        args.extend([
            "-bf".to_string(),
            "2".to_string(),
            "-rc-lookahead".to_string(),
            "20".to_string(),
        ]);
    } else {
        // x264: enable multi-threaded encoding for better CPU utilization.
        args.extend([
            "-threads".to_string(),
            "0".to_string(), // Auto-detect CPU cores
            "-x264-params".to_string(),
            "threads=auto:lookahead_threads=auto".to_string(),
        ]);
    }

    args
}

/// Build WebM video-only ffmpeg args.
pub fn build_webm_video_args(quality: u32, fps: u32) -> Vec<String> {
    let crf = quality_to_crf(quality);
    vec![
        "-c:v".to_string(),
        "libvpx-vp9".to_string(),
        "-crf".to_string(),
        crf.to_string(),
        "-b:v".to_string(),
        "0".to_string(),
        "-deadline".to_string(),
        "realtime".to_string(),
        "-cpu-used".to_string(),
        "4".to_string(),
        // Keyframe every 1 second for precise seeking
        "-g".to_string(),
        fps.to_string(),
    ]
}

/// Build GIF video filter args.
pub fn build_gif_video_args(fps: u32) -> Vec<String> {
    vec![
        "-vf".to_string(),
        format!(
            "fps={},split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse",
            fps.min(15)
        ),
    ]
}

/// Build args for mapping filtered audio output track.
pub fn build_filtered_audio_output_args(
    filter: &str,
    audio_codec: &str,
    audio_bitrate: &str,
) -> Vec<String> {
    vec![
        "-filter_complex".to_string(),
        filter.to_string(),
        "-map".to_string(),
        "0:v".to_string(),
        "-map".to_string(),
        "[aout]".to_string(),
        "-c:a".to_string(),
        audio_codec.to_string(),
        "-b:a".to_string(),
        audio_bitrate.to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_to_crf_range() {
        assert_eq!(quality_to_crf(100), 15);
        assert_eq!(quality_to_crf(0), 35);
    }

    #[test]
    fn builds_mp4_args_for_nvenc() {
        let cfg = EncoderConfig {
            encoder_type: EncoderType::Nvenc,
            codec: "h264_nvenc".to_string(),
            preset: "p4".to_string(),
            quality_param: "-cq".to_string(),
            quality_value: 23,
        };
        let args = build_mp4_video_args(&cfg, 30);
        assert!(args.contains(&"h264_nvenc".to_string()));
        assert!(args.contains(&"-rc-lookahead".to_string()));
        assert!(args
            .windows(2)
            .any(|pair| pair == ["-color_primaries", "bt709"]));
        assert!(args.windows(2).any(|pair| pair == ["-color_range", "tv"]));
        assert!(!args.contains(&"-x264-params".to_string()));
    }

    #[test]
    fn builds_webm_args() {
        let args = build_webm_video_args(80, 60);
        assert!(args.contains(&"libvpx-vp9".to_string()));
        assert!(args.contains(&"60".to_string()));
    }

    #[test]
    fn builds_gif_args_with_fps_cap() {
        let args = build_gif_video_args(60);
        assert!(args.iter().any(|a| a.contains("fps=15")));
    }

    #[test]
    fn builds_filtered_audio_output_args() {
        let args = build_filtered_audio_output_args("foo", "aac", "192k");
        assert!(args.contains(&"foo".to_string()));
        assert!(args.contains(&"aac".to_string()));
        assert!(args.contains(&"192k".to_string()));
    }

    #[test]
    fn typewriter_sound_end_uses_minimum_tail_trim_for_fast_typing() {
        let end = calculate_typewriter_sound_end_sec(0.0, 5.0, 0.0, 60.0, 20);

        // 20 / 60 = 0.3333s reveal, minus max(1/60, 0.10) = 0.10s trim.
        assert!((end - 0.2333333333).abs() < 0.00001);
    }

    #[test]
    fn builds_source_audio_filter() {
        let inputs = vec![AudioInput {
            input_index: 1,
            volume: 0.8,
            source: AudioInputSource::SourceTrack,
            fade_in_secs: 0.0,
            fade_out_secs: 0.0,
        }];
        let segments = vec![AudioSegment {
            start_sec: 1.0,
            end_sec: 3.0,
            speed: 1.0,
        }];

        let filter = build_audio_filter(&inputs, &segments).expect("filter should be built");
        assert!(filter.contains("[1:a]atrim=start=1.000:end=3.000"));
        assert!(filter.contains("apad,atrim=end=2.000000[a0s0]"));
        assert!(filter.contains("volume=0.80"));
        assert!(filter.contains("apad=whole_dur=2.000[aout]"));
    }

    #[test]
    fn builds_pitch_preserving_speed_filter_for_source_audio() {
        let inputs = vec![AudioInput {
            input_index: 1,
            volume: 1.0,
            source: AudioInputSource::SourceTrack,
            fade_in_secs: 0.0,
            fade_out_secs: 0.0,
        }];
        let segments = vec![AudioSegment {
            start_sec: 0.0,
            end_sec: 10.0,
            speed: 8.0,
        }];

        let filter = build_audio_filter(&inputs, &segments).expect("filter should be built");
        assert!(filter.contains("atempo=2.000,atempo=2.000,atempo=2.000"));
        assert!(filter.contains("apad,atrim=end=1.250000[a0s0]"));
        assert!(filter.contains("apad=whole_dur=1.250[aout]"));
    }

    #[test]
    fn constrains_mixed_speed_source_segment_durations_before_concat() {
        let inputs = vec![AudioInput {
            input_index: 1,
            volume: 1.0,
            source: AudioInputSource::SourceTrack,
            fade_in_secs: 0.0,
            fade_out_secs: 0.0,
        }];
        let segments = vec![
            AudioSegment {
                start_sec: 0.0,
                end_sec: 7.0,
                speed: 9.0,
            },
            AudioSegment {
                start_sec: 7.0,
                end_sec: 12.0,
                speed: 10.0,
            },
        ];

        let filter = build_audio_filter(&inputs, &segments).expect("filter should be built");

        assert!(filter.contains("[1:a]atrim=start=0.000:end=7.000,asetpts=PTS-STARTPTS,atempo=2.000,atempo=2.000,atempo=2.000,atempo=1.125,aresample=48000:async=1:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,atrim=end=0.777778[a0s0]"));
        assert!(filter.contains("[1:a]atrim=start=7.000:end=12.000,asetpts=PTS-STARTPTS,atempo=2.000,atempo=2.000,atempo=2.000,atempo=1.250,aresample=48000:async=1:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,atrim=end=0.500000[a0s1]"));
        assert!(filter.contains("[a0s0][a0s1]concat=n=2:v=0:a=1[a0_base]"));
        assert!(filter.contains("apad=whole_dur=1.278[aout]"));
    }

    #[test]
    fn builds_timeline_window_audio_filter() {
        let inputs = vec![AudioInput {
            input_index: 2,
            volume: 1.0,
            source: AudioInputSource::TimelineWindows(vec![
                AudioSegment {
                    start_sec: 0.5,
                    end_sec: 1.5,
                    speed: 1.0,
                },
                AudioSegment {
                    start_sec: 2.0,
                    end_sec: 2.4,
                    speed: 1.0,
                },
            ]),
            fade_in_secs: 0.0,
            fade_out_secs: 0.0,
        }];
        let segments = vec![AudioSegment {
            start_sec: 0.0,
            end_sec: 3.0,
            speed: 1.0,
        }];

        let filter = build_audio_filter(&inputs, &segments).expect("filter should be built");
        assert!(filter.contains("atrim=start=0:end=0.500,volume=0"));
        assert!(filter.contains("atrim=start=0:end=1.000,asetpts=PTS-STARTPTS,aresample=48000:async=1:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo[a0w0]"));
        assert!(filter.contains("atrim=start=0:end=0.500,volume=0,asetpts=PTS-STARTPTS,aresample=48000:async=1:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo[a0g1]"));
        assert!(filter.contains("atrim=start=0:end=0.400,asetpts=PTS-STARTPTS,aresample=48000:async=1:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo[a0w1]"));
        assert!(filter.contains("concat=n=4:v=0:a=1"));
        assert!(filter.contains("apad=whole_dur=3.000[aout]"));
    }

    #[test]
    fn builds_audio_input_args_for_existing_tracks() {
        let req = AudioInputBuildRequest {
            start_input_index: 1,
            system_audio_path: Some("system.wav".to_string()),
            embedded_audio_path: None,
            microphone_audio_path: Some("mic.wav".to_string()),
            typewriter_loop_audio_path: None,
            typewriter_windows: Vec::new(),
            system_muted: false,
            microphone_muted: false,
            system_volume: 0.8,
            microphone_volume: 0.5,
            timeline_tracks: Vec::new(),
        };

        let (args, inputs) = build_audio_input_args(&req);
        assert!(args.contains(&"system.wav".to_string()));
        assert!(args.contains(&"mic.wav".to_string()));
        assert_eq!(inputs.len(), 2);
        assert_eq!(inputs[0].input_index, 1);
        assert_eq!(inputs[1].input_index, 2);
    }

    #[test]
    fn builds_audio_input_args_with_typewriter_track() {
        let req = AudioInputBuildRequest {
            start_input_index: 1,
            system_audio_path: None,
            embedded_audio_path: None,
            microphone_audio_path: None,
            typewriter_loop_audio_path: Some("typewriter.wav".to_string()),
            typewriter_windows: vec![AudioSegment {
                start_sec: 0.5,
                end_sec: 1.5,
                speed: 1.0,
            }],
            system_muted: false,
            microphone_muted: false,
            system_volume: 1.0,
            microphone_volume: 1.0,
            timeline_tracks: Vec::new(),
        };

        let (args, inputs) = build_audio_input_args(&req);
        assert!(args.contains(&"-stream_loop".to_string()));
        assert!(args.contains(&"typewriter.wav".to_string()));
        assert_eq!(inputs.len(), 1);
        match &inputs[0].source {
            AudioInputSource::TimelineWindows(w) => assert_eq!(w.len(), 1),
            _ => panic!("expected timeline windows source"),
        }
    }

    #[test]
    fn build_encoder_args_requires_mp4_encoder_config() {
        let req = EncoderArgsBuildRequest {
            width: 1920,
            height: 1080,
            fps: 30,
            output_path: "out.mp4".to_string(),
            format: ExportFormat::Mp4,
            quality: 80,
            input_pixel_format: RawVideoPixelFormat::Rgba,
            mp4_encoder_config: None,
            audio_input_request: AudioInputBuildRequest::default(),
            source_audio_segments: Vec::new(),
        };

        assert!(build_encoder_args(&req).is_err());
    }

    #[test]
    fn build_encoder_args_webm_with_audio_filter_mapping() {
        let req = EncoderArgsBuildRequest {
            width: 1280,
            height: 720,
            fps: 30,
            output_path: "out.webm".to_string(),
            format: ExportFormat::Webm,
            quality: 70,
            input_pixel_format: RawVideoPixelFormat::Nv12,
            mp4_encoder_config: None,
            audio_input_request: AudioInputBuildRequest {
                start_input_index: 1,
                system_audio_path: Some("system.wav".to_string()),
                embedded_audio_path: None,
                microphone_audio_path: None,
                typewriter_loop_audio_path: None,
                typewriter_windows: Vec::new(),
                system_muted: false,
                microphone_muted: false,
                system_volume: 1.0,
                microphone_volume: 1.0,
                timeline_tracks: Vec::new(),
            },
            source_audio_segments: vec![AudioSegment {
                start_sec: 0.0,
                end_sec: 1.0,
                speed: 1.0,
            }],
        };

        let args = build_encoder_args(&req).expect("should build args");
        assert!(args.contains(&"-filter_complex".to_string()));
        assert!(args.contains(&"[aout]".to_string()));
        assert!(args.contains(&"libopus".to_string()));
        assert!(args.windows(2).any(|pair| pair == ["-pix_fmt", "nv12"]));
        assert!(args.windows(2).any(|pair| pair == ["-colorspace", "bt709"]));
        assert_eq!(args.last().map(String::as_str), Some("out.webm"));
    }

    #[test]
    fn builds_audio_input_args_with_embedded_source_audio_fallback() {
        let req = AudioInputBuildRequest {
            start_input_index: 1,
            system_audio_path: None,
            embedded_audio_path: Some("screen.mp4".to_string()),
            microphone_audio_path: None,
            typewriter_loop_audio_path: None,
            typewriter_windows: Vec::new(),
            system_muted: false,
            microphone_muted: false,
            system_volume: 0.8,
            microphone_volume: 1.0,
            timeline_tracks: Vec::new(),
        };

        let (args, inputs) = build_audio_input_args(&req);
        assert!(args.contains(&"screen.mp4".to_string()));
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].input_index, 1);
        assert_eq!(inputs[0].volume, 0.8);
        assert!(matches!(inputs[0].source, AudioInputSource::SourceTrack));
    }

    #[test]
    fn builds_extensible_timeline_audio_inputs_after_existing_tracks() {
        let req = AudioInputBuildRequest {
            start_input_index: 1,
            system_audio_path: Some("system.wav".to_string()),
            system_volume: 1.0,
            timeline_tracks: vec![TimelineAudioTrackInput {
                path: "music.wav".to_string(),
                volume: 0.4,
                windows: vec![AudioSegment {
                    start_sec: 0.0,
                    end_sec: 8.0,
                    speed: 1.0,
                }],
                loop_input: true,
                fade_in_secs: 0.5,
                fade_out_secs: 1.0,
            }],
            ..AudioInputBuildRequest::default()
        };

        let (args, inputs) = build_audio_input_args(&req);

        assert_eq!(inputs.len(), 2);
        assert_eq!(inputs[0].input_index, 1);
        assert_eq!(inputs[1].input_index, 2);
        assert_eq!(inputs[1].fade_in_secs, 0.5);
        assert_eq!(inputs[1].fade_out_secs, 1.0);
        assert!(args.windows(2).any(|pair| pair == ["-stream_loop", "-1"]));
        assert!(args.contains(&"music.wav".to_string()));
    }

    #[test]
    fn applies_timeline_track_fades_to_shared_audio_filter() {
        let inputs = vec![AudioInput {
            input_index: 1,
            volume: 0.4,
            source: AudioInputSource::TimelineWindows(vec![AudioSegment {
                start_sec: 0.0,
                end_sec: 8.0,
                speed: 1.0,
            }]),
            fade_in_secs: 0.5,
            fade_out_secs: 1.25,
        }];
        let source_segments = vec![AudioSegment {
            start_sec: 0.0,
            end_sec: 8.0,
            speed: 1.0,
        }];

        let filter = build_audio_filter(&inputs, &source_segments).expect("audio filter");

        assert!(filter.contains("volume=0.40,afade=t=in:st=0.000:d=0.500"));
        assert!(filter.contains("afade=t=out:st=6.750:d=1.250"));
    }

    #[test]
    fn places_future_voice_over_fades_at_the_clip_window() {
        let inputs = vec![AudioInput {
            input_index: 1,
            volume: 1.0,
            source: AudioInputSource::TimelineWindows(vec![AudioSegment {
                start_sec: 5.0,
                end_sec: 9.0,
                speed: 1.0,
            }]),
            fade_in_secs: 0.25,
            fade_out_secs: 0.5,
        }];
        let source_segments = vec![AudioSegment {
            start_sec: 0.0,
            end_sec: 12.0,
            speed: 1.0,
        }];

        let filter = build_audio_filter(&inputs, &source_segments).expect("voice-over filter");

        assert!(filter.contains("afade=t=in:st=5.000:d=0.250"));
        assert!(filter.contains("afade=t=out:st=8.500:d=0.500"));
    }

    #[test]
    fn builds_native_video_stream_copy_audio_mux_args() {
        let request = VideoCopyAudioMuxArgsBuildRequest {
            video_input_path: "native-video.mp4".to_string(),
            output_path: "final.mp4".to_string(),
            audio_input_request: AudioInputBuildRequest {
                start_input_index: 1,
                microphone_audio_path: Some("voice-over.wav".to_string()),
                microphone_volume: 0.9,
                ..AudioInputBuildRequest::default()
            },
            source_audio_segments: vec![AudioSegment {
                start_sec: 0.0,
                end_sec: 4.0,
                speed: 1.0,
            }],
        };

        let args = build_video_copy_audio_mux_args(&request)
            .expect("mux args")
            .expect("audible mix");

        assert!(args.windows(2).any(|pair| pair == ["-c:v", "copy"]));
        assert!(args.windows(2).any(|pair| pair == ["-map", "0:v"]));
        assert!(args.windows(2).any(|pair| pair == ["-map", "[aout]"]));
        assert!(args.contains(&"voice-over.wav".to_string()));
        assert!(!args.contains(&"h264_nvenc".to_string()));
        assert!(!args.contains(&"libx264".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("final.mp4"));
    }

    #[test]
    fn skips_native_audio_mux_for_silent_projects() {
        let request = VideoCopyAudioMuxArgsBuildRequest {
            video_input_path: "native-video.mp4".to_string(),
            output_path: "final.mp4".to_string(),
            audio_input_request: AudioInputBuildRequest {
                start_input_index: 1,
                ..AudioInputBuildRequest::default()
            },
            source_audio_segments: vec![AudioSegment {
                start_sec: 0.0,
                end_sec: 4.0,
                speed: 1.0,
            }],
        };

        assert!(build_video_copy_audio_mux_args(&request)
            .expect("mux planning")
            .is_none());
    }
}
