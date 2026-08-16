mod app;
mod button;
mod capture_toolbar;
mod icon;
mod theme;

pub use app::{
    InitialView, MoonSnapApp, OpenCaptureToolbar, ShowComponents, ShowImageEditor, ShowLibrary,
    ShowVideoEditor, ToggleCompact,
};
pub use button::{ButtonVariant, MoonButton};
pub use capture_toolbar::{
    CancelCapture, CaptureKind, CapturePhase, CaptureSource, CaptureToolbarApp,
    ToggleCaptureRecording,
};
pub use icon::{MoonIcon, MoonIconName};
pub use theme::{MoonSnapPalette, install_theme, palette};

use gpui::App;

/// Initializes the shared Base behavior layer before installing MoonSnap's
/// semantic visual tokens. Call this once before opening any window.
pub fn init(cx: &mut App) {
    gpui_component::init(cx);
    install_theme(cx);
}
