use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, Context, DismissEvent, Entity, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, WindowControlArea, actions,
    div, ease_out_quint, linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px, rgb,
    size,
};
use gpui_base::{h_flex, v_flex};
use gpui_component::menu::{PopupMenu, PopupMenuItem};

use crate::{ButtonVariant, MoonButton, MoonIcon, MoonIconName, palette};

actions!(capture_toolbar, [CancelCapture, ToggleCaptureRecording]);

const CAPTURE_TOOLBAR_WIDTH: f32 = 486.;
const DEVICE_MENU_WIDTH: f32 = 220.;
const DEVICE_MENU_HEIGHT: f32 = 124.;
const DEVICE_MENU_GAP: f32 = 6.;
const CAPTURE_TOOLBAR_PAINT_BLEED: f32 = 12.;
const DEVICE_MENU_PAINT_BLEED: f32 = 12.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureKind {
    #[default]
    Video,
    Gif,
    Photo,
}

impl CaptureKind {
    fn label(self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Gif => "GIF",
            Self::Photo => "Photo",
        }
    }

    fn icon(self) -> MoonIconName {
        match self {
            Self::Video => MoonIconName::Video,
            Self::Gif => MoonIconName::Gif,
            Self::Photo => MoonIconName::Image,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureSource {
    Display,
    Window,
    Area,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureDeviceKind {
    Webcam,
    Microphone,
    SystemAudio,
}

impl CaptureDeviceKind {
    fn title(self) -> &'static str {
        match self {
            Self::Webcam => "Camera",
            Self::Microphone => "Microphone",
            Self::SystemAudio => "System audio",
        }
    }

    fn icon(self) -> MoonIconName {
        match self {
            Self::Webcam => MoonIconName::Video,
            Self::Microphone => MoonIconName::Microphone,
            Self::SystemAudio => MoonIconName::SystemAudio,
        }
    }

    fn choices(self) -> &'static [(&'static str, Option<&'static str>)] {
        match self {
            Self::Webcam => &[
                ("Off", None),
                ("Integrated camera", Some("Integrated camera")),
                ("External camera", Some("External camera")),
            ],
            Self::Microphone => &[
                ("Off", None),
                ("Default microphone", Some("Default microphone")),
                (
                    "Communications microphone",
                    Some("Communications microphone"),
                ),
            ],
            Self::SystemAudio => &[
                ("Off", None),
                ("Default output", Some("Default output")),
                ("Speakers / headphones", Some("Speakers / headphones")),
            ],
        }
    }
}

impl CaptureSource {
    fn label(self) -> &'static str {
        match self {
            Self::Display => "Display",
            Self::Window => "Window",
            Self::Area => "Area",
        }
    }

    fn icon(self) -> MoonIconName {
        match self {
            Self::Display => MoonIconName::Display,
            Self::Window => MoonIconName::Window,
            Self::Area => MoonIconName::Area,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CapturePhase {
    #[default]
    Selection,
    Starting {
        countdown: u8,
    },
    Recording {
        elapsed_seconds: u64,
    },
    Paused {
        elapsed_seconds: u64,
    },
    Processing,
    Error {
        message: SharedString,
    },
}

#[derive(Debug, PartialEq, Eq)]
struct CaptureToolbarState {
    kind: CaptureKind,
    source: Option<CaptureSource>,
    phase: CapturePhase,
    width: u32,
    height: u32,
    microphone_enabled: bool,
    system_audio_enabled: bool,
    webcam_enabled: bool,
    microphone_device: Option<SharedString>,
    system_audio_device: Option<SharedString>,
    webcam_device: Option<SharedString>,
    settings_expanded: bool,
}

impl Default for CaptureToolbarState {
    fn default() -> Self {
        Self {
            kind: CaptureKind::Video,
            source: None,
            phase: CapturePhase::Selection,
            width: 1920,
            height: 1080,
            microphone_enabled: true,
            system_audio_enabled: true,
            webcam_enabled: false,
            microphone_device: Some("Default microphone".into()),
            system_audio_device: Some("Default output".into()),
            webcam_device: None,
            settings_expanded: false,
        }
    }
}

impl CaptureToolbarState {
    fn is_busy(&self) -> bool {
        !matches!(
            self.phase,
            CapturePhase::Selection | CapturePhase::Error { .. }
        )
    }

    fn select_kind(&mut self, kind: CaptureKind) {
        if self.is_busy() {
            return;
        }
        self.kind = kind;
        if kind != CaptureKind::Video {
            self.webcam_enabled = false;
        }
    }

    fn select_source(&mut self, source: CaptureSource) {
        if !self.is_busy() {
            self.source = Some(source);
        }
    }

    fn start(&mut self) -> bool {
        if self.source.is_none() || self.is_busy() {
            return false;
        }
        self.phase = CapturePhase::Starting { countdown: 3 };
        true
    }

    fn finish_countdown(&mut self) {
        if matches!(self.phase, CapturePhase::Starting { .. }) {
            self.phase = CapturePhase::Recording { elapsed_seconds: 0 };
        }
    }

    fn toggle_pause(&mut self) {
        self.phase = match self.phase.clone() {
            CapturePhase::Recording { elapsed_seconds } => CapturePhase::Paused { elapsed_seconds },
            CapturePhase::Paused { elapsed_seconds } => CapturePhase::Recording { elapsed_seconds },
            phase => phase,
        };
    }

    fn stop(&mut self) {
        if matches!(
            self.phase,
            CapturePhase::Recording { .. } | CapturePhase::Paused { .. }
        ) {
            self.phase = CapturePhase::Processing;
        }
    }

    fn cancel(&mut self) {
        self.phase = CapturePhase::Selection;
    }

    fn selected_device(&self, kind: CaptureDeviceKind) -> Option<SharedString> {
        match kind {
            CaptureDeviceKind::Webcam => self.webcam_device.clone(),
            CaptureDeviceKind::Microphone => self.microphone_device.clone(),
            CaptureDeviceKind::SystemAudio => self.system_audio_device.clone(),
        }
    }

    fn select_device(&mut self, kind: CaptureDeviceKind, device: Option<SharedString>) {
        let enabled = device.is_some();
        match kind {
            CaptureDeviceKind::Webcam => {
                self.webcam_enabled = enabled;
                self.webcam_device = device;
            }
            CaptureDeviceKind::Microphone => {
                self.microphone_enabled = enabled;
                self.microphone_device = device;
            }
            CaptureDeviceKind::SystemAudio => {
                self.system_audio_enabled = enabled;
                self.system_audio_device = device;
            }
        }
    }
}

pub struct CaptureToolbarApp {
    state: CaptureToolbarState,
    active_device_menu: Option<(CaptureDeviceKind, Entity<PopupMenu>)>,
    window_region_signature: Option<(u32, u32, Option<CaptureDeviceKind>)>,
    _window_activation_subscription: Subscription,
    menu_dismiss_subscription: Option<Subscription>,
}

impl CaptureToolbarApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let window_activation_subscription =
            cx.observe_window_activation(window, |toolbar, window, cx| {
                if !window.is_window_active() {
                    toolbar.close_device_menu(cx);
                }
            });

        Self {
            state: CaptureToolbarState::default(),
            active_device_menu: None,
            window_region_signature: None,
            _window_activation_subscription: window_activation_subscription,
            menu_dismiss_subscription: None,
        }
    }

    fn close_device_menu(&mut self, cx: &mut Context<Self>) {
        if self.active_device_menu.take().is_some() {
            self.menu_dismiss_subscription = None;
            cx.notify();
        }
    }

    fn select_kind(&mut self, kind: CaptureKind, cx: &mut Context<Self>) {
        self.state.select_kind(kind);
        cx.notify();
    }

    fn select_source(&mut self, source: CaptureSource, cx: &mut Context<Self>) {
        self.state.select_source(source);
        cx.notify();
    }

    fn clear_source(&mut self, cx: &mut Context<Self>) {
        if !self.state.is_busy() {
            self.state.source = None;
            cx.notify();
        }
    }

    fn start_capture(&mut self, cx: &mut Context<Self>) {
        if self.state.start() {
            // The native capture backend will own this transition once it is connected.
            self.state.finish_countdown();
            cx.notify();
        }
    }

    fn toggle_recording(
        &mut self,
        _: &ToggleCaptureRecording,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.state.phase, CapturePhase::Selection) {
            self.start_capture(cx);
        } else {
            self.state.toggle_pause();
            cx.notify();
        }
    }

    fn cancel_action(&mut self, _: &CancelCapture, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_device_menu.is_some() {
            self.close_device_menu(cx);
        } else {
            window.remove_window();
        }
    }

    fn choose_device(
        &mut self,
        kind: CaptureDeviceKind,
        device: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        self.state
            .select_device(kind, device.map(SharedString::from));
        self.active_device_menu = None;
        self.menu_dismiss_subscription = None;
        cx.notify();
    }

    fn mode_button(&self, kind: CaptureKind, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        let selected = self.state.kind == kind;
        let id = match kind {
            CaptureKind::Video => "capture-mode-video",
            CaptureKind::Gif => "capture-mode-gif",
            CaptureKind::Photo => "capture-mode-photo",
        };
        h_flex()
            .id(id)
            .h(px(28.))
            .flex_1()
            .justify_center()
            .gap(px(5.))
            .rounded(px(7.))
            .text_size(px(11.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if selected {
                colors.text.alpha(0.95)
            } else {
                colors.text.alpha(0.5)
            })
            .when(selected, |button| button.bg(colors.text.alpha(0.10)))
            .when(!selected && !self.state.is_busy(), |button| {
                button.cursor_pointer().hover(move |style| {
                    style
                        .bg(colors.text.alpha(0.04))
                        .text_color(colors.text.alpha(0.75))
                })
            })
            .child(MoonIcon::new(kind.icon()).size(px(14.)))
            .child(kind.label())
            .on_click(cx.listener(move |this, _, _, cx| this.select_kind(kind, cx)))
    }

    fn source_button(&self, source: CaptureSource, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        let id = match source {
            CaptureSource::Display => "capture-source-display",
            CaptureSource::Window => "capture-source-window",
            CaptureSource::Area => "capture-source-area",
        };
        v_flex()
            .id(id)
            .w(px(64.))
            .h(px(48.))
            .items_center()
            .justify_center()
            .gap(px(3.))
            .rounded(px(8.))
            .text_color(colors.text.alpha(0.52))
            .when(!self.state.is_busy(), |button| {
                button.cursor_pointer().hover(move |style| {
                    style
                        .bg(colors.text.alpha(0.04))
                        .text_color(colors.text.alpha(0.8))
                })
            })
            .child(MoonIcon::new(source.icon()).size(px(17.)))
            .child(
                div()
                    .text_size(px(9.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(source.label()),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.select_source(source, cx)))
    }

    fn divider(&self) -> impl IntoElement {
        div()
            .w(px(1.))
            .h(px(28.))
            .mx(px(10.))
            .bg(palette().text.alpha(0.08))
    }

    fn window_control(
        &self,
        id: &'static str,
        icon: MoonIconName,
        area: WindowControlArea,
        close: bool,
    ) -> impl IntoElement {
        let colors = palette();
        div()
            .id(id)
            .window_control_area(area)
            .size(px(24.))
            .rounded(px(8.))
            .flex()
            .items_center()
            .justify_center()
            .text_color(colors.text_faint)
            .hover(move |style| {
                if close {
                    style.bg(colors.danger.alpha(0.72)).text_color(colors.text)
                } else {
                    style.bg(colors.surface_hover).text_color(colors.text)
                }
            })
            .child(MoonIcon::new(icon).size(px(12.)))
    }

    fn render_header(&self) -> impl IntoElement {
        let colors = palette();
        h_flex()
            .h(px(28.))
            .w_full()
            .flex_none()
            .px(px(12.))
            .child(div().w(px(56.)))
            .child(
                h_flex()
                    .flex_1()
                    .h_full()
                    .justify_center()
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text.alpha(0.36))
                            .child("MoonSnap"),
                    ),
            )
            .child(
                h_flex()
                    .w(px(56.))
                    .justify_end()
                    .gap(px(4.))
                    .child(self.window_control(
                        "capture-window-minimize",
                        MoonIconName::Minimize,
                        WindowControlArea::Min,
                        false,
                    ))
                    .child(self.window_control(
                        "capture-window-close",
                        MoonIconName::Close,
                        WindowControlArea::Close,
                        true,
                    )),
            )
    }

    fn render_mode_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        v_flex()
            .w_full()
            .px(px(12.))
            .pt(px(4.))
            .pb(px(6.))
            .child(
                h_flex()
                    .w_full()
                    .p(px(2.))
                    .gap(px(2.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(colors.text.alpha(0.06))
                    .bg(gpui::black().alpha(0.25))
                    .children([
                        self.mode_button(CaptureKind::Video, cx).into_any_element(),
                        self.mode_button(CaptureKind::Gif, cx).into_any_element(),
                        self.mode_button(CaptureKind::Photo, cx).into_any_element(),
                    ]),
            )
            .child(
                h_flex()
                    .h(px(1.))
                    .mx(px(10.))
                    .justify_center()
                    .bg(colors.text.alpha(0.08))
                    .child(
                        v_flex()
                            .w(px(26.))
                            .h(px(14.))
                            .items_center()
                            .justify_center()
                            .gap(px(2.))
                            .rounded_full()
                            .border_1()
                            .border_color(colors.text.alpha(0.08))
                            .bg(linear_gradient(
                                180.,
                                linear_color_stop(colors.surface.alpha(0.96), 0.),
                                linear_color_stop(colors.canvas.alpha(0.98), 1.),
                            ))
                            .children((0..2).map(|_| {
                                h_flex().gap(px(3.)).children((0..3).map(|_| {
                                    div()
                                        .size(px(1.1))
                                        .rounded_full()
                                        .bg(colors.text.alpha(0.24))
                                }))
                            })),
                    ),
            )
    }

    fn render_source_selector(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        h_flex()
            .gap(px(4.))
            .children([
                self.source_button(CaptureSource::Display, cx)
                    .into_any_element(),
                self.source_button(CaptureSource::Window, cx)
                    .into_any_element(),
                self.source_button(CaptureSource::Area, cx)
                    .into_any_element(),
            ])
            .with_animation(
                "capture-target-picker",
                Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                |target, delta| target.opacity(delta).mt(px((1. - delta) * 4.)),
            )
            .into_any_element()
    }

    fn render_selected_source(
        &self,
        source: CaptureSource,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = palette();
        let animation_id = match source {
            CaptureSource::Display => "capture-target-display",
            CaptureSource::Window => "capture-target-window",
            CaptureSource::Area => "capture-target-area",
        };
        h_flex()
            .h(px(48.))
            .gap(px(6.))
            .child(
                div()
                    .id("capture-source-back")
                    .size(px(32.))
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(colors.text.alpha(0.5))
                    .hover(move |style| {
                        style
                            .bg(colors.text.alpha(0.05))
                            .text_color(colors.text.alpha(0.82))
                    })
                    .child(MoonIcon::new(MoonIconName::Back).size(px(14.)))
                    .on_click(cx.listener(|this, _, _, cx| this.clear_source(cx))),
            )
            .child(
                h_flex()
                    .h(px(36.))
                    .min_w(px(146.))
                    .px(px(10.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(colors.text.alpha(0.08))
                    .bg(colors.text.alpha(0.035))
                    .text_color(colors.text.alpha(0.56))
                    .child(MoonIcon::new(source.icon()).size(px(15.)))
                    .child(
                        v_flex()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(9.))
                                    .text_color(colors.text.alpha(0.34))
                                    .child(if source == CaptureSource::Area {
                                        "CAPTURE AREA"
                                    } else {
                                        "CAPTURE SOURCE"
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.text.alpha(0.8))
                                    .child(if source == CaptureSource::Area {
                                        format!("{} × {}", self.state.width, self.state.height)
                                    } else {
                                        source.label().to_string()
                                    }),
                            ),
                    ),
            )
            .with_animation(
                animation_id,
                Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                |target, delta| target.opacity(delta).mt(px((1. - delta) * 4.)),
            )
            .into_any_element()
    }

    fn device_control(
        &self,
        id: &'static str,
        kind: CaptureDeviceKind,
        selected: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = palette();
        v_flex()
            .w(px(34.))
            .items_center()
            .gap(px(4.))
            .opacity(if enabled { 1. } else { 0.35 })
            .child(
                div()
                    .id(id)
                    .size(px(32.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if selected {
                        colors.text.alpha(0.18)
                    } else {
                        colors.text.alpha(0.08)
                    })
                    .bg(if selected {
                        colors.text.alpha(0.12)
                    } else {
                        colors.text.alpha(0.04)
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(if selected {
                        colors.text.alpha(0.9)
                    } else {
                        colors.text.alpha(0.5)
                    })
                    .when(enabled, |button| {
                        button.cursor_pointer().hover(move |style| {
                            style
                                .bg(colors.text.alpha(0.09))
                                .text_color(colors.text.alpha(0.84))
                        })
                    })
                    .child(MoonIcon::new(kind.icon()).size(px(15.)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.state.kind == CaptureKind::Video && !this.state.is_busy() {
                            this.open_device_menu(kind, window, cx);
                        }
                    })),
            )
            .child(
                div().w(px(25.)).h(px(2.)).rounded_full().bg(colors
                    .text
                    .alpha(if selected && enabled { 0.28 } else { 0.07 })),
            )
    }

    fn open_device_menu(
        &mut self,
        kind: CaptureDeviceKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_device_menu = None;
        self.menu_dismiss_subscription = None;

        let selected = self.state.selected_device(kind);
        let toolbar = cx.entity().downgrade();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            kind.choices().iter().fold(
                menu.min_w(px(DEVICE_MENU_WIDTH))
                    .max_w(px(DEVICE_MENU_WIDTH))
                    .max_h(px(DEVICE_MENU_HEIGHT))
                    .label(kind.title()),
                |menu, (label, device)| {
                    let device = *device;
                    let checked = selected.as_ref().map(|value| value.as_ref()) == device;
                    let toolbar = toolbar.clone();
                    menu.item(PopupMenuItem::new(*label).checked(checked).on_click(
                        move |_, _, cx| {
                            let _ = toolbar.update(cx, |toolbar, cx| {
                                toolbar.choose_device(kind, device, cx);
                            });
                        },
                    ))
                },
            )
        });
        menu.focus_handle(cx).focus(window, cx);
        self.menu_dismiss_subscription = Some(cx.subscribe_in(
            &menu,
            window,
            |toolbar, _, _: &DismissEvent, _, cx| toolbar.close_device_menu(cx),
        ));
        self.active_device_menu = Some((kind, menu));
        cx.notify();
    }

    fn device_menu_left(&self, kind: CaptureDeviceKind) -> f32 {
        let target_width = if self.state.source.is_some() {
            184.
        } else {
            200.
        };
        let device_index = match kind {
            CaptureDeviceKind::Webcam => 0.,
            CaptureDeviceKind::Microphone => 1.,
            CaptureDeviceKind::SystemAudio => 2.,
        };
        let anchor_x = 12. + target_width + 21. + device_index * 34. + 17.;
        (anchor_x - DEVICE_MENU_WIDTH / 2.)
            .clamp(8., CAPTURE_TOOLBAR_WIDTH - DEVICE_MENU_WIDTH - 8.)
    }

    fn render_capture_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        let enabled = self.state.source.is_some() && !self.state.is_busy();
        let background = if enabled {
            linear_gradient(
                180.,
                linear_color_stop(rgb(0xdc2626), 0.),
                linear_color_stop(rgb(0x991b1b), 1.),
            )
        } else {
            linear_gradient(
                180.,
                linear_color_stop(rgb(0x6b7280), 0.),
                linear_color_stop(rgb(0x4b5563), 1.),
            )
        };
        div()
            .id("capture-start")
            .ml(px(8.))
            .size(px(40.))
            .rounded_full()
            .bg(background)
            .opacity(if enabled { 1. } else { 0.35 })
            .flex()
            .items_center()
            .justify_center()
            .text_color(colors.text.alpha(0.94))
            .when(enabled, |button| {
                button.cursor_pointer().hover(|style| style.opacity(0.92))
            })
            .child(
                div()
                    .size(px(14.))
                    .rounded_full()
                    .bg(colors.text.alpha(0.94)),
            )
            .on_click(cx.listener(|this, _, _, cx| this.start_capture(cx)))
    }

    fn render_selection(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        v_flex()
            .w_full()
            .child(self.render_mode_row(cx))
            .child(
                h_flex()
                    .h(px(66.))
                    .px(px(12.))
                    .pt(px(10.))
                    .pb(px(6.))
                    .child(match self.state.source {
                        Some(source) => self.render_selected_source(source, cx),
                        None => self.render_source_selector(cx),
                    })
                    .child(self.divider())
                    .child(self.device_control(
                        "capture-webcam",
                        CaptureDeviceKind::Webcam,
                        self.state.webcam_enabled,
                        self.state.kind == CaptureKind::Video,
                        cx,
                    ))
                    .child(self.device_control(
                        "capture-microphone",
                        CaptureDeviceKind::Microphone,
                        self.state.microphone_enabled,
                        self.state.kind == CaptureKind::Video,
                        cx,
                    ))
                    .child(self.device_control(
                        "capture-system-audio",
                        CaptureDeviceKind::SystemAudio,
                        self.state.system_audio_enabled,
                        self.state.kind == CaptureKind::Video,
                        cx,
                    ))
                    .child(self.divider())
                    .child(
                        div()
                            .id("capture-settings")
                            .size(px(32.))
                            .rounded(px(10.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(colors.text.alpha(0.5))
                            .when(self.state.settings_expanded, |button| {
                                button
                                    .bg(colors.text.alpha(0.08))
                                    .text_color(colors.text.alpha(0.85))
                            })
                            .hover(move |style| {
                                style
                                    .bg(colors.text.alpha(0.06))
                                    .text_color(colors.text.alpha(0.8))
                            })
                            .child(MoonIcon::new(MoonIconName::Settings).size(px(15.)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.settings_expanded = !this.state.settings_expanded;
                                cx.notify();
                            })),
                    )
                    .child(self.render_capture_button(cx)),
            )
            .when(self.state.settings_expanded, |toolbar| {
                toolbar.child(
                    h_flex()
                        .h(px(40.))
                        .px(px(14.))
                        .gap(px(18.))
                        .border_t_1()
                        .border_color(colors.text.alpha(0.07))
                        .bg(colors.canvas.alpha(0.72))
                        .children([
                            self.setting_value("Format", self.state.kind.label()),
                            self.setting_value(
                                "FPS",
                                if self.state.kind == CaptureKind::Photo {
                                    "—"
                                } else {
                                    "60"
                                },
                            ),
                            self.setting_value("Quality", "High"),
                            self.setting_value("Cursor", "On"),
                            self.setting_value("Countdown", "3 sec"),
                        ])
                        .with_animation(
                            "capture-settings-panel",
                            Animation::new(Duration::from_millis(140))
                                .with_easing(ease_out_quint()),
                            |panel, delta| panel.opacity(delta).mt(px((1. - delta) * 3.)),
                        ),
                )
            })
    }

    fn setting_value(&self, label: &'static str, value: &'static str) -> gpui::AnyElement {
        let colors = palette();
        h_flex()
            .gap(px(6.))
            .child(div().text_xs().text_color(colors.text_faint).child(label))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.text_muted)
                    .child(value),
            )
            .into_any_element()
    }

    fn format_time(seconds: u64) -> String {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    }

    fn render_recording(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        let (status, elapsed, paused) = match &self.state.phase {
            CapturePhase::Starting { countdown } => (format!("Starting in {countdown}"), 0, false),
            CapturePhase::Recording { elapsed_seconds } => {
                ("Recording".to_string(), *elapsed_seconds, false)
            }
            CapturePhase::Paused { elapsed_seconds } => {
                ("Paused".to_string(), *elapsed_seconds, true)
            }
            CapturePhase::Processing => ("Saving capture…".to_string(), 0, false),
            CapturePhase::Error { message } => (message.to_string(), 0, false),
            CapturePhase::Selection => ("Ready".to_string(), 0, false),
        };

        h_flex()
            .h(px(76.))
            .px(px(16.))
            .gap(px(12.))
            .child(div().size(px(10.)).rounded_full().bg(if paused {
                gpui::rgb(0xf59e0b).into()
            } else {
                colors.danger
            }))
            .child(
                v_flex()
                    .w(px(108.))
                    .gap(px(2.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(Self::format_time(elapsed)),
                    )
                    .child(div().text_xs().text_color(colors.text_faint).child(status)),
            )
            .child(
                div()
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(colors.border_light)
                    .bg(colors.surface)
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text_muted)
                    .child(self.state.kind.label().to_uppercase()),
            )
            .child(self.divider())
            .child(
                MoonButton::icon_only(
                    "recording-pause",
                    if paused {
                        MoonIconName::Record
                    } else {
                        MoonIconName::Pause
                    },
                    if paused {
                        "Resume recording"
                    } else {
                        "Pause recording"
                    },
                )
                .variant(ButtonVariant::Quiet)
                .disabled(!matches!(
                    self.state.phase,
                    CapturePhase::Recording { .. } | CapturePhase::Paused { .. }
                ))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.toggle_pause();
                    cx.notify();
                })),
            )
            .child(
                MoonButton::icon_only("recording-stop", MoonIconName::Stop, "Stop and save")
                    .variant(ButtonVariant::Quiet)
                    .disabled(!matches!(
                        self.state.phase,
                        CapturePhase::Recording { .. } | CapturePhase::Paused { .. }
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.stop();
                        cx.notify();
                    })),
            )
            .child(
                MoonButton::icon_only("recording-cancel", MoonIconName::Close, "Cancel capture")
                    .variant(ButtonVariant::Destructive)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.cancel();
                        cx.notify();
                    })),
            )
    }
}

impl Render for CaptureToolbarApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        let shell_height = if self.state.settings_expanded
            && matches!(self.state.phase, CapturePhase::Selection)
        {
            183.
        } else if matches!(self.state.phase, CapturePhase::Selection) {
            143.
        } else {
            108.
        };
        let active_menu = self
            .active_device_menu
            .as_ref()
            .map(|(kind, menu)| (*kind, menu.clone()));
        let menu_geometry = active_menu.as_ref().map(|(kind, _)| {
            (
                self.device_menu_left(*kind),
                shell_height + DEVICE_MENU_GAP,
                DEVICE_MENU_WIDTH,
                DEVICE_MENU_HEIGHT,
            )
        });
        let window_height = if active_menu.is_some() {
            shell_height + DEVICE_MENU_GAP + DEVICE_MENU_HEIGHT + DEVICE_MENU_PAINT_BLEED
        } else {
            shell_height + CAPTURE_TOOLBAR_PAINT_BLEED
        };
        let window_width = CAPTURE_TOOLBAR_WIDTH + DEVICE_MENU_PAINT_BLEED;
        let window_size = size(px(window_width), px(window_height));
        window.resize(window_size);
        let region_signature = (
            (window_width * window.scale_factor()).round() as u32,
            (window_height * window.scale_factor()).round() as u32,
            active_menu.as_ref().map(|(kind, _)| *kind),
        );
        if self.window_region_signature != Some(region_signature) {
            apply_capture_window_region(window, shell_height, menu_geometry);
            self.window_region_signature = Some(region_signature);
        }
        let background = linear_gradient(
            180.,
            linear_color_stop(colors.titlebar_top.alpha(0.97), 0.),
            linear_color_stop(colors.canvas.alpha(0.99), 1.),
        );

        div()
            .id("capture-toolbar-root")
            .key_context("CaptureToolbar")
            .size_full()
            .relative()
            .font_family("Segoe UI Variable")
            .text_color(colors.text)
            .on_action(cx.listener(Self::cancel_action))
            .on_action(cx.listener(Self::toggle_recording))
            .child(
                v_flex()
                    .id("capture-toolbar-shell")
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(CAPTURE_TOOLBAR_WIDTH))
                    .h(px(shell_height))
                    .overflow_hidden()
                    .rounded(px(15.))
                    .bg(background)
                    .pt(px(4.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.close_device_menu(cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, _, cx| this.close_device_menu(cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(|this, _, _, cx| this.close_device_menu(cx)),
                    )
                    .child(self.render_header())
                    .child(if matches!(self.state.phase, CapturePhase::Selection) {
                        self.render_selection(cx).into_any_element()
                    } else {
                        self.render_recording(cx).into_any_element()
                    })
                    .with_animation(
                        "capture-toolbar-enter",
                        Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                        |toolbar, delta| toolbar.opacity(delta).mt(px((1. - delta) * 6.)),
                    ),
            )
            .when_some(active_menu, |root, (kind, menu)| {
                root.child(
                    div()
                        .id("capture-device-menu-layer")
                        .absolute()
                        .left(px(self.device_menu_left(kind)))
                        .top(px(shell_height + DEVICE_MENU_GAP))
                        .w(px(DEVICE_MENU_WIDTH))
                        .h(px(DEVICE_MENU_HEIGHT))
                        .child(menu),
                )
            })
    }
}

#[cfg(target_os = "windows")]
fn apply_capture_window_region(
    window: &Window,
    shell_height: f32,
    menu_geometry: Option<(f32, f32, f32, f32)>,
) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::HWND,
        Graphics::Gdi::{
            CombineRgn, CreateRoundRectRgn, DeleteObject, HGDIOBJ, RGN_OR, SetWindowRgn,
        },
    };

    let Ok(window_handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(handle) = window_handle.as_raw() else {
        return;
    };

    let scale = window.scale_factor();
    let width = (CAPTURE_TOOLBAR_WIDTH * scale).round() as i32;
    let height = (shell_height * scale).round() as i32;
    let diameter = (30. * scale).round() as i32;
    let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);

    unsafe {
        let toolbar_bleed = (CAPTURE_TOOLBAR_PAINT_BLEED * scale).ceil() as i32;
        let region = CreateRoundRectRgn(
            0,
            0,
            width + toolbar_bleed + 1,
            height + toolbar_bleed + 1,
            diameter + toolbar_bleed,
            diameter + toolbar_bleed,
        );
        if region.0.is_null() {
            return;
        }
        if let Some((x, y, menu_width, menu_height)) = menu_geometry {
            let menu_bleed = (DEVICE_MENU_PAINT_BLEED * scale).ceil() as i32;
            let left = (x * scale).round() as i32 - menu_bleed;
            let top = (y * scale).round() as i32 - menu_bleed;
            let right = ((x + menu_width) * scale).round() as i32 + menu_bleed;
            let bottom = ((y + menu_height) * scale).round() as i32 + menu_bleed;
            let menu_diameter = (24. * scale).round() as i32 + menu_bleed * 2;
            let menu_region = CreateRoundRectRgn(
                left,
                top,
                right + 1,
                bottom + 1,
                menu_diameter,
                menu_diameter,
            );
            if !menu_region.0.is_null() {
                let _ = CombineRgn(Some(region), Some(region), Some(menu_region), RGN_OR);
                let _ = DeleteObject(HGDIOBJ(menu_region.0));
            }
        }
        if SetWindowRgn(hwnd, Some(region), true) == 0 {
            let _ = DeleteObject(HGDIOBJ(region.0));
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn apply_capture_window_region(_: &Window, _: f32, _: Option<(f32, f32, f32, f32)>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_requires_a_source_and_transitions_through_recording_states() {
        let mut state = CaptureToolbarState::default();
        assert!(!state.start());

        state.select_source(CaptureSource::Area);
        assert!(state.start());
        assert_eq!(state.phase, CapturePhase::Starting { countdown: 3 });

        state.finish_countdown();
        assert_eq!(state.phase, CapturePhase::Recording { elapsed_seconds: 0 });
        state.toggle_pause();
        assert_eq!(state.phase, CapturePhase::Paused { elapsed_seconds: 0 });
        state.toggle_pause();
        assert_eq!(state.phase, CapturePhase::Recording { elapsed_seconds: 0 });
        state.stop();
        assert_eq!(state.phase, CapturePhase::Processing);
    }

    #[test]
    fn busy_capture_rejects_mode_and_source_changes() {
        let mut state = CaptureToolbarState::default();
        state.select_source(CaptureSource::Display);
        state.start();
        state.finish_countdown();

        state.select_kind(CaptureKind::Photo);
        state.select_source(CaptureSource::Window);

        assert_eq!(state.kind, CaptureKind::Video);
        assert_eq!(state.source, Some(CaptureSource::Display));
    }

    #[test]
    fn time_format_matches_capture_toolbar_contract() {
        assert_eq!(CaptureToolbarApp::format_time(0), "00:00");
        assert_eq!(CaptureToolbarApp::format_time(65), "01:05");
    }

    #[test]
    fn device_selection_updates_enabled_state_and_selected_name_together() {
        let mut state = CaptureToolbarState::default();

        state.select_device(CaptureDeviceKind::Webcam, Some("Integrated camera".into()));
        assert!(state.webcam_enabled);
        assert_eq!(
            state.selected_device(CaptureDeviceKind::Webcam).as_deref(),
            Some("Integrated camera")
        );

        state.select_device(CaptureDeviceKind::Microphone, None);
        assert!(!state.microphone_enabled);
        assert_eq!(state.selected_device(CaptureDeviceKind::Microphone), None);
    }
}
