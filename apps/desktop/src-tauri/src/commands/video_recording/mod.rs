//! Video and GIF recording module.
//!
//! This module provides screen recording capabilities with the following features:
//! - MP4 video recording with H.264 encoding via Windows Media Foundation
//! - High-quality GIF recording with FFmpeg
//! - Region, window, monitor, and all-monitors capture modes
//! - Optional system audio and microphone capture
//! - Configurable FPS (10-60) and quality settings
//!
//! Video Editor features:
//! - Cursor event capture for auto-zoom
//! - Separate webcam recording for post-editing
//! - Video project management with zoom/cursor/webcam configuration
//!
//! ## Architecture
//!
//! ```text
//! mod.rs (public API, commands)
//!   |
//!   +-- moonsnap-domain::recording (RecordingFormat, RecordingSettings, etc.)
//!   +-- recorder.rs (core recording logic)
//!   +-- state.rs (RecordingController state machine)
//!   +-- webcam/ (webcam capture and encoding)
//!   +-- cursor/ (cursor event capture)
//!   +-- audio*.rs (audio capture modules)
//!   +-- video_project.rs (project management)
//!   +-- video_export.rs (export types)
//!   +-- gpu_editor.rs (GPU-accelerated editing)
//! ```

pub mod audio_monitor;
pub mod cursor;
pub mod gpu_editor;
pub mod project_file;
pub mod recorder;
pub mod video_project;
pub mod webcam;

use lazy_static::lazy_static;
use moonsnap_error::error::MoonSnapResult;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tauri::{command, AppHandle, Emitter, Manager};

// ============================================================================
// Shared type imports
// ============================================================================

// Types (from types.rs)
use moonsnap_capture::recording_runtime::get_scap_display_bounds;
use moonsnap_domain::recording::{
    AudioInputDevice, AudioOutputDevice, RecordingFormat, RecordingSettings, RecordingState,
    RecordingStatus, StartRecordingResult,
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

// Recording state
use moonsnap_capture::state::RECORDING_CONTROLLER;

// Webcam config - re-export only what's actually used
use crate::config::webcam::{get_webcam_settings, WEBCAM_CONFIG};
use moonsnap_domain::webcam::{WebcamShape, WebcamSize};

// Video editor types
pub use cursor::CursorRecording;
use moonsnap_domain::video_export::ExportResult;
use moonsnap_domain::video_project::{AudioWaveform, AutoZoomConfig, VideoProject};
pub use video_project::{
    apply_auto_zoom_to_project, clear_frame_cache, get_video_frame_cached,
    load_video_project_from_file,
};

// GPU-accelerated editor
pub use gpu_editor::EditorState;

// Webcam device listing
pub use webcam::{get_webcam_devices, WebcamDevice};

/// A visible process/window candidate for process-scoped system audio capture.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../src/types/generated/")]
pub struct SystemAudioProcess {
    pub process_id: u32,
    pub process_name: String,
    #[ts(type = "string | null")]
    pub window_title: Option<String>,
    #[ts(type = "string | null")]
    pub executable_path: Option<String>,
}

/// Get available webcam devices.
#[command]
pub fn list_webcam_devices() -> MoonSnapResult<Vec<WebcamDevice>> {
    get_webcam_devices()
}

// ============================================================================
// Capture Pre-warming
// ============================================================================

use parking_lot::Mutex as StdMutex;
use std::sync::OnceLock;

/// Pre-spawned webcam encoder pipe, ready to receive frames.
/// Created during prewarm, used when recording starts.
static PREPARED_WEBCAM_PIPE: OnceLock<StdMutex<Option<webcam::WebcamEncoderPipe>>> =
    OnceLock::new();

/// Pre-generated output path for the next recording.
static PREPARED_OUTPUT_PATH: OnceLock<StdMutex<Option<std::path::PathBuf>>> = OnceLock::new();
static LAST_CAPTURE_BLOCKED_NOTICE: OnceLock<StdMutex<Option<Instant>>> = OnceLock::new();
static VIDEO_PROJECT_SAVE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const CAPTURE_BLOCKED_NOTICE_DEBOUNCE: Duration = Duration::from_millis(1200);
const CAPTURE_BLOCKED_EVENT: &str = "capture-blocked-while-recording";
const CAPTURE_BLOCKED_MESSAGE: &str = "Recording in progress...";

fn get_prepared_webcam_pipe() -> &'static StdMutex<Option<webcam::WebcamEncoderPipe>> {
    PREPARED_WEBCAM_PIPE.get_or_init(|| StdMutex::new(None))
}

fn get_prepared_output_path() -> &'static StdMutex<Option<std::path::PathBuf>> {
    PREPARED_OUTPUT_PATH.get_or_init(|| StdMutex::new(None))
}

fn should_emit_capture_blocked_notice() -> bool {
    let state = LAST_CAPTURE_BLOCKED_NOTICE.get_or_init(|| StdMutex::new(None));
    let mut last_notice = state.lock();

    let now = Instant::now();
    if let Some(last_notice_at) = *last_notice {
        if now.duration_since(last_notice_at) < CAPTURE_BLOCKED_NOTICE_DEBOUNCE {
            return false;
        }
    }

    *last_notice = Some(now);
    true
}

pub fn block_capture_attempt_while_recording(app: &AppHandle) -> MoonSnapResult<bool> {
    let controller = RECORDING_CONTROLLER.lock().map_err(|e| e.to_string())?;
    if !controller.is_active() {
        return Ok(false);
    }
    drop(controller);

    if should_emit_capture_blocked_notice() {
        let _ = app.emit(CAPTURE_BLOCKED_EVENT, CAPTURE_BLOCKED_MESSAGE);
    }

    Ok(true)
}

/// Take the pre-generated output path if available.
pub fn take_prepared_output_path() -> Option<std::path::PathBuf> {
    get_prepared_output_path().lock().take()
}

/// Pre-warm capture resources when toolbar is shown.
/// This initializes webcam and screen capture so recording starts instantly.
#[command]
pub fn prewarm_capture() -> MoonSnapResult<()> {
    log::debug!("[PREWARM] Pre-warming capture resources...");

    // Pre-warm webcam if enabled
    let webcam_config = WEBCAM_CONFIG.read();
    let webcam_enabled = webcam_config.enabled;
    let device_index = webcam_config.device_index;
    drop(webcam_config); // Release lock before potentially slow operations

    if webcam_enabled {
        if !webcam::is_capture_running() {
            log::debug!(
                "[PREWARM] Starting webcam capture (device {})",
                device_index
            );
            if let Err(e) = webcam::start_capture_service(device_index) {
                log::warn!("[PREWARM] Webcam pre-warm failed: {}", e);
            }
        } else {
            log::debug!("[PREWARM] Webcam already running");
        }
    }

    // Pre-warm screen capture (DXGI) - load DLLs in background
    log::debug!("[PREWARM] Touching DXGI...");
    std::thread::spawn(|| {
        use windows_capture::monitor::Monitor;
        let _ = Monitor::enumerate(); // Loads DirectX DLLs
    });

    log::debug!("[PREWARM] Pre-warm complete");
    Ok(())
}

/// Prepare recording resources when selection is confirmed.
/// This spawns FFmpeg for webcam so recording starts instantly.
/// Called from frontend when user finishes drawing selection (before clicking Record).
/// Runs heavy work in background thread to avoid blocking UI.
///
/// NOTE: This function is idempotent - if called multiple times (e.g., due to React
/// double-render or StrictMode), it cancels any previous preparation before starting new.
#[command]
pub fn prepare_recording(format: RecordingFormat) -> MoonSnapResult<()> {
    log::debug!("[PREPARE] Preparing recording resources (background)...");

    // IMPORTANT: Cancel any existing prepared resources FIRST to avoid race conditions.
    // If prepare_recording is called twice quickly (React double-render), we need to
    // ensure the webcam pipe matches the output path that will actually be used.
    {
        let mut prepared = get_prepared_webcam_pipe().lock();
        if let Some(old_pipe) = prepared.take() {
            log::debug!("[PREPARE] Cancelling previous webcam pipe to avoid path mismatch");
            old_pipe.cancel();
        }
    }
    {
        let mut prepared = get_prepared_output_path().lock();
        if let Some(old_path) = prepared.take() {
            // Don't delete the folder - a background FFmpeg might still be starting up.
            // Just clear the reference; orphaned empty folders are harmless.
            log::debug!(
                "[PREPARE] Cleared previous output path reference: {:?}",
                old_path
            );
        }
    }

    // Generate output path now (before record click) - this is fast
    let settings = RecordingSettings {
        format,
        ..Default::default()
    };
    let output_path = generate_output_path(&settings)?;
    log::debug!("[PREPARE] Output path: {:?}", output_path);

    // Store for later use
    {
        let mut prepared = get_prepared_output_path().lock();
        *prepared = Some(output_path.clone());
    }

    // Check webcam settings (fast)
    let webcam_enabled = WEBCAM_CONFIG.read().enabled;

    if webcam_enabled && format == RecordingFormat::Mp4 {
        // For MP4, output_path is a folder - webcam goes inside as webcam.mp4
        let webcam_path = output_path.join("webcam.mp4");
        let expected_output_path = output_path.clone();

        // Spawn FFmpeg in background thread - this is the slow part
        std::thread::spawn(move || {
            log::debug!("[PREPARE] Spawning FFmpeg for webcam: {:?}", webcam_path);

            match webcam::WebcamEncoderPipe::new(webcam_path) {
                Ok(pipe) => {
                    // IMPORTANT: Before storing, verify this pipe's output path is still the current one.
                    // If prepare_recording was called again while we were spawning, our path is stale.
                    let current_path = get_prepared_output_path().lock();
                    let should_store = current_path.as_ref() == Some(&expected_output_path);

                    if should_store {
                        let mut prepared = get_prepared_webcam_pipe().lock();
                        // Double-check no other pipe was stored while we were checking
                        if let Some(existing) = prepared.take() {
                            log::debug!("[PREPARE] Cancelling superseded pipe");
                            existing.cancel();
                        }
                        *prepared = Some(pipe);
                        log::debug!("[PREPARE] FFmpeg spawned and ready");
                    } else {
                        log::debug!(
                            "[PREPARE] Discarding stale webcam pipe (path changed): {:?}",
                            expected_output_path
                        );
                        pipe.cancel();
                    }
                },
                Err(e) => {
                    log::warn!("[PREPARE] Failed to spawn FFmpeg: {}", e);
                },
            }
        });
    }

    log::debug!("[PREPARE] Recording preparation initiated");
    Ok(())
}

/// Stop pre-warmed resources (called when toolbar closes without recording).
#[command]
pub fn stop_prewarm() {
    log::debug!("[PREWARM] Stopping pre-warmed resources");

    // Cancel any prepared webcam pipe
    {
        let mut prepared = get_prepared_webcam_pipe().lock();
        if let Some(pipe) = prepared.take() {
            pipe.cancel();
            log::debug!("[PREWARM] Cancelled prepared webcam pipe");
        }
    }

    // Clear prepared output path
    {
        let mut prepared = get_prepared_output_path().lock();
        *prepared = None;
    }
}

// ============================================================================
// Native Webcam Preview Commands
// ============================================================================

/// Start native webcam capture service for preview.
/// Call this before showing the preview window.
#[command]
pub fn start_webcam_preview(device_index: usize) -> MoonSnapResult<()> {
    log::debug!(
        "[WEBCAM] start_webcam_preview(device_index={})",
        device_index
    );
    webcam::start_preview_service(device_index)
}

/// Stop native webcam capture service.
/// Call this when closing the preview window.
#[command]
pub fn stop_webcam_preview() {
    log::debug!("[WEBCAM] stop_webcam_preview()");
    webcam::stop_preview_service();
}

/// Get the latest webcam preview frame as base64 JPEG.
/// Returns None if no frame available yet.
#[command]
pub fn get_webcam_preview_frame(quality: Option<u8>) -> Option<String> {
    let q = quality.unwrap_or(80);
    let result = webcam::get_preview_frame_jpeg(q);
    if result.is_none() {
        // Log occasionally to debug
        static CALL_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let count = CALL_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if count.is_multiple_of(30) {
            log::debug!(
                "[WEBCAM] get_webcam_preview_frame: no frame available (call #{})",
                count
            );
        }
    }
    result
}

/// Get webcam preview frame dimensions.
/// Returns None if camera not yet capturing.
#[command]
pub fn get_webcam_preview_dimensions() -> Option<(u32, u32)> {
    webcam::get_preview_dimensions()
}

/// Check if native webcam capture is running.
#[command]
pub fn is_webcam_preview_running() -> bool {
    webcam::is_preview_active()
}

// ============================================================================
// GPU-Accelerated Webcam Preview Commands (Cap-style direct rendering)
// ============================================================================

/// Start GPU-accelerated webcam preview.
/// Renders camera frames directly to the window surface - no JPEG encoding or IPC polling.
#[command]
pub async fn start_gpu_webcam_preview(
    app: tauri::AppHandle,
    device_index: usize,
    size: WebcamSize,
    shape: WebcamShape,
    mirror: bool,
) -> MoonSnapResult<()> {
    log::debug!(
        "[WEBCAM] start_gpu_webcam_preview(device_index={}, size={:?}, shape={:?}, mirror={})",
        device_index,
        size,
        shape,
        mirror
    );

    // Set initial state before starting
    let state = webcam::GpuPreviewState::from_settings(size, shape, mirror);
    webcam::update_gpu_preview_state(state);

    // Get the webcam preview window
    let window = app
        .get_webview_window("webcam-preview")
        .ok_or_else(|| "Webcam preview window not found".to_string())?;

    // Ensure window has no decorations (title bar) - might get reset on restart
    let _ = window.set_decorations(false);

    // Also use Windows API directly to remove title bar (belt and suspenders)
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongW, SetWindowLongW, GWL_STYLE, WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
            WS_SYSMENU, WS_THICKFRAME,
        };

        if let Ok(hwnd) = window.hwnd() {
            unsafe {
                let hwnd = HWND(hwnd.0);
                let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
                // Remove title bar and related styles
                let new_style = style
                    & !(WS_CAPTION.0
                        | WS_THICKFRAME.0
                        | WS_SYSMENU.0
                        | WS_MINIMIZEBOX.0
                        | WS_MAXIMIZEBOX.0);
                SetWindowLongW(hwnd, GWL_STYLE, new_style as i32);
                log::debug!(
                    "[WEBCAM] Removed window decorations via Win32 API: 0x{:X} -> 0x{:X}",
                    style,
                    new_style
                );
            }
        }
    }

    // Start GPU preview - shape masking is done purely in shader (like Cap)
    // No SetWindowRgn needed - shader handles circular/rectangular masking with anti-aliasing
    webcam::start_gpu_preview(window.clone(), device_index)
}

/// Stop GPU-accelerated webcam preview.
#[command]
pub fn stop_gpu_webcam_preview() {
    log::debug!("[WEBCAM] stop_gpu_webcam_preview()");
    webcam::stop_gpu_preview();
}

/// Check if GPU webcam preview is running.
#[command]
pub fn is_gpu_webcam_preview_running() -> bool {
    webcam::is_gpu_preview_running()
}

/// Update GPU webcam preview settings (shape, size, mirror).
#[command]
pub async fn update_gpu_webcam_preview_settings(
    app: tauri::AppHandle,
    size: WebcamSize,
    shape: WebcamShape,
    mirror: bool,
) {
    log::debug!(
        "[WEBCAM] update_gpu_webcam_preview_settings(size={:?}, shape={:?}, mirror={})",
        size,
        shape,
        mirror
    );
    // Update both GPU state and window region (for transparency on Windows)
    webcam::update_preview_settings(&app, size, shape, mirror);
}

// ============================================================================
// New Camera Preview Manager Commands (Cap-style centralized lifecycle)
// ============================================================================

/// Show camera preview window.
///
/// Creates window HIDDEN, initializes wgpu, then shows window (Cap pattern).
/// Uses the CameraPreviewManager to ensure only ONE preview exists at a time.
#[command]
pub async fn show_camera_preview(app: tauri::AppHandle, device_index: usize) -> MoonSnapResult<()> {
    log::debug!(
        "[WEBCAM] show_camera_preview(device_index={})",
        device_index
    );
    webcam::show_camera_preview_async(app, device_index).await
}

/// Hide camera preview window.
///
/// Stops GPU preview and destroys the window.
#[command]
pub fn hide_camera_preview(app: tauri::AppHandle) {
    log::debug!("[WEBCAM] hide_camera_preview()");
    webcam::hide_camera_preview(&app);
}

/// Close webcam preview and disable webcam.
///
/// Called when user explicitly closes the preview from the preview window controls.
/// This hides the preview, disables the webcam in config, and emits an event
/// so all frontend windows can update their state.
#[command]
pub fn close_webcam_from_preview(app: tauri::AppHandle) {
    log::debug!("[WEBCAM] close_webcam_from_preview()");

    // Disable webcam in config FIRST
    crate::config::webcam::WEBCAM_CONFIG.write().enabled = false;

    // Emit event BEFORE hiding preview to ensure toolbar receives it
    // while everything is stable (hiding destroys the window)
    let _ = app.emit("webcam-disabled-from-preview", ());

    // Hide the preview window (this destroys the window)
    webcam::hide_camera_preview(&app);
}

/// Check if camera preview is currently showing.
#[command]
pub fn is_camera_preview_showing() -> bool {
    webcam::is_camera_preview_showing()
}

/// Notify that preview window was closed (called from window event listener).
#[command]
pub fn notify_preview_window_closed() {
    log::debug!("[WEBCAM] notify_preview_window_closed()");
    webcam::on_preview_window_close();
}

/// Get available audio output devices (speakers/headphones) for system audio capture.
#[command]
pub fn list_audio_output_devices() -> MoonSnapResult<Vec<AudioOutputDevice>> {
    moonsnap_capture::audio_wasapi::list_output_devices().map_err(|e| e.into())
}

/// Check whether this Windows build supports native process-scoped system audio capture.
#[command]
pub fn is_process_audio_capture_supported() -> bool {
    moonsnap_capture::audio_wasapi::is_process_loopback_supported()
}

/// Get visible process/window candidates for process-scoped system audio capture.
#[cfg(target_os = "windows")]
#[command]
pub fn list_system_audio_processes() -> MoonSnapResult<Vec<SystemAudioProcess>> {
    use std::collections::{HashMap, HashSet};
    use windows::Win32::{
        Foundation::{CloseHandle, BOOL, HWND, LPARAM, TRUE},
        System::Threading::{
            GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW,
            GetWindowThreadProcessId, IsWindowVisible, GWL_EXSTYLE, WS_EX_TOOLWINDOW,
        },
    };

    struct EnumContext {
        processes: HashMap<u32, SystemAudioProcess>,
        audio_session_process_by_name: HashMap<String, u32>,
        current_process_id: u32,
    }

    unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let context = unsafe { &mut *(lparam.0 as *mut EnumContext) };

        if let Some(process) = unsafe { get_system_audio_process_from_window(hwnd) } {
            if process.process_id != context.current_process_id {
                let process_name_key = process.process_name.to_lowercase();
                if let Some(audio_process_id) = context
                    .audio_session_process_by_name
                    .get(&process_name_key)
                    .copied()
                {
                    if let Some(audio_process) = context.processes.get_mut(&audio_process_id) {
                        if audio_process.window_title.is_none() {
                            audio_process.window_title = process.window_title;
                        }
                    }
                } else {
                    context
                        .processes
                        .entry(process.process_id)
                        .or_insert(process);
                }
            }
        }

        TRUE
    }

    unsafe fn get_system_audio_process_from_window(hwnd: HWND) -> Option<SystemAudioProcess> {
        if !IsWindowVisible(hwnd).as_bool() {
            return None;
        }

        let ex_styles = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if (ex_styles
            & isize::try_from(WS_EX_TOOLWINDOW.0).expect("window style constant fits in isize"))
            != 0
        {
            return None;
        }

        let mut process_id = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut process_id));
        if process_id == 0 {
            return None;
        }

        let title_len = GetWindowTextLengthW(hwnd);
        if title_len <= 0 {
            return None;
        }

        let mut title_buffer = vec![0u16; (title_len + 1) as usize];
        let copied = GetWindowTextW(hwnd, &mut title_buffer);
        if copied <= 0 {
            return None;
        }

        let title = String::from_utf16_lossy(&title_buffer[..copied as usize])
            .trim()
            .to_string();
        if title.is_empty() {
            return None;
        }

        let executable_path = unsafe { get_process_executable_path(process_id) };
        let process_name = executable_path
            .as_deref()
            .and_then(|path| {
                std::path::Path::new(path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| format!("Process {}", process_id));

        if process_name.to_lowercase().contains("moonsnap") {
            return None;
        }

        Some(SystemAudioProcess {
            process_id,
            process_name,
            window_title: Some(title),
            executable_path,
        })
    }

    unsafe fn get_process_executable_path(process_id: u32) -> Option<String> {
        let process_handle =
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).ok()?;

        let mut buffer = [0u16; 1024];
        let mut buffer_size = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            process_handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buffer.as_mut_ptr()),
            &mut buffer_size,
        );

        let _ = CloseHandle(process_handle);

        if result.is_ok() && buffer_size > 0 {
            Some(String::from_utf16_lossy(&buffer[..buffer_size as usize]))
        } else {
            None
        }
    }

    fn process_from_id(process_id: u32) -> Option<SystemAudioProcess> {
        let executable_path = unsafe { get_process_executable_path(process_id) };
        let process_name = executable_path
            .as_deref()
            .and_then(|path| {
                std::path::Path::new(path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| format!("Process {}", process_id));

        if process_name.to_lowercase().contains("moonsnap") {
            return None;
        }

        Some(SystemAudioProcess {
            process_id,
            process_name,
            window_title: None,
            executable_path,
        })
    }

    fn audio_session_process_ids() -> HashSet<u32> {
        let mut process_ids = HashSet::new();
        if let Err(error) = wasapi::initialize_mta().ok() {
            log::debug!(
                "[AUDIO] Failed to initialize COM for audio session enumeration: {:?}",
                error
            );
            return process_ids;
        }

        let Ok(enumerator) = wasapi::DeviceEnumerator::new() else {
            return process_ids;
        };
        let Ok(device) = enumerator.get_default_device(&wasapi::Direction::Render) else {
            return process_ids;
        };
        let Ok(session_manager) = device.get_iaudiosessionmanager() else {
            return process_ids;
        };
        let Ok(session_enumerator) = session_manager.get_audiosessionenumerator() else {
            return process_ids;
        };
        let Ok(count) = session_enumerator.get_count() else {
            return process_ids;
        };

        for index in 0..count {
            let Ok(session) = session_enumerator.get_session(index) else {
                continue;
            };
            let Ok(process_id) = session.get_process_id() else {
                continue;
            };
            if process_id > 0 {
                process_ids.insert(process_id);
            }
        }

        process_ids
    }

    let current_process_id = unsafe { GetCurrentProcessId() };
    let mut context = EnumContext {
        processes: HashMap::new(),
        audio_session_process_by_name: HashMap::new(),
        current_process_id,
    };

    for process_id in audio_session_process_ids() {
        if process_id == current_process_id {
            continue;
        }

        if let Some(process) = process_from_id(process_id) {
            context
                .audio_session_process_by_name
                .entry(process.process_name.to_lowercase())
                .or_insert(process_id);
            context.processes.insert(process_id, process);
        }
    }

    unsafe {
        let _ = EnumWindows(
            Some(enum_windows_proc),
            LPARAM(std::ptr::addr_of_mut!(context) as isize),
        );
    }

    let mut processes: Vec<_> = context.processes.into_values().collect();
    processes.sort_by(|a, b| {
        a.process_name
            .cmp(&b.process_name)
            .then_with(|| a.window_title.cmp(&b.window_title))
    });

    Ok(processes)
}

/// Non-Windows builds do not support process-scoped WASAPI system audio.
#[cfg(not(target_os = "windows"))]
#[command]
pub fn list_system_audio_processes() -> MoonSnapResult<Vec<SystemAudioProcess>> {
    Ok(Vec::new())
}

/// Get available audio input devices (microphones).
/// Uses wasapi to get full friendly names (e.g., "Headset (WH-1000XM3 Hands-Free AG Audio)")
#[command]
pub fn list_audio_input_devices() -> MoonSnapResult<Vec<AudioInputDevice>> {
    use wasapi::{initialize_mta, DeviceEnumerator, Direction};

    // Initialize COM for this thread
    let _ = initialize_mta();

    let enumerator = DeviceEnumerator::new()
        .map_err(|e| format!("Failed to create device enumerator: {:?}", e))?;

    // Get default device ID for comparison
    let default_id = enumerator
        .get_default_device(&Direction::Capture)
        .ok()
        .and_then(|d| d.get_id().ok());

    // Get all capture (input) devices
    let collection = enumerator
        .get_device_collection(&Direction::Capture)
        .map_err(|e| format!("Failed to get device collection: {:?}", e))?;

    let mut result = Vec::new();
    for (index, device_result) in collection.into_iter().enumerate() {
        if let Ok(device) = device_result {
            let device_id = device.get_id().ok();
            let is_default = device_id.is_some() && device_id == default_id;

            // get_friendlyname() returns full name like "Headset (WH-1000XM3 Hands-Free AG Audio)"
            let name = device
                .get_friendlyname()
                .unwrap_or_else(|_| "Unknown Device".to_string());

            log::debug!(
                "[AUDIO] Device {}: name='{}', is_default={}",
                index,
                name,
                is_default
            );

            result.push(AudioInputDevice {
                index,
                name,
                is_default,
            });
        }
    }

    log::debug!("[AUDIO] Found {} input devices", result.len());
    Ok(result)
}

/// Close the webcam preview window.
#[command]
pub async fn close_webcam_preview(app: tauri::AppHandle) -> MoonSnapResult<()> {
    // Route through preview manager to keep internal state synchronized.
    webcam::hide_camera_preview(&app);
    log::debug!("[WEBCAM] Preview window closed");
    Ok(())
}

/// Bring the webcam preview window to the front (above other topmost windows).
#[command]
pub async fn bring_webcam_preview_to_front(app: tauri::AppHandle) -> MoonSnapResult<()> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, SetForegroundWindow, SetWindowPos, HWND_TOPMOST, SWP_NOMOVE,
            SWP_NOSIZE, SWP_SHOWWINDOW,
        };

        if let Some(window) = app.get_webview_window("webcam-preview") {
            if let Ok(hwnd) = window.hwnd() {
                unsafe {
                    let hwnd = HWND(hwnd.0);
                    // First, set it as topmost
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                    // Then bring to top of z-order
                    let _ = BringWindowToTop(hwnd);
                    // And set as foreground window
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        }
    }
    Ok(())
}

/// Move the webcam preview window to an anchored position relative to selection bounds.
///
/// # Arguments
/// * `app` - Tauri app handle
/// * `anchor` - Anchor position (topLeft, topRight, bottomLeft, bottomRight)
/// * `sel_x` - Selection X coordinate (screen coordinates)
/// * `sel_y` - Selection Y coordinate (screen coordinates)
/// * `sel_width` - Selection width
/// * `sel_height` - Selection height
#[command]
pub async fn move_webcam_to_anchor(
    app: tauri::AppHandle,
    anchor: String,
    sel_x: i32,
    sel_y: i32,
    sel_width: i32,
    sel_height: i32,
) -> MoonSnapResult<()> {
    if let Some(window) = app.get_webview_window("webcam-preview") {
        // Get webcam size from settings
        let webcam_size = match WEBCAM_CONFIG.read().size {
            WebcamSize::Small => 160,
            WebcamSize::Large => 200,
        };

        let padding = 16; // Padding from selection edge

        // Calculate position based on anchor
        let (x, y) = match anchor.as_str() {
            "topLeft" => (sel_x + padding, sel_y + padding),
            "topRight" => (sel_x + sel_width - webcam_size - padding, sel_y + padding),
            "bottomLeft" => (sel_x + padding, sel_y + sel_height - webcam_size - padding),
            _ => (
                sel_x + sel_width - webcam_size - padding,
                sel_y + sel_height - webcam_size - padding,
            ),
        };

        log::debug!("[WEBCAM] Moving to anchor {} at ({}, {})", anchor, x, y);

        // Move the window
        window
            .set_position(tauri::Position::Physical(tauri::PhysicalPosition { x, y }))
            .map_err(|e| e.to_string())?;

        // Bring to front after moving
        bring_webcam_preview_to_front(app).await?;
    }

    Ok(())
}

/// Clamp the webcam preview position to stay within selection bounds after drag.
#[command]
pub async fn clamp_webcam_to_selection(
    app: tauri::AppHandle,
    sel_x: i32,
    sel_y: i32,
    sel_width: i32,
    sel_height: i32,
) -> MoonSnapResult<()> {
    if let Some(window) = app.get_webview_window("webcam-preview") {
        // Get webcam size from settings
        let webcam_size = match WEBCAM_CONFIG.read().size {
            WebcamSize::Small => 160,
            WebcamSize::Large => 200,
        };

        let padding = 16;

        // Get current window position
        let current_pos = window.outer_position().map_err(|e| e.to_string())?;
        let x = current_pos.x;
        let y = current_pos.y;

        // Calculate bounds
        let min_x = sel_x + padding;
        let max_x = sel_x + sel_width - webcam_size - padding;
        let min_y = sel_y + padding;
        let max_y = sel_y + sel_height - webcam_size - padding;

        // Clamp position
        let clamped_x = x.clamp(min_x, max_x);
        let clamped_y = y.clamp(min_y, max_y);

        // Only move if position changed
        if clamped_x != x || clamped_y != y {
            log::debug!(
                "[WEBCAM] Clamping from ({}, {}) to ({}, {})",
                x,
                y,
                clamped_x,
                clamped_y
            );
            window
                .set_position(tauri::Position::Physical(tauri::PhysicalPosition {
                    x: clamped_x,
                    y: clamped_y,
                }))
                .map_err(|e| e.to_string())?;
        }
    }

    Ok(())
}

// ============================================================================
// Webcam Preview Service (Native capture via nokhwa)
// ============================================================================
// Preview is now handled natively via WebcamCaptureService with shared WEBCAM_BUFFER.
// The browser polls for JPEG frames via get_webcam_preview_frame command.
// NOTE: start_webcam_preview, stop_webcam_preview, is_webcam_preview_running,
//       get_webcam_preview_frame, get_webcam_preview_dimensions are defined above
//       in the "Native Webcam Preview Commands" section.

/// Exclude the webcam preview window from screen capture.
/// Uses Windows SetWindowDisplayAffinity API to make the window invisible to capture.
#[command]
pub async fn exclude_webcam_from_capture(app: tauri::AppHandle) -> MoonSnapResult<()> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
        };

        if let Some(window) = app.get_webview_window("webcam-preview") {
            let hwnd = window
                .hwnd()
                .map_err(|e| format!("Failed to get HWND: {}", e))?;
            unsafe {
                SetWindowDisplayAffinity(HWND(hwnd.0), WDA_EXCLUDEFROMCAPTURE)
                    .map_err(|e| format!("Failed to exclude from capture: {:?}", e))?;
            }
            log::debug!("[WEBCAM] Preview window excluded from screen capture");
        }
    }
    Ok(())
}

// ============================================================================
// Browser-based Webcam Recording (MediaRecorder chunks from frontend)
// ============================================================================

use std::fs::{File, OpenOptions};
use std::io::Write;

lazy_static! {
    /// Active webcam recording file handle.
    static ref WEBCAM_RECORDING_FILE: Mutex<Option<File>> = Mutex::new(None);
}

/// Start webcam recording - creates the output file.
/// Called from frontend when screen recording starts.
#[command]
pub fn webcam_recording_start(output_path: String) -> MoonSnapResult<()> {
    let mut guard = WEBCAM_RECORDING_FILE.lock();

    // Close any existing file
    if guard.is_some() {
        log::warn!("[WEBCAM-REC] Previous recording not properly closed, closing now");
        *guard = None;
    }

    // Create new file
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&output_path)
        .map_err(|e| format!("Failed to create webcam recording file: {}", e))?;

    *guard = Some(file);
    log::info!("[WEBCAM-REC] Started recording to: {}", output_path);
    Ok(())
}

/// Write a chunk of webcam video data.
/// Called from frontend's MediaRecorder ondataavailable.
#[command]
pub fn webcam_recording_chunk(chunk: Vec<u8>) -> MoonSnapResult<()> {
    let mut guard = WEBCAM_RECORDING_FILE.lock();

    if let Some(ref mut file) = *guard {
        file.write_all(&chunk)
            .map_err(|e| format!("Failed to write webcam chunk: {}", e))?;
        log::trace!("[WEBCAM-REC] Wrote {} bytes", chunk.len());
        Ok(())
    } else {
        Err("Webcam recording not started".into())
    }
}

/// Stop webcam recording - closes the file.
/// Called from frontend when screen recording stops.
#[command]
pub fn webcam_recording_stop() -> MoonSnapResult<()> {
    let mut guard = WEBCAM_RECORDING_FILE.lock();

    if let Some(file) = guard.take() {
        // File is closed when dropped
        drop(file);
        log::info!("[WEBCAM-REC] Recording stopped and file closed");
        Ok(())
    } else {
        log::warn!("[WEBCAM-REC] Stop called but no recording active");
        Ok(())
    }
}

// ============================================================================
// Recording Commands
// ============================================================================

/// Start a new recording session.
#[command]
pub async fn start_recording(
    app: AppHandle,
    settings: RecordingSettings,
) -> MoonSnapResult<StartRecordingResult> {
    log::debug!(
        "[RECORDING] start_recording called with mode: {:?}",
        settings.mode
    );

    let mut settings = settings;
    settings.validate();

    // Check if FFmpeg is available (required for video/audio muxing and GIF encoding)
    if moonsnap_media::ffmpeg::find_ffmpeg().is_none() {
        return Err(
            "FFmpeg is not available. Please wait for it to download or restart the app.".into(),
        );
    }

    // Check if already recording
    {
        let controller = RECORDING_CONTROLLER.lock().map_err(|e| e.to_string())?;
        if controller.is_active() {
            return Err("A recording is already in progress".into());
        }
    }

    // Use prepared output path if available (from prepare_recording), else generate new one
    // NOTE: For quick capture, always regenerate path since prepare_recording doesn't know about quick_capture
    let output_path = if settings.quick_capture {
        // Quick capture: always generate fresh path (flat file, not folder)
        let _ = take_prepared_output_path(); // Discard any prepared path
        generate_output_path(&settings).unwrap_or_else(|_| {
            std::env::temp_dir().join(format!(
                "recording_{}.mp4",
                chrono::Local::now().format("%Y%m%d_%H%M%S")
            ))
        })
    } else {
        // Editor flow: use prepared path if available
        take_prepared_output_path().unwrap_or_else(|| {
            generate_output_path(&settings).unwrap_or_else(|_| {
                // Fallback to temp dir if generation fails - respect format
                let ext = match settings.format {
                    RecordingFormat::Gif => "gif",
                    RecordingFormat::Mp4 => "mp4",
                };
                std::env::temp_dir().join(format!(
                    "recording_{}.{}",
                    chrono::Local::now().format("%Y%m%d_%H%M%S"),
                    ext
                ))
            })
        })
    };

    log::debug!("[RECORDING] Using output path: {:?}", output_path);

    // Start recording via controller
    recorder::start_recording(app, settings.clone(), output_path).await?;

    Ok(StartRecordingResult {
        success: true,
        message: "Recording started".to_string(),
    })
}

/// Stop the current recording and save the file.
/// Returns immediately after sending the stop command.
/// The actual completion is signaled via 'recording-state-changed' event.
#[command]
pub async fn stop_recording(app: AppHandle) -> MoonSnapResult<()> {
    recorder::stop_recording(app).await
}

/// Cancel the current recording without saving.
#[command]
pub async fn cancel_recording(app: AppHandle) -> MoonSnapResult<()> {
    recorder::cancel_recording(app).await
}

/// Pause the current recording.
#[command]
pub async fn pause_recording(app: AppHandle) -> MoonSnapResult<()> {
    recorder::pause_recording(app).await
}

/// Resume a paused recording.
#[command]
pub async fn resume_recording(app: AppHandle) -> MoonSnapResult<()> {
    recorder::resume_recording(app).await
}

/// Get the current recording status.
#[command]
pub async fn get_recording_status() -> MoonSnapResult<RecordingStatus> {
    let controller = RECORDING_CONTROLLER.lock().map_err(|e| e.to_string())?;
    Ok(RecordingStatus {
        state: controller.state.clone(),
        settings: controller.settings.clone(),
    })
}

// ============================================================================
// Video Editor Commands
// ============================================================================

/// Load a video project from a screen recording file.
///
/// This command:
/// 1. Extracts video metadata (dimensions, duration, fps) using ffprobe
/// 2. Detects associated files (webcam: `_webcam.mp4`, cursor: `_cursor.json`)
/// 3. Creates a VideoProject with default configurations
///
/// # Arguments
/// * `video_path` - Path to the screen recording MP4 file
///
/// # Returns
/// A VideoProject ready for editing in the video editor UI.
#[command]
pub async fn load_video_project(video_path: String) -> MoonSnapResult<VideoProject> {
    // Use spawn_blocking to avoid starving the tokio async worker threads.
    // load_video_project_from_file may call ffprobe (blocking subprocess) for
    // legacy videos, and the asset-protocol handler shares this runtime.
    tokio::task::spawn_blocking(move || {
        let path = std::path::Path::new(&video_path);

        if !path.exists() {
            return Err(format!("Video file not found: {}", video_path).into());
        }

        load_video_project_from_file(path)
    })
    .await
    .map_err(|e| format!("Load project task panicked: {}", e))?
}

/// Save a video project to a JSON file.
///
/// For folder-based projects (screen_video is inside a folder):
///   Saves to `project.json` in the same folder, with relative paths.
///
/// For legacy flat file projects:
///   Saves alongside the video with `.moonsnap` extension.
#[command]
pub async fn save_video_project(project: VideoProject) -> MoonSnapResult<()> {
    let _guard = VIDEO_PROJECT_SAVE_LOCK.lock().await;
    tokio::task::spawn_blocking(move || save_video_project_blocking(project))
        .await
        .map_err(|e| format!("Save project task panicked: {}", e))?
}

fn save_video_project_blocking(mut project: VideoProject) -> MoonSnapResult<()> {
    let video_path = std::path::Path::new(&project.sources.screen_video);

    // Check if this is a folder-based project (video is inside a project folder)
    if let Some(parent) = video_path.parent() {
        // If the parent folder looks like a project folder (video is screen.mp4)
        if video_path.file_name().and_then(|n| n.to_str()) == Some("screen.mp4") {
            // Save to project.json in the folder, with relative paths
            let project_path = parent.join("project.json");

            // Convert absolute paths back to relative paths for storage
            let to_relative = |abs_path: &str| -> String {
                let path = std::path::Path::new(abs_path);
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(abs_path)
                    .to_string()
            };

            // Create a copy with relative paths for saving
            let mut save_project = project.clone();
            save_project.sources.screen_video = to_relative(&project.sources.screen_video);
            if let Some(ref p) = project.sources.webcam_video {
                save_project.sources.webcam_video = Some(to_relative(p));
            }
            if let Some(ref p) = project.sources.cursor_data {
                save_project.sources.cursor_data = Some(to_relative(p));
            }
            if let Some(ref p) = project.sources.audio_file {
                save_project.sources.audio_file = Some(to_relative(p));
            }
            if let Some(ref p) = project.sources.system_audio {
                save_project.sources.system_audio = Some(to_relative(p));
            }
            if let Some(ref p) = project.sources.microphone_audio {
                save_project.sources.microphone_audio = Some(to_relative(p));
            }
            if let Some(ref p) = project.sources.background_music {
                save_project.sources.background_music = Some(to_relative(p));
            }

            // Update timestamp
            save_project.updated_at = chrono::Utc::now().to_rfc3339();

            return save_project.save(&project_path).map_err(|e| e.into());
        }
    }

    // Legacy: save alongside video with .moonsnap extension
    let project_path = video_path.with_extension("moonsnap");
    project.updated_at = chrono::Utc::now().to_rfc3339();
    project.save(&project_path).map_err(|e| e.into())
}

/// Load cursor recording data from a JSON file.
///
/// This is used for auto-zoom cursor following and cursor interpolation.
#[command]
pub async fn load_cursor_recording_cmd(path: String) -> MoonSnapResult<CursorRecording> {
    tokio::task::spawn_blocking(move || {
        let cursor_path = std::path::Path::new(&path);

        if !cursor_path.exists() {
            return Err(format!("Cursor data file not found: {}", path).into());
        }

        cursor::load_cursor_recording(cursor_path)
    })
    .await
    .map_err(|e| format!("Load cursor task panicked: {}", e))?
}

/// Extract a video frame at the specified timestamp.
///
/// Returns a base64-encoded JPEG image. Uses caching to improve scrubbing performance.
///
/// # Arguments
/// * `video_path` - Path to the video file
/// * `timestamp_ms` - Timestamp in milliseconds
/// * `max_width` - Optional max width for scaling down (default: 1280)
/// * `tolerance_ms` - Cache tolerance in ms (default: 100ms, returns cached frame if within tolerance)
#[command]
pub async fn extract_frame(
    video_path: String,
    timestamp_ms: u64,
    max_width: Option<u32>,
    tolerance_ms: Option<u64>,
) -> MoonSnapResult<String> {
    tokio::task::spawn_blocking(move || {
        let path = std::path::Path::new(&video_path);

        if !path.exists() {
            return Err(format!("Video file not found: {}", video_path).into());
        }

        let max_w = max_width.unwrap_or(1280);
        let tolerance = tolerance_ms.unwrap_or(100);

        get_video_frame_cached(path, timestamp_ms, Some(max_w), tolerance)
    })
    .await
    .map_err(|e| format!("Extract frame task panicked: {}", e))?
}

/// Clear the frame cache for a video or all videos.
///
/// Call this when closing the video editor to free memory.
#[command]
pub fn clear_video_frame_cache(video_path: Option<String>) {
    let path = video_path.as_deref().map(std::path::Path::new);
    clear_frame_cache(path);
}

/// Extract audio waveform data for visualization.
///
/// Uses FFmpeg to downsample audio into a format suitable for waveform rendering.
#[command]
pub async fn extract_audio_waveform(
    audio_path: String,
    samples_per_second: Option<u32>,
) -> MoonSnapResult<AudioWaveform> {
    // Move all blocking subprocess work to a dedicated blocking thread so we
    // don't starve the tokio async worker threads.  The asset-protocol handler
    // shares this runtime, so blocking here would prevent video seeking from
    // completing — causing the editor to hang when scrubbing the timeline.
    tokio::task::spawn_blocking(move || {
        extract_audio_waveform_blocking(&audio_path, samples_per_second)
    })
    .await
    .map_err(|e| format!("Waveform task panicked: {}", e))?
}

/// Blocking implementation of audio waveform extraction.
/// Runs ffprobe + ffmpeg subprocesses (blocking I/O).
fn extract_audio_waveform_blocking(
    audio_path: &str,
    samples_per_second: Option<u32>,
) -> MoonSnapResult<AudioWaveform> {
    let path = std::path::Path::new(audio_path);

    if !path.exists() {
        return Err(format!("Audio file not found: {}", audio_path).into());
    }

    let sps = samples_per_second.unwrap_or(100);

    let ffmpeg_path =
        moonsnap_media::ffmpeg::find_ffmpeg().ok_or_else(|| "FFmpeg not found".to_string())?;
    let ffprobe_path =
        moonsnap_media::ffmpeg::find_ffprobe().ok_or_else(|| "ffprobe not found".to_string())?;

    // Get container duration via ffprobe so silent videos still return a stable empty waveform.
    let mut probe_cmd = std::process::Command::new(&ffprobe_path);
    probe_cmd
        .args(["-v", "quiet", "-print_format", "json", "-show_format"])
        .arg(path);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        probe_cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let probe_output = probe_cmd
        .output()
        .map_err(|e| format!("Failed to run ffprobe: {}", e))?;

    let probe_json: serde_json::Value = serde_json::from_slice(&probe_output.stdout)
        .map_err(|e| format!("Failed to parse ffprobe output: {}", e))?;

    let duration_secs = probe_json["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);

    let duration_ms = (duration_secs * 1000.0) as u64;

    if duration_ms == 0 {
        return Ok(AudioWaveform {
            samples: Vec::new(),
            duration_ms: 0,
            samples_per_second: sps,
        });
    }

    if !moonsnap_media::ffmpeg::video_has_audio_stream(&ffprobe_path, path) {
        return Ok(AudioWaveform {
            samples: Vec::new(),
            duration_ms,
            samples_per_second: sps,
        });
    }

    // Extract audio as raw PCM samples (mono, f32)
    let output = moonsnap_media::ffmpeg::create_hidden_command(&ffmpeg_path)
        .args([
            "-i",
            audio_path,
            "-vn",
            "-ac",
            "1",
            "-ar",
            &sps.to_string(),
            "-f",
            "f32le",
            "-acodec",
            "pcm_f32le",
            "-",
        ])
        .output()
        .map_err(|e| format!("Failed to run FFmpeg: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("FFmpeg failed: {}", stderr).into());
    }

    // Parse raw f32 samples
    let bytes = output.stdout;
    let num_samples = bytes.len() / 4;
    let mut samples = Vec::with_capacity(num_samples);

    for chunk in bytes.chunks_exact(4) {
        let sample = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        samples.push(sample.abs().min(1.0));
    }

    Ok(AudioWaveform {
        samples,
        duration_ms,
        samples_per_second: sps,
    })
}

/// Generate auto-zoom regions from cursor data.
///
/// Analyzes the cursor recording to find click events and creates zoom regions
/// that will zoom to each click location. This is the core of the "auto-zoom to clicks"
/// feature similar to ScreenStudio.
///
/// # Arguments
/// * `project` - The video project to generate zoom regions for
/// * `config` - Optional auto-zoom configuration. Uses defaults if not provided.
///
/// # Returns
/// Updated VideoProject with auto-generated zoom regions
#[command]
pub async fn generate_auto_zoom(
    project: VideoProject,
    config: Option<AutoZoomConfig>,
) -> MoonSnapResult<VideoProject> {
    let zoom_config = config.unwrap_or_default();

    log::info!(
        "[AUTO_ZOOM] Generating auto-zoom for project '{}' with scale={}, hold={}ms",
        project.name,
        zoom_config.scale,
        zoom_config.hold_duration_ms
    );

    apply_auto_zoom_to_project(project, &zoom_config)
}

/// Export a video project with zoom effects applied.
///
/// Takes a VideoProject and exports it to the specified format with all
/// configured zoom regions, applying smooth transitions.
///
/// Uses GPU-accelerated rendering for smooth zoom effects, then pipes
/// rendered frames to FFmpeg for encoding.
///
/// Progress is reported via `export-progress` events.
///
/// # Arguments
/// * `app` - Tauri app handle for progress events
/// * `project` - The video project to export
/// * `output_path` - Path where the exported video will be saved
///
/// # Returns
/// ExportResult with output file information
#[command]
pub async fn export_video(
    app: AppHandle,
    project: VideoProject,
    output_path: String,
    job_id: String,
) -> MoonSnapResult<ExportResult> {
    // Check if FFmpeg is available (required for video encoding)
    if moonsnap_media::ffmpeg::find_ffmpeg().is_none() {
        return Err(
            "FFmpeg is not available. Please wait for it to download or restart the app.".into(),
        );
    }

    log::info!(
        "[EXPORT] Starting GPU-accelerated export of '{}' to '{}'",
        project.name,
        output_path
    );

    let path = std::path::PathBuf::from(&output_path);

    // Ensure output directory exists
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create output directory: {}", e))?;
    }

    if !moonsnap_export::job_control::try_start_export(&job_id) {
        return Err("Another video export is already running".into());
    }

    // Use GPU-accelerated export pipeline (streaming decoders - 1 FFmpeg process each)
    let result =
        crate::rendering::export_video_gpu(app.clone(), project, output_path, job_id.clone()).await;
    moonsnap_export::job_control::finish_export(&job_id);
    let result = result?;

    log::info!(
        "[EXPORT] Export complete: {} bytes, {:.1}s",
        result.file_size_bytes,
        result.duration_secs
    );

    Ok(result)
}

/// Cancel a running video export.
///
/// Targets the active job so a late request cannot cancel a newer export.
/// The export will stop, kill FFmpeg, and delete the partial output file.
#[command]
pub fn cancel_export(job_id: String) -> MoonSnapResult<bool> {
    Ok(crate::rendering::exporter::request_cancel_export(&job_id))
}

/// Check if NVENC hardware encoding is available.
///
/// This tests if the system has an NVIDIA GPU with NVENC support
/// by running a quick FFmpeg encode test.
///
/// # Returns
/// true if NVENC is available, false otherwise
#[command]
pub async fn check_nvenc_available() -> MoonSnapResult<bool> {
    let ffmpeg_path = moonsnap_media::ffmpeg::find_ffmpeg().ok_or("FFmpeg not found")?;
    Ok(moonsnap_export::encoder_selection::is_nvenc_available(
        &ffmpeg_path,
    ))
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Generate a unique output path for the recording.
///
/// For video (MP4), returns a folder path that will contain:
///   - screen.mp4 (main recording)
///   - webcam.mp4 (optional)
///   - cursor.json (optional)
///   - system.wav, mic.wav (optional, deleted after muxing)
///   - project.json (video project metadata)
///
/// For GIF or quick capture MP4, returns a file path directly (no folder structure needed).
/// For editor MP4 (quick_capture = false), returns a folder path containing:
///   - screen.mp4 (main recording)
///   - webcam.mp4 (optional)
///   - cursor.json (optional)
///   - project.json (video project metadata)
pub fn generate_output_path(settings: &RecordingSettings) -> MoonSnapResult<PathBuf> {
    use moonsnap_capture::recorder_output_paths::{plan_recording_output, RecordingOutput};

    // Resolve the save directory (app setting, with sensible OS fallbacks).
    let save_dir = crate::commands::settings::get_default_save_dir_sync().unwrap_or_else(|_| {
        dirs::video_dir()
            .or_else(dirs::download_dir)
            .unwrap_or_else(std::env::temp_dir)
    });
    std::fs::create_dir_all(&save_dir)
        .map_err(|e| format!("Failed to create save directory: {}", e))?;

    // The structural decision (flat file vs project folder) lives in the
    // testable library; the command only supplies environment values and I/O.
    let timestamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
    let suffix = rand::random::<u16>();
    match plan_recording_output(
        &save_dir,
        settings.format,
        settings.quick_capture,
        &timestamp,
        suffix,
    ) {
        RecordingOutput::File(path) => Ok(path),
        RecordingOutput::ProjectFolder(folder) => {
            std::fs::create_dir_all(&folder)
                .map_err(|e| format!("Failed to create recording folder: {}", e))?;
            Ok(folder)
        },
    }
}

/// Emit a recording state change event to the frontend.
pub fn emit_state_change(app: &AppHandle, state: &RecordingState) {
    // Debug: log the serialized JSON to verify field names
    if let Ok(json) = serde_json::to_string(state) {
        log::debug!("[EMIT] recording-state-changed: {}", json);
    }

    #[cfg(desktop)]
    {
        let tray_state_ref = app.state::<Mutex<crate::TrayState>>();
        let tray_state = tray_state_ref.lock();
        let format = RECORDING_CONTROLLER
            .lock()
            .ok()
            .and_then(|controller| controller.settings.as_ref().map(|settings| settings.format));

        if let Err(error) = tray_state.update_recording_state(state, format) {
            log::warn!("Failed to update tray recording state: {}", error);
        }
    }

    let _ = app.emit("recording-state-changed", state);
}
// ============================================================================
// Audio Level Monitoring Commands
// ============================================================================

/// Start audio level monitoring.
///
/// Starts background threads that monitor audio input levels and emit
/// `audio-levels` events to the frontend at ~20Hz.
///
/// # Arguments
/// * `mic_device_index` - Optional microphone device index to monitor
/// * `monitor_system_audio` - Whether to monitor system audio (loopback)
#[command]
pub fn start_audio_monitoring(
    app: AppHandle,
    mic_device_index: Option<usize>,
    monitor_system_audio: bool,
    system_audio_scope: Option<moonsnap_capture_types::recording::SystemAudioScope>,
) -> MoonSnapResult<()> {
    audio_monitor::start_monitoring(
        app,
        mic_device_index,
        monitor_system_audio,
        system_audio_scope,
    )
}

/// Stop audio level monitoring.
#[command]
pub fn stop_audio_monitoring() -> MoonSnapResult<()> {
    audio_monitor::stop_monitoring()
}

/// Check if audio monitoring is currently active.
#[command]
pub fn is_audio_monitoring() -> bool {
    audio_monitor::is_monitoring()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_bindings_system_audio_process() {
        SystemAudioProcess::export_all().unwrap();
    }

    #[test]
    fn test_generate_output_path_editor_flow_creates_folder() {
        let settings = RecordingSettings {
            format: RecordingFormat::Mp4,
            quick_capture: false,
            ..Default::default()
        };
        let path = generate_output_path(&settings).unwrap();
        assert!(path.is_dir(), "Editor flow should create a directory");
        assert!(
            !path.to_string_lossy().ends_with(".mp4"),
            "Editor flow path should not end with .mp4, got: {:?}",
            path
        );
        let _ = std::fs::remove_dir(&path);
    }

    #[test]
    fn test_generate_output_path_quick_capture_no_moonsnap() {
        let settings = RecordingSettings {
            format: RecordingFormat::Mp4,
            quick_capture: true,
            ..Default::default()
        };
        let path = generate_output_path(&settings).unwrap();
        assert!(
            path.to_string_lossy().ends_with(".mp4"),
            "Quick capture should end with .mp4, got: {:?}",
            path
        );
        let _ = std::fs::remove_file(&path);
    }
}
