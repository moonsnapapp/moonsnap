//! Clean D3D11 video capture implementation using scap-direct3d.
//!
//! This replaces the messy scap_capture.rs with a simpler, more reliable approach
//! based on Cap's capture architecture.

// Some constructors/helpers kept for future use
#![allow(dead_code)]

use scap_direct3d::{Capturer, Frame, PixelFormat, Settings};
use scap_targets::Display;
use std::ffi::c_void;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, Receiver, TrySendError},
    Arc,
};
use std::time::Duration;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::D3D11_BOX;

use crate::frame_buffer::{copy_bgra_rows, FrameRowOrder};

/// A ref-counted Direct3D surface that can cross the capture callback boundary.
pub struct Direct3DSurfaceFrame {
    surface: scap_direct3d::FrameSurface,
}

impl Direct3DSurfaceFrame {
    pub fn as_raw(&self) -> *mut c_void {
        self.surface.as_raw()
    }
}

/// The frame transport selected for a capture session.
#[derive(Debug, Clone, Copy)]
pub enum FrameDelivery {
    /// Keep the frame on the GPU and fall back to mapped CPU rows only if the
    /// WinRT surface wrapper cannot be created.
    Direct3DSurface {
        cpu_fallback_row_order: FrameRowOrder,
    },
    /// Always map and copy the frame into CPU-owned BGRA bytes.
    CpuBuffer { row_order: FrameRowOrder },
}

pub enum D3DFramePayload {
    Direct3DSurface(Direct3DSurfaceFrame),
    CpuBuffer(Vec<u8>),
}

/// A captured video frame with metadata.
pub struct D3DFrame {
    pub payload: D3DFramePayload,
    pub width: u32,
    pub height: u32,
    pub timestamp_100ns: i64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct D3DCaptureStats {
    pub dropped_channel_full: u64,
    pub cpu_surface_fallbacks: u64,
}

/// Configuration for D3D capture.
pub struct D3DCaptureConfig {
    pub display_index: usize,
    pub fps: u32,
    pub show_cursor: bool,
    pub crop: Option<(u32, u32, u32, u32)>, // (x, y, width, height)
    pub frame_delivery: FrameDelivery,
}

/// D3D11 video capture using Windows Graphics Capture API.
pub struct D3DVideoCapture {
    frame_rx: Receiver<D3DFrame>,
    stop_flag: Arc<AtomicBool>,
    width: u32,
    height: u32,
    dropped_channel_full: Arc<AtomicU64>,
    cpu_surface_fallbacks: Arc<AtomicU64>,
    _capturer: Option<Capturer>,
}

impl D3DVideoCapture {
    /// Create a new D3D capture for a display.
    pub fn new(config: D3DCaptureConfig) -> Result<Self, String> {
        let displays = Display::list();
        let display = displays
            .get(config.display_index)
            .ok_or_else(|| format!("Display {} not found", config.display_index))?;

        let capture_item = display
            .raw_handle()
            .try_as_capture_item()
            .map_err(|e| format!("Failed to create capture item: {}", e))?;

        let display_size = display
            .physical_size()
            .ok_or("Failed to get display size")?;

        // Get display dimensions
        let (width, height) = if let Some((x, y, w, h)) = config.crop {
            if w == 0 || h == 0 {
                return Err("Crop region has zero dimensions".to_string());
            }

            let display_width = display_size.width() as u32;
            let display_height = display_size.height() as u32;
            let right = x
                .checked_add(w)
                .ok_or_else(|| "Crop region overflows display coordinates".to_string())?;
            let bottom = y
                .checked_add(h)
                .ok_or_else(|| "Crop region overflows display coordinates".to_string())?;

            if x >= display_width
                || y >= display_height
                || right > display_width
                || bottom > display_height
            {
                return Err(format!(
                    "Crop region ({}, {}) {}x{} is outside display {}x{}",
                    x, y, w, h, display_width, display_height
                ));
            }

            (w, h)
        } else {
            (display_size.width() as u32, display_size.height() as u32)
        };

        // Build settings
        let mut settings = Settings {
            pixel_format: PixelFormat::B8G8R8A8Unorm, // BGRA for compatibility
            fps: Some(config.fps),
            ..Default::default()
        };

        // Configure border (hide yellow border on Win11+)
        if Settings::can_is_border_required().unwrap_or(false) {
            settings.is_border_required = Some(false);
        }

        // Configure cursor capture
        if Settings::can_is_cursor_capture_enabled().unwrap_or(false) {
            settings.is_cursor_capture_enabled = Some(config.show_cursor);
        }

        // Configure frame rate
        if Settings::can_min_update_interval().unwrap_or(false) {
            settings.min_update_interval = Some(Duration::from_secs_f64(1.0 / config.fps as f64));
        }

        // Configure crop
        if let Some((x, y, w, h)) = config.crop {
            settings.crop = Some(D3D11_BOX {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
                front: 0,
                back: 1,
            });
        }

        // Create channel for frames
        let (frame_tx, frame_rx) = mpsc::sync_channel::<D3DFrame>(4);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_flag_callback = stop_flag.clone();
        let frame_delivery = config.frame_delivery;
        let dropped_channel_full = Arc::new(AtomicU64::new(0));
        let dropped_channel_full_callback = Arc::clone(&dropped_channel_full);
        let cpu_surface_fallbacks = Arc::new(AtomicU64::new(0));
        let cpu_surface_fallbacks_callback = Arc::clone(&cpu_surface_fallbacks);
        let surface_fallback_logged = Arc::new(AtomicBool::new(false));
        let surface_fallback_logged_callback = Arc::clone(&surface_fallback_logged);

        // Create capturer with frame callback
        let capturer = Capturer::new(
            capture_item,
            settings,
            move |frame: Frame| {
                if stop_flag_callback.load(Ordering::Relaxed) {
                    return Ok(());
                }

                let width = frame.width();
                let height = frame.height();
                let timestamp_100ns = frame.inner().SystemRelativeTime()?.Duration;

                let payload = match frame_delivery {
                    FrameDelivery::Direct3DSurface {
                        cpu_fallback_row_order,
                    } => match frame.surface() {
                        Ok(surface) => {
                            D3DFramePayload::Direct3DSurface(Direct3DSurfaceFrame {
                                surface: frame.into_surface_frame(surface),
                            })
                        },
                        Err(error) => {
                            cpu_surface_fallbacks_callback.fetch_add(1, Ordering::Relaxed);
                            if !surface_fallback_logged_callback.swap(true, Ordering::Relaxed) {
                                log::warn!(
                                    "[CAPTURE] Direct3D surface wrapping failed; using CPU fallback: {error}"
                                );
                            }
                            let buffer = frame.as_buffer()?;
                            let data = match copy_bgra_rows(
                                buffer.data(),
                                buffer.width(),
                                buffer.height(),
                                buffer.stride(),
                                cpu_fallback_row_order,
                            ) {
                                Ok(data) => data,
                                Err(error) => {
                                    log::warn!("[CAPTURE] Dropping invalid mapped frame: {error}");
                                    return Ok(());
                                },
                            };
                            D3DFramePayload::CpuBuffer(data)
                        },
                    },
                    FrameDelivery::CpuBuffer { row_order } => {
                        let buffer = frame.as_buffer()?;
                        let data = match copy_bgra_rows(
                            buffer.data(),
                            buffer.width(),
                            buffer.height(),
                            buffer.stride(),
                            row_order,
                        ) {
                            Ok(data) => data,
                            Err(error) => {
                                log::warn!("[CAPTURE] Dropping invalid mapped frame: {error}");
                                return Ok(());
                            },
                        };
                        D3DFramePayload::CpuBuffer(data)
                    },
                };

                let d3d_frame = D3DFrame {
                    payload,
                    width,
                    height,
                    timestamp_100ns,
                };

                // Non-blocking send - drop frame if channel is full
                match frame_tx.try_send(d3d_frame) {
                    Ok(()) => {},
                    Err(TrySendError::Full(_)) => {
                        dropped_channel_full_callback.fetch_add(1, Ordering::Relaxed);
                    },
                    Err(TrySendError::Disconnected(_)) => {
                        stop_flag_callback.store(true, Ordering::Relaxed);
                    },
                }
                Ok(())
            },
            || {
                log::debug!("Capture session closed");
                Ok(())
            },
            None, // Let capturer create its own D3D device
        )
        .map_err(|e| format!("Failed to create capturer: {}", e))?;

        Ok(Self {
            frame_rx,
            stop_flag,
            width,
            height,
            dropped_channel_full,
            cpu_surface_fallbacks,
            _capturer: Some(capturer),
        })
    }

    /// Create capture for primary display.
    pub fn new_primary(fps: u32, show_cursor: bool) -> Result<Self, String> {
        // Find primary display index
        let displays = Display::list();
        let primary = Display::primary();
        let primary_id = primary.id();

        let display_index = displays
            .iter()
            .position(|d| d.id() == primary_id)
            .unwrap_or(0);

        Self::new(D3DCaptureConfig {
            display_index,
            fps,
            show_cursor,
            crop: None,
            frame_delivery: FrameDelivery::CpuBuffer {
                row_order: FrameRowOrder::TopDown,
            },
        })
    }

    /// Create capture for a specific display by index.
    pub fn new_display(display_index: usize, fps: u32, show_cursor: bool) -> Result<Self, String> {
        Self::new(D3DCaptureConfig {
            display_index,
            fps,
            show_cursor,
            crop: None,
            frame_delivery: FrameDelivery::CpuBuffer {
                row_order: FrameRowOrder::TopDown,
            },
        })
    }

    /// Create capture for a window by HWND.
    ///
    /// **DEPRECATED**: This uses WGC's CreateForWindow which fails for WebView2/transparent windows.
    /// Use display capture + crop instead (see `CaptureSource::new_window` in `capture_source.rs`).
    #[deprecated(
        note = "WGC window capture fails for WebView2/transparent windows. Use display capture + crop via CaptureSource::new_window instead."
    )]
    pub fn new_window(window_hwnd: isize, fps: u32, show_cursor: bool) -> Result<Self, String> {
        use windows::Graphics::Capture::GraphicsCaptureItem;
        use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

        let hwnd = HWND(window_hwnd as *mut _);

        // Create capture item from window
        let capture_item: GraphicsCaptureItem = unsafe {
            let interop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                    .map_err(|e| format!("Failed to get interop: {}", e))?;
            interop
                .CreateForWindow(hwnd)
                .map_err(|e| format!("Failed to create capture item for window: {}", e))?
        };

        // Get window size
        let size = capture_item
            .Size()
            .map_err(|e| format!("Failed to get window size: {}", e))?;

        let width = size.Width as u32;
        let height = size.Height as u32;

        // Build settings
        let mut settings = Settings {
            pixel_format: PixelFormat::B8G8R8A8Unorm,
            fps: Some(fps),
            ..Default::default()
        };

        // Configure border (hide yellow border on Win11+)
        if Settings::can_is_border_required().unwrap_or(false) {
            settings.is_border_required = Some(false);
        }

        // Configure cursor capture
        if Settings::can_is_cursor_capture_enabled().unwrap_or(false) {
            settings.is_cursor_capture_enabled = Some(show_cursor);
        }

        // Configure frame rate
        if Settings::can_min_update_interval().unwrap_or(false) {
            settings.min_update_interval = Some(Duration::from_secs_f64(1.0 / fps as f64));
        }

        // Create channel for frames
        let (frame_tx, frame_rx) = mpsc::sync_channel::<D3DFrame>(4);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_flag_callback = stop_flag.clone();

        // Create capturer with frame callback
        let capturer = Capturer::new(
            capture_item,
            settings,
            move |frame: Frame| {
                if stop_flag_callback.load(Ordering::Relaxed) {
                    return Ok(());
                }

                let buffer = frame.as_buffer()?;
                let data = buffer.to_vec_no_stride();

                let d3d_frame = D3DFrame {
                    payload: D3DFramePayload::CpuBuffer(data),
                    width: frame.width(),
                    height: frame.height(),
                    timestamp_100ns: frame.inner().SystemRelativeTime()?.Duration,
                };

                let _ = frame_tx.try_send(d3d_frame);
                Ok(())
            },
            || {
                log::debug!("Window capture session closed");
                Ok(())
            },
            None,
        )
        .map_err(|e| format!("Failed to create window capturer: {}", e))?;

        Ok(Self {
            frame_rx,
            stop_flag,
            width,
            height,
            dropped_channel_full: Arc::new(AtomicU64::new(0)),
            cpu_surface_fallbacks: Arc::new(AtomicU64::new(0)),
            _capturer: Some(capturer),
        })
    }

    /// Create capture with crop region.
    pub fn new_region(
        display_index: usize,
        crop: (u32, u32, u32, u32),
        fps: u32,
        show_cursor: bool,
    ) -> Result<Self, String> {
        Self::new(D3DCaptureConfig {
            display_index,
            fps,
            show_cursor,
            crop: Some(crop),
            frame_delivery: FrameDelivery::CpuBuffer {
                row_order: FrameRowOrder::TopDown,
            },
        })
    }

    /// Start capturing.
    pub fn start(&mut self) -> Result<(), String> {
        if let Some(ref mut capturer) = self._capturer {
            capturer
                .start()
                .map_err(|e| format!("Failed to start capture: {}", e))?;
        }
        Ok(())
    }

    /// Get the next frame with timeout.
    pub fn get_frame(&self, timeout_ms: u64) -> Option<D3DFrame> {
        self.frame_rx
            .recv_timeout(Duration::from_millis(timeout_ms))
            .ok()
    }

    /// Wait for first frame to get actual dimensions.
    pub fn wait_for_first_frame(&self, timeout_ms: u64) -> Option<(u32, u32, D3DFrame)> {
        let frame = self.get_frame(timeout_ms)?;
        Some((frame.width, frame.height, frame))
    }

    /// Get capture width.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Get capture height.
    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn stats(&self) -> D3DCaptureStats {
        D3DCaptureStats {
            dropped_channel_full: self.dropped_channel_full.load(Ordering::Relaxed),
            cpu_surface_fallbacks: self.cpu_surface_fallbacks.load(Ordering::Relaxed),
        }
    }

    /// Stop capturing.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(ref mut capturer) = self._capturer {
            let _ = capturer.stop();
        }
    }
}

impl Drop for D3DVideoCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Get display bounds for cursor coordinate mapping.
pub fn get_display_bounds(display_index: usize) -> Option<(i32, i32, u32, u32)> {
    let displays = Display::list();
    let display = displays.get(display_index)?;
    let bounds = display.physical_bounds()?;

    Some((
        bounds.position().x() as i32,
        bounds.position().y() as i32,
        bounds.size().width() as u32,
        bounds.size().height() as u32,
    ))
}

/// Get primary display index.
pub fn get_primary_display_index() -> usize {
    let displays = Display::list();
    let primary = Display::primary();
    let primary_id = primary.id();

    displays
        .iter()
        .position(|d| d.id() == primary_id)
        .unwrap_or(0)
}
