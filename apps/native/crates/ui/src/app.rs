use gpui::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window,
    WindowControlArea, actions, div, img, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px,
};
use gpui_base::{Button, h_flex, v_flex};

use crate::{ButtonVariant, MoonButton, MoonIcon, MoonIconName, palette};

actions!(
    moonsnap,
    [
        ShowLibrary,
        ShowImageEditor,
        ShowVideoEditor,
        ShowComponents,
        OpenCaptureToolbar,
        ToggleCompact
    ]
);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InitialView {
    #[default]
    Library,
    Components,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WorkspaceView {
    #[default]
    Library,
    ImageEditor,
    VideoEditor,
    Components,
}

impl WorkspaceView {
    fn title(self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::ImageEditor => "Image Editor",
            Self::VideoEditor => "Video Editor",
            Self::Components => "Component Gallery",
        }
    }

    fn is_editor(self) -> bool {
        matches!(self, Self::ImageEditor | Self::VideoEditor)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct AppState {
    active: WorkspaceView,
    compact: bool,
    selected_capture: Option<usize>,
    status: SharedString,
}

impl AppState {
    fn new(initial: InitialView) -> Self {
        let active = match initial {
            InitialView::Library => WorkspaceView::Library,
            InitialView::Components => WorkspaceView::Components,
        };
        Self {
            active,
            compact: false,
            selected_capture: None,
            status: "Native shell ready".into(),
        }
    }

    fn navigate(&mut self, destination: WorkspaceView) -> bool {
        if self.active == destination {
            return false;
        }
        self.active = destination;
        self.status = format!("Opened {}", destination.title()).into();
        true
    }

    fn toggle_compact(&mut self) {
        self.compact = !self.compact;
        self.status = if self.compact {
            "Compact density enabled".into()
        } else {
            "Comfortable density enabled".into()
        };
    }

    fn select_capture(&mut self, index: usize) {
        self.selected_capture = Some(index);
        self.status = format!("Selected capture {}", index + 1).into();
    }

    fn clear_selection(&mut self) {
        self.selected_capture = None;
        self.status = "Selection cleared".into();
    }
}

pub struct MoonSnapApp {
    state: AppState,
}

impl MoonSnapApp {
    pub fn new(initial: InitialView) -> Self {
        Self {
            state: AppState::new(initial),
        }
    }

    fn navigate(&mut self, destination: WorkspaceView, cx: &mut Context<Self>) {
        if self.state.navigate(destination) {
            cx.notify();
        }
    }

    fn show_library(&mut self, _: &ShowLibrary, _: &mut Window, cx: &mut Context<Self>) {
        self.navigate(WorkspaceView::Library, cx);
    }

    fn show_image_editor(&mut self, _: &ShowImageEditor, _: &mut Window, cx: &mut Context<Self>) {
        self.navigate(WorkspaceView::ImageEditor, cx);
    }

    fn show_video_editor(&mut self, _: &ShowVideoEditor, _: &mut Window, cx: &mut Context<Self>) {
        self.navigate(WorkspaceView::VideoEditor, cx);
    }

    fn show_components(&mut self, _: &ShowComponents, _: &mut Window, cx: &mut Context<Self>) {
        self.navigate(WorkspaceView::Components, cx);
    }

    fn toggle_compact(&mut self, _: &ToggleCompact, _: &mut Window, cx: &mut Context<Self>) {
        self.state.toggle_compact();
        cx.notify();
    }

    fn set_status(&mut self, status: &'static str, cx: &mut Context<Self>) {
        self.state.status = status.into();
        cx.notify();
    }

    fn render_workspace_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        h_flex()
            .h(px(30.))
            .p(px(3.))
            .gap(px(2.))
            .rounded(px(9.))
            .border_1()
            .border_color(gpui::black().alpha(0.26))
            .bg(gpui::black().alpha(0.18))
            .child(
                MoonButton::new("workspace-library", "Library")
                    .icon(MoonIconName::Library)
                    .variant(ButtonVariant::Quiet)
                    .compact()
                    .selected(self.state.active == WorkspaceView::Library)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.navigate(WorkspaceView::Library, cx);
                    })),
            )
            .child(
                MoonButton::new("workspace-editor", "Editor")
                    .icon(MoonIconName::Editor)
                    .variant(ButtonVariant::Quiet)
                    .compact()
                    .selected(self.state.active.is_editor())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.navigate(WorkspaceView::ImageEditor, cx);
                    })),
            )
            .border_color(colors.border)
    }

    fn render_window_control(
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
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(9.))
            .border_1()
            .border_color(colors.border)
            .bg(gpui::white().alpha(0.045))
            .text_color(colors.text_muted)
            .hover(move |style| {
                if close {
                    style
                        .bg(colors.danger)
                        .border_color(colors.danger)
                        .text_color(colors.text)
                } else {
                    style
                        .bg(gpui::white().alpha(0.085))
                        .border_color(colors.border_light)
                        .text_color(colors.text)
                }
            })
            .child(MoonIcon::new(icon).size(px(13.)))
    }

    fn render_titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        let titlebar_background = linear_gradient(
            180.,
            linear_color_stop(colors.titlebar_top, 0.),
            linear_color_stop(colors.titlebar_bottom, 1.),
        );

        h_flex()
            .id("moonsnap-titlebar")
            .relative()
            .h(px(46.))
            .w_full()
            .flex_none()
            .px(px(12.))
            .border_b_1()
            .border_color(gpui::white().alpha(0.06))
            .bg(titlebar_background)
            .child(
                h_flex()
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .child(self.render_workspace_tabs(cx)),
            )
            .child(
                h_flex()
                    .h_full()
                    .flex_1()
                    .justify_center()
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb_alpha(0xc8ccd3, 0.46))
                            .child(
                                "M\u{2009}O\u{2009}O\u{2009}N\u{2009}S\u{2009}N\u{2009}A\u{2009}P",
                            ),
                    ),
            )
            .child(
                h_flex()
                    .h_full()
                    .flex_1()
                    .justify_end()
                    .gap(px(6.))
                    .child(
                        MoonButton::icon_only(
                            "title-capture",
                            MoonIconName::Capture,
                            "New capture",
                        )
                        .variant(ButtonVariant::Quiet)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_status("New capture requested", cx);
                            cx.dispatch_action(&OpenCaptureToolbar);
                        })),
                    )
                    .child(
                        MoonButton::icon_only(
                            "title-settings",
                            MoonIconName::Settings,
                            "Open settings",
                        )
                        .variant(ButtonVariant::Quiet)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_status("Settings requested", cx);
                        })),
                    )
                    .child(
                        MoonButton::icon_only("title-theme", MoonIconName::Theme, "Switch theme")
                            .variant(ButtonVariant::Quiet)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_status("Theme control requested", cx);
                            })),
                    )
                    .child(self.render_window_control(
                        "window-minimize",
                        MoonIconName::Minimize,
                        WindowControlArea::Min,
                        false,
                    ))
                    .child(self.render_window_control(
                        "window-maximize",
                        MoonIconName::Maximize,
                        WindowControlArea::Max,
                        false,
                    ))
                    .child(self.render_window_control(
                        "window-close",
                        MoonIconName::Close,
                        WindowControlArea::Close,
                        true,
                    )),
            )
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left(px(24.))
                    .right(px(24.))
                    .h(px(1.))
                    .bg(colors.accent.alpha(0.14)),
            )
    }

    fn rail_item(
        &self,
        id: &'static str,
        icon: MoonIconName,
        label: &'static str,
        count: &'static str,
        active: bool,
    ) -> impl IntoElement {
        let colors = palette();
        h_flex()
            .id(id)
            .w_full()
            .h(px(34.))
            .px(px(10.))
            .gap(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(if active {
                gpui::white().alpha(0.06)
            } else {
                gpui::transparent_black()
            })
            .bg(if active {
                colors.surface_selected
            } else {
                gpui::transparent_black()
            })
            .text_color(if active {
                colors.text
            } else {
                colors.text_muted
            })
            .hover(|style| style.bg(gpui::white().alpha(0.05)).text_color(colors.text))
            .child(MoonIcon::new(icon).size(px(14.)))
            .child(div().flex_1().text_sm().child(label))
            .child(div().text_xs().text_color(colors.text_faint).child(count))
    }

    fn render_folder_rail(&self) -> impl IntoElement {
        let colors = palette();
        v_flex()
            .w(px(196.))
            .h_full()
            .flex_none()
            .p(px(10.))
            .pt(px(14.))
            .gap(px(2.))
            .border_r_1()
            .border_color(gpui::white().alpha(0.05))
            .bg(colors.rail.alpha(0.82))
            .child(self.rail_item(
                "folder-all",
                MoonIconName::Library,
                "All Captures",
                "24",
                true,
            ))
            .child(self.rail_item(
                "folder-favorites",
                MoonIconName::Favorite,
                "Favorites",
                "6",
                false,
            ))
            .child(
                h_flex()
                    .h(px(40.))
                    .px(px(10.))
                    .pt(px(8.))
                    .justify_between()
                    .text_color(colors.text_faint)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("F O L D E R S"),
                    )
                    .child(MoonIcon::new(MoonIconName::Capture).size(px(13.))),
            )
            .child(self.rail_item("folder-work", MoonIconName::Folder, "Work", "9", false))
            .child(self.rail_item(
                "folder-inspiration",
                MoonIconName::Folder,
                "Inspiration",
                "5",
                false,
            ))
            .child(self.rail_item(
                "folder-archive",
                MoonIconName::Folder,
                "Archive",
                "4",
                false,
            ))
            .child(div().flex_1())
            .child(
                h_flex()
                    .h(px(34.))
                    .px(px(10.))
                    .gap(px(8.))
                    .text_color(colors.text_subtle)
                    .child(
                        MoonIcon::new(MoonIconName::StatusReady)
                            .size(px(13.))
                            .color(colors.secondary_accent),
                    )
                    .child(div().text_xs().child("Capture service ready")),
            )
    }

    fn render_capture_card(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        let selected = self.state.selected_capture == Some(index);
        let media = match index {
            1 | 4 => Some("VIDEO"),
            6 => Some("GIF"),
            _ => None,
        };
        let favorite = matches!(index, 2 | 5);
        let group_name: SharedString = format!("capture-card-{index}").into();
        let lower_fade = linear_gradient(
            180.,
            linear_color_stop(gpui::transparent_black(), 0.),
            linear_color_stop(gpui::black().alpha(0.34), 1.),
        );

        Button::new(("capture-card", index))
            .accessibility_label(format!("Capture {}", index + 1))
            .selected(selected)
            .group(group_name.clone())
            .relative()
            .w_full()
            .aspect_square()
            .overflow_hidden()
            .rounded(px(18.))
            .border(if selected { px(2.) } else { px(1.) })
            .border_color(if selected {
                colors.accent
            } else {
                colors.border
            })
            .bg(colors.surface)
            .shadow_lg()
            .hover(|style| style.border_color(colors.border_light))
            .active(|style| style.opacity(0.94))
            .focus_visible(|style| style.border_color(colors.focus_ring).border_2())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.state.select_capture(index);
                cx.notify();
            }))
            .child(
                img(format!("wallpaper{}.jpg", index + 1))
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .border_1()
                    .border_color(gpui::white().alpha(0.045))
                    .rounded(px(17.)),
            )
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(86.))
                    .bg(lower_fade)
                    .opacity(0.)
                    .group_hover(group_name.clone(), |style| style.opacity(1.)),
            )
            .when(selected, |card| {
                card.child(
                    div()
                        .absolute()
                        .top(px(12.))
                        .left(px(12.))
                        .size(px(24.))
                        .rounded(px(8.))
                        .bg(colors.accent)
                        .text_color(colors.accent_text)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(MoonIcon::new(MoonIconName::Check).size(px(14.))),
                )
            })
            .when(favorite, |card| {
                card.child(
                    div()
                        .absolute()
                        .top(px(12.))
                        .right(px(12.))
                        .size(px(26.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(colors.border_light)
                        .bg(rgb_alpha(0x121215, 0.86))
                        .text_color(colors.accent_hover)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(MoonIcon::new(MoonIconName::FavoriteFilled).size(px(14.))),
                )
            })
            .when_some(media, |card, label| {
                card.child(
                    h_flex()
                        .absolute()
                        .bottom(px(12.))
                        .left(px(12.))
                        .h(px(22.))
                        .px(px(8.))
                        .rounded(px(7.))
                        .border_1()
                        .border_color(gpui::white().alpha(0.1))
                        .bg(gpui::black().alpha(0.7))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb_alpha(0xfafafa, 0.9))
                        .child(label),
                )
            })
            .child(
                h_flex()
                    .absolute()
                    .right(px(9.))
                    .bottom(px(9.))
                    .gap(px(4.))
                    .opacity(0.)
                    .group_hover(group_name, |style| style.opacity(1.))
                    .children(
                        [
                            MoonIconName::Info,
                            MoonIconName::ExternalLink,
                            MoonIconName::Ellipsis,
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(action_index, icon)| {
                            div()
                                .id(("capture-action", index * 10 + action_index))
                                .size(px(26.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(colors.border)
                                .bg(gpui::black().alpha(0.72))
                                .text_color(rgb_alpha(0xebebee, 0.88))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(MoonIcon::new(icon).size(px(13.)))
                        }),
                    ),
            )
    }

    fn render_library_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        h_flex()
            .h(px(66.))
            .w_full()
            .flex_none()
            .justify_center()
            .child(
                h_flex()
                    .h(px(48.))
                    .px(px(9.))
                    .gap(px(6.))
                    .rounded(px(16.))
                    .border_1()
                    .border_color(colors.border)
                    .bg(rgb_alpha(0x1f2024, 0.96))
                    .shadow_lg()
                    .child(
                        MoonButton::icon_only(
                            "filter-favorites",
                            MoonIconName::Favorite,
                            "Toggle favorites filter",
                        )
                        .variant(ButtonVariant::Quiet),
                    )
                    .when(self.state.selected_capture.is_some(), |toolbar| {
                        toolbar
                            .child(
                                div()
                                    .w(px(1.))
                                    .h(px(22.))
                                    .mx(px(2.))
                                    .bg(colors.border_light),
                            )
                            .child(
                                div()
                                    .px(px(5.))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.text_muted)
                                    .child("1 selected"),
                            )
                            .child(
                                MoonButton::icon_only(
                                    "delete-selection",
                                    MoonIconName::Delete,
                                    "Delete selected capture",
                                )
                                .variant(ButtonVariant::Quiet)
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.set_status("Delete selected requested", cx);
                                    },
                                )),
                            )
                            .child(
                                MoonButton::icon_only(
                                    "clear-selection",
                                    MoonIconName::Close,
                                    "Clear selection",
                                )
                                .variant(ButtonVariant::Quiet)
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.state.clear_selection();
                                        cx.notify();
                                    },
                                )),
                            )
                    })
                    .child(
                        MoonButton::icon_only("filter-tags", MoonIconName::Tag, "Filter by tag")
                            .variant(ButtonVariant::Quiet),
                    )
                    .child(
                        MoonButton::icon_only(
                            "filter-images",
                            MoonIconName::Image,
                            "Filter images",
                        )
                        .variant(ButtonVariant::Quiet),
                    )
                    .child(
                        MoonButton::icon_only("filter-video", MoonIconName::Video, "Filter video")
                            .variant(ButtonVariant::Quiet),
                    )
                    .child(
                        MoonButton::icon_only("filter-gif", MoonIconName::Gif, "Filter GIFs")
                            .variant(ButtonVariant::Quiet),
                    )
                    .child(
                        div()
                            .w(px(1.))
                            .h(px(22.))
                            .mx(px(2.))
                            .bg(colors.border_light),
                    )
                    .child(
                        h_flex()
                            .id("library-search")
                            .w(px(238.))
                            .h(px(32.))
                            .px(px(10.))
                            .gap(px(8.))
                            .rounded(px(9.))
                            .border_1()
                            .border_color(colors.border)
                            .bg(gpui::black().alpha(0.2))
                            .text_color(colors.text_faint)
                            .child(MoonIcon::new(MoonIconName::Search).size(px(14.)))
                            .child(div().text_xs().child("Search captures")),
                    )
                    .child(
                        MoonButton::icon_only(
                            "open-library-folder",
                            MoonIconName::FolderOpen,
                            "Open library folder",
                        )
                        .variant(ButtonVariant::Quiet),
                    ),
            )
    }

    fn render_library(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        let viewport_width = window.viewport_size().width;
        let columns = if self.state.compact {
            if viewport_width < px(980.) { 3 } else { 4 }
        } else if viewport_width < px(980.) {
            2
        } else if viewport_width < px(1260.) {
            3
        } else {
            4
        };
        let cards = (0..8)
            .map(|index| self.render_capture_card(index, cx).into_any_element())
            .collect::<Vec<_>>();
        h_flex()
            .size_full()
            .bg(colors.canvas)
            .child(self.render_folder_rail())
            .child(
                v_flex()
                    .h_full()
                    .min_w_0()
                    .flex_1()
                    .bg(colors.app_background)
                    .child(
                        h_flex()
                            .h(px(58.))
                            .flex_none()
                            .px(px(24.))
                            .justify_between()
                            .child(
                                h_flex()
                                    .gap(px(9.))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors.text)
                                            .child("All Captures"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.text_faint)
                                            .child("24 items"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.text_faint)
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child("Newest first")
                                    .child(MoonIcon::new(MoonIconName::Sort).size(px(13.))),
                            ),
                    )
                    .child(
                        div()
                            .id("library-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px(px(24.))
                            .pb(px(10.))
                            .child(
                                div()
                                    .grid()
                                    .grid_cols(columns)
                                    .gap(px(if self.state.compact { 14. } else { 20. }))
                                    .children(cards),
                            ),
                    )
                    .child(self.render_library_toolbar(cx)),
            )
    }

    fn render_editor_placeholder(&self, video: bool) -> impl IntoElement {
        let colors = palette();
        let title = if video {
            "Product demo.mp4"
        } else {
            "Capture 08.png"
        };

        v_flex()
            .size_full()
            .bg(colors.canvas)
            .child(
                h_flex()
                    .h(px(42.))
                    .flex_none()
                    .px(px(14.))
                    .justify_between()
                    .border_b_1()
                    .border_color(colors.border)
                    .bg(colors.app_background)
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(
                                MoonIcon::new(MoonIconName::Back)
                                    .size(px(14.))
                                    .color(colors.text_faint),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.text_muted)
                                    .child(title),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(
                                MoonButton::icon_only("editor-undo", MoonIconName::Undo, "Undo")
                                    .variant(ButtonVariant::Quiet),
                            )
                            .child(
                                MoonButton::icon_only("editor-redo", MoonIconName::Redo, "Redo")
                                    .variant(ButtonVariant::Quiet),
                            )
                            .child(
                                MoonButton::new("editor-export", "Export")
                                    .icon(MoonIconName::Export)
                                    .variant(ButtonVariant::Primary)
                                    .compact(),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .w(px(52.))
                            .h_full()
                            .flex_none()
                            .items_center()
                            .gap(px(7.))
                            .pt(px(12.))
                            .border_r_1()
                            .border_color(colors.border)
                            .bg(colors.rail.alpha(0.9))
                            .children(
                                [
                                    ("editor-select", MoonIconName::Select, "Select"),
                                    ("editor-crop", MoonIconName::Crop, "Crop"),
                                    ("editor-shape", MoonIconName::Shape, "Shape"),
                                    ("editor-text", MoonIconName::Text, "Text"),
                                    ("editor-pen", MoonIconName::Draw, "Draw"),
                                    ("editor-blur", MoonIconName::Blur, "Blur"),
                                ]
                                .into_iter()
                                .enumerate()
                                .map(
                                    |(index, (id, icon, label))| {
                                        MoonButton::icon_only(id, icon, label)
                                            .variant(ButtonVariant::Quiet)
                                            .selected(index == 0)
                                    },
                                ),
                            ),
                    )
                    .child(
                        v_flex()
                            .h_full()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .p(px(34.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(rgb_alpha(0x09090b, 0.98))
                                    .child(
                                        div()
                                            .relative()
                                            .w_full()
                                            .max_w(px(720.))
                                            .aspect_ratio(16. / 9.)
                                            .rounded(px(8.))
                                            .overflow_hidden()
                                            .border_1()
                                            .border_color(colors.border_light)
                                            .shadow_lg()
                                            .child(
                                                img(if video {
                                                    "wallpaper6.jpg"
                                                } else {
                                                    "wallpaper8.jpg"
                                                })
                                                .size_full()
                                                .object_fit(ObjectFit::Cover),
                                            )
                                            .child(
                                                div()
                                                    .absolute()
                                                    .inset_0()
                                                    .border_1()
                                                    .border_color(gpui::white().alpha(0.06))
                                                    .rounded(px(7.)),
                                            ),
                                    ),
                            )
                            .child(if video {
                                self.render_timeline().into_any_element()
                            } else {
                                self.render_canvas_toolbar().into_any_element()
                            }),
                    )
                    .child(self.render_inspector(video)),
            )
    }

    fn render_canvas_toolbar(&self) -> impl IntoElement {
        let colors = palette();
        h_flex()
            .h(px(62.))
            .flex_none()
            .justify_center()
            .border_t_1()
            .border_color(colors.border)
            .bg(colors.app_background)
            .child(
                h_flex()
                    .h(px(40.))
                    .px(px(8.))
                    .gap(px(5.))
                    .rounded(px(13.))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.surface)
                    .shadow_lg()
                    .child(
                        MoonButton::icon_only("zoom-out", MoonIconName::ZoomOut, "Zoom out")
                            .variant(ButtonVariant::Quiet),
                    )
                    .child(
                        div()
                            .w(px(58.))
                            .text_center()
                            .text_xs()
                            .text_color(colors.text_muted)
                            .child("72%"),
                    )
                    .child(
                        MoonButton::icon_only("zoom-in", MoonIconName::ZoomIn, "Zoom in")
                            .variant(ButtonVariant::Quiet),
                    )
                    .child(div().w(px(1.)).h(px(20.)).mx(px(3.)).bg(colors.border))
                    .child(
                        MoonButton::icon_only("fit-canvas", MoonIconName::Fit, "Fit canvas")
                            .variant(ButtonVariant::Quiet),
                    ),
            )
    }

    fn render_timeline(&self) -> impl IntoElement {
        let colors = palette();
        v_flex()
            .h(px(178.))
            .flex_none()
            .border_t_1()
            .border_color(colors.border)
            .bg(colors.app_background)
            .child(
                h_flex()
                    .h(px(38.))
                    .px(px(12.))
                    .justify_between()
                    .border_b_1()
                    .border_color(colors.border)
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(MoonIcon::new(MoonIconName::Play).size(px(13.)))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.text_muted)
                                    .child("Timeline"),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.text_faint)
                            .child("00:00:08:14  /  00:00:24:00"),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .p(px(10.))
                    .gap(px(7.))
                    .child(
                        h_flex()
                            .h(px(54.))
                            .rounded(px(7.))
                            .overflow_hidden()
                            .border_1()
                            .border_color(colors.accent.alpha(0.55))
                            .bg(colors.surface)
                            .children((0..7).map(|index| {
                                img(format!("wallpaper{}.jpg", index + 1))
                                    .h_full()
                                    .flex_1()
                                    .object_fit(ObjectFit::Cover)
                            })),
                    )
                    .child(
                        div()
                            .h(px(30.))
                            .rounded(px(6.))
                            .bg(colors.surface_hover)
                            .border_1()
                            .border_color(colors.border)
                            .child(
                                div()
                                    .ml(px(38.))
                                    .mt(px(13.))
                                    .h(px(3.))
                                    .w(px(360.))
                                    .rounded_full()
                                    .bg(colors.accent.alpha(0.45)),
                            ),
                    ),
            )
    }

    fn render_inspector(&self, video: bool) -> impl IntoElement {
        let colors = palette();
        v_flex()
            .w(px(250.))
            .h_full()
            .flex_none()
            .border_l_1()
            .border_color(colors.border)
            .bg(colors.rail.alpha(0.86))
            .child(
                h_flex()
                    .h(px(42.))
                    .px(px(14.))
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(colors.border)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text)
                    .child(MoonIcon::new(MoonIconName::Inspector).size(px(14.)))
                    .child("Properties"),
            )
            .child(
                v_flex()
                    .p(px(14.))
                    .gap(px(12.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text_faint)
                            .child(if video {
                                "V I D E O"
                            } else {
                                "T R A N S F O R M"
                            }),
                    )
                    .children(
                        [
                            ("Position", "0, 0"),
                            ("Size", "1920 × 1080"),
                            ("Scale", "100%"),
                            (
                                if video { "Volume" } else { "Rotation" },
                                if video { "0.0 dB" } else { "0°" },
                            ),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(index, (label, value))| {
                            h_flex()
                                .id(("inspector-row", index))
                                .h(px(32.))
                                .px(px(9.))
                                .justify_between()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.surface.alpha(0.72))
                                .child(div().text_xs().text_color(colors.text_subtle).child(label))
                                .child(div().text_xs().text_color(colors.text).child(value))
                        }),
                    )
                    .child(div().mt(px(8.)).h(px(1.)).w_full().bg(colors.border))
                    .child(
                        h_flex()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.text_muted)
                                    .child("Opacity"),
                            )
                            .child(div().text_xs().text_color(colors.text).child("100%")),
                    )
                    .child(
                        div()
                            .h(px(4.))
                            .w_full()
                            .rounded_full()
                            .bg(colors.surface_pressed)
                            .child(div().h_full().w_full().rounded_full().bg(colors.accent)),
                    ),
            )
    }

    fn render_components(&self) -> impl IntoElement {
        let colors = palette();
        v_flex()
            .size_full()
            .p(px(24.))
            .gap(px(22.))
            .bg(colors.canvas)
            .child(
                v_flex()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child("MoonSnap controls"),
                    )
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .child(
                                MoonButton::new("gallery-primary", "Primary")
                                    .variant(ButtonVariant::Primary),
                            )
                            .child(MoonButton::new("gallery-secondary", "Secondary"))
                            .child(
                                MoonButton::new("gallery-quiet", "Quiet")
                                    .variant(ButtonVariant::Quiet),
                            )
                            .child(
                                MoonButton::new("gallery-danger", "Delete")
                                    .variant(ButtonVariant::Destructive),
                            )
                            .child(MoonButton::new("gallery-disabled", "Disabled").disabled(true)),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child("MoonSnap iconography"),
                    )
                    .child(
                        h_flex().gap(px(8.)).children(
                            [
                                (MoonIconName::Library, "Library"),
                                (MoonIconName::Capture, "Capture"),
                                (MoonIconName::Editor, "Editor"),
                                (MoonIconName::Crop, "Crop"),
                                (MoonIconName::Text, "Text"),
                                (MoonIconName::Draw, "Draw"),
                                (MoonIconName::Video, "Video"),
                                (MoonIconName::Settings, "Settings"),
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(index, (icon, label))| {
                                v_flex()
                                    .id(("gallery-icon", index))
                                    .w(px(78.))
                                    .h(px(66.))
                                    .items_center()
                                    .justify_center()
                                    .gap(px(7.))
                                    .rounded(px(10.))
                                    .border_1()
                                    .border_color(colors.border)
                                    .bg(colors.surface.alpha(0.72))
                                    .text_color(colors.text_muted)
                                    .child(MoonIcon::new(icon).size(px(17.)))
                                    .child(
                                        div().text_xs().text_color(colors.text_faint).child(label),
                                    )
                            }),
                        ),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child("Obsidian Glass tokens"),
                    )
                    .child(
                        h_flex().gap(px(10.)).children(
                            [
                                ("Canvas", colors.canvas),
                                ("Surface", colors.surface),
                                ("Selected", colors.surface_selected),
                                ("Graphite", colors.accent),
                                ("Status", colors.secondary_accent),
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(index, (name, color))| {
                                v_flex()
                                    .id(("token", index))
                                    .w(px(132.))
                                    .overflow_hidden()
                                    .rounded(px(10.))
                                    .border_1()
                                    .border_color(colors.border)
                                    .child(div().h(px(72.)).w_full().bg(color))
                                    .child(
                                        div()
                                            .p(px(8.))
                                            .bg(colors.surface)
                                            .text_xs()
                                            .text_color(colors.text_muted)
                                            .child(name),
                                    )
                            }),
                        ),
                    ),
            )
    }
}

fn rgb_alpha(value: u32, alpha: f32) -> gpui::Hsla {
    gpui::rgb(value).alpha(alpha).into()
}

impl Render for MoonSnapApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette();
        let content = match self.state.active {
            WorkspaceView::Library => self.render_library(window, cx).into_any_element(),
            WorkspaceView::ImageEditor => self.render_editor_placeholder(false).into_any_element(),
            WorkspaceView::VideoEditor => self.render_editor_placeholder(true).into_any_element(),
            WorkspaceView::Components => self.render_components().into_any_element(),
        };

        v_flex()
            .id("moonsnap-root")
            .key_context("MoonSnap")
            .size_full()
            .overflow_hidden()
            .bg(colors.app_background)
            .font_family("Segoe UI Variable")
            .text_color(colors.text)
            .on_action(cx.listener(Self::show_library))
            .on_action(cx.listener(Self::show_image_editor))
            .on_action(cx.listener(Self::show_video_editor))
            .on_action(cx.listener(Self::show_components))
            .on_action(cx.listener(Self::toggle_compact))
            .child(self.render_titlebar(cx))
            .child(div().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_is_idempotent_and_updates_status_on_change() {
        let mut state = AppState::new(InitialView::Library);
        assert!(!state.navigate(WorkspaceView::Library));
        assert_eq!(state.status, SharedString::from("Native shell ready"));

        assert!(state.navigate(WorkspaceView::VideoEditor));
        assert_eq!(state.active, WorkspaceView::VideoEditor);
        assert_eq!(state.status, SharedString::from("Opened Video Editor"));
    }

    #[test]
    fn density_toggle_has_one_source_of_truth() {
        let mut state = AppState::new(InitialView::Library);
        assert!(!state.compact);
        state.toggle_compact();
        assert!(state.compact);
        state.toggle_compact();
        assert!(!state.compact);
    }

    #[test]
    fn capture_selection_updates_visible_state_and_status() {
        let mut state = AppState::new(InitialView::Library);
        state.select_capture(5);

        assert_eq!(state.selected_capture, Some(5));
        assert_eq!(state.status, SharedString::from("Selected capture 6"));

        state.clear_selection();
        assert_eq!(state.selected_capture, None);
        assert_eq!(state.status, SharedString::from("Selection cleared"));
    }
}
