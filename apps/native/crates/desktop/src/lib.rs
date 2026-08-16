use std::{borrow::Cow, fs, path::PathBuf};

use gpui::{
    App, AppContext as _, AssetSource, KeyBinding, SharedString, TitlebarOptions,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, actions, px, size,
};
use moonsnap_ui::{
    CancelCapture, CaptureToolbarApp, InitialView, MoonSnapApp, OpenCaptureToolbar, ShowComponents,
    ShowImageEditor, ShowLibrary, ShowVideoEditor, ToggleCaptureRecording, ToggleCompact,
};

actions!(moonsnap_desktop, [Quit]);

fn open_capture_toolbar(cx: &mut App) {
    if let Some(window_handle) = cx
        .windows()
        .into_iter()
        .find_map(|handle| handle.downcast::<CaptureToolbarApp>())
    {
        let _ = window_handle.update(cx, |_, window, _| window.activate_window());
        return;
    }

    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: None,
            appears_transparent: true,
            ..TitlebarOptions::default()
        }),
        // A normal/floating HWND retains DWM's rectangular frame shadow even when its
        // client surface is transparent. The capture toolbar owns its entire chrome,
        // so use the frameless topmost utility-window style instead.
        kind: WindowKind::PopUp,
        window_background: WindowBackgroundAppearance::Transparent,
        app_owns_titlebar_drag: true,
        is_resizable: false,
        window_bounds: Some(WindowBounds::centered(size(px(486.), px(143.)), cx)),
        window_min_size: Some(size(px(486.), px(108.))),
        ..WindowOptions::default()
    };

    match cx.open_window(options, |window, cx| {
        window.set_window_title("MoonSnap Capture");
        cx.new(|cx| CaptureToolbarApp::new(window, cx))
    }) {
        Ok(_) => cx.activate(true),
        Err(error) => eprintln!("failed to open MoonSnap capture toolbar: {error}"),
    }
}

struct MoonSnapAssets {
    wallpaper_thumbnails: PathBuf,
    icons: gpui_component_assets::Assets,
}

impl AssetSource for MoonSnapAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let native_icon: Option<&'static [u8]> = match path {
            "moonsnap-icons/camera.svg" => Some(include_bytes!("../../../assets/icons/camera.svg")),
            "moonsnap-icons/monitor.svg" => {
                Some(include_bytes!("../../../assets/icons/monitor.svg"))
            }
            "moonsnap-icons/app-window.svg" => {
                Some(include_bytes!("../../../assets/icons/app-window.svg"))
            }
            "moonsnap-icons/scan.svg" => Some(include_bytes!("../../../assets/icons/scan.svg")),
            "moonsnap-icons/video.svg" => Some(include_bytes!("../../../assets/icons/video.svg")),
            "moonsnap-icons/image-play.svg" => {
                Some(include_bytes!("../../../assets/icons/image-play.svg"))
            }
            "moonsnap-icons/microphone.svg" => {
                Some(include_bytes!("../../../assets/icons/microphone.svg"))
            }
            "moonsnap-icons/volume.svg" => Some(include_bytes!("../../../assets/icons/volume.svg")),
            "moonsnap-icons/record.svg" => Some(include_bytes!("../../../assets/icons/record.svg")),
            "moonsnap-icons/stop.svg" => Some(include_bytes!("../../../assets/icons/stop.svg")),
            _ => None,
        };
        if let Some(bytes) = native_icon {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if path.starts_with("icons/") {
            return self.icons.load(path);
        }
        fs::read(self.wallpaper_thumbnails.join(path))
            .map(|bytes| Some(Cow::Owned(bytes)))
            .map_err(Into::into)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        if path.starts_with("moonsnap-icons/") {
            return Ok(Vec::new());
        }
        if path.starts_with("icons/") {
            return self.icons.list(path);
        }
        fs::read_dir(self.wallpaper_thumbnails.join(path))
            .map(|entries| {
                entries
                    .filter_map(|entry| {
                        entry
                            .ok()
                            .and_then(|entry| entry.file_name().into_string().ok())
                            .map(SharedString::from)
                    })
                    .collect()
            })
            .map_err(Into::into)
    }
}

pub fn run(initial: InitialView, title: &'static str) {
    let wallpaper_thumbnails =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../desktop/public/wallpapers/thumbs");

    gpui_platform::application()
        .with_assets(MoonSnapAssets {
            wallpaper_thumbnails,
            icons: gpui_component_assets::Assets,
        })
        .run(move |cx: &mut App| {
            moonsnap_ui::init(cx);
            cx.bind_keys([
                KeyBinding::new("ctrl-1", ShowLibrary, Some("MoonSnap")),
                KeyBinding::new("ctrl-2", ShowImageEditor, Some("MoonSnap")),
                KeyBinding::new("ctrl-3", ShowVideoEditor, Some("MoonSnap")),
                KeyBinding::new("ctrl-4", ShowComponents, Some("MoonSnap")),
                KeyBinding::new("ctrl-shift-c", OpenCaptureToolbar, Some("MoonSnap")),
                KeyBinding::new("ctrl-shift-d", ToggleCompact, Some("MoonSnap")),
                KeyBinding::new("escape", CancelCapture, Some("CaptureToolbar")),
                KeyBinding::new("space", ToggleCaptureRecording, Some("CaptureToolbar")),
                KeyBinding::new("ctrl-q", Quit, None),
            ]);
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.on_action(|_: &OpenCaptureToolbar, cx| open_capture_toolbar(cx));
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    ..TitlebarOptions::default()
                }),
                app_owns_titlebar_drag: true,
                window_bounds: Some(WindowBounds::centered(size(px(1280.), px(820.)), cx)),
                window_min_size: Some(size(px(860.), px(560.))),
                ..WindowOptions::default()
            };

            cx.open_window(options, move |window, cx| {
                window.set_window_title(title);
                cx.new(|_| MoonSnapApp::new(initial))
            })
            .expect("failed to open the MoonSnap GPUI window");
            cx.activate(true);
        });
}

pub fn run_capture_toolbar() {
    let wallpaper_thumbnails =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../desktop/public/wallpapers/thumbs");

    gpui_platform::application()
        .with_assets(MoonSnapAssets {
            wallpaper_thumbnails,
            icons: gpui_component_assets::Assets,
        })
        .run(|cx: &mut App| {
            moonsnap_ui::init(cx);
            cx.bind_keys([
                KeyBinding::new("escape", CancelCapture, Some("CaptureToolbar")),
                KeyBinding::new("space", ToggleCaptureRecording, Some("CaptureToolbar")),
                KeyBinding::new("ctrl-q", Quit, None),
            ]);
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            open_capture_toolbar(cx);
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use moonsnap_ui::MoonIconName;

    #[test]
    fn every_semantic_icon_resolves_to_an_embedded_svg() {
        let assets = MoonSnapAssets {
            wallpaper_thumbnails: PathBuf::new(),
            icons: gpui_component_assets::Assets,
        };

        for icon in MoonIconName::ALL {
            let path = icon.asset_path();
            let bytes = assets
                .load(path)
                .unwrap_or_else(|error| panic!("failed to load {path}: {error}"));
            let bytes = bytes.unwrap_or_else(|| panic!("missing embedded icon asset: {path}"));
            let svg = std::str::from_utf8(bytes.as_ref())
                .unwrap_or_else(|error| panic!("icon is not UTF-8 SVG {path}: {error}"));
            assert!(
                svg.contains("currentColor"),
                "icon cannot inherit the MoonSnap control color: {path}"
            );
        }
    }
}
