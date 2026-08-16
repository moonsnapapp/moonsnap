use gpui::{
    App, Hsla, IntoElement, Pixels, RenderOnce, SharedString, Styled as _, Window, px, svg,
};

/// Semantic MoonSnap icon names backed by gpui-component's pinned Lucide SVG set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoonIconName {
    Back,
    Area,
    Blur,
    Capture,
    Check,
    Close,
    Crop,
    Delete,
    Display,
    Draw,
    Editor,
    Ellipsis,
    Export,
    ExternalLink,
    Favorite,
    FavoriteFilled,
    File,
    Fit,
    Folder,
    FolderOpen,
    Gif,
    Image,
    Info,
    Inspector,
    Library,
    Maximize,
    Minimize,
    Microphone,
    Pause,
    Play,
    Redo,
    Record,
    Search,
    Select,
    Settings,
    Shape,
    Sort,
    StatusReady,
    Stop,
    SystemAudio,
    Tag,
    Text,
    Theme,
    Undo,
    Video,
    Window,
    ZoomIn,
    ZoomOut,
}

impl MoonIconName {
    pub const ALL: [Self; 48] = [
        Self::Back,
        Self::Area,
        Self::Blur,
        Self::Capture,
        Self::Check,
        Self::Close,
        Self::Crop,
        Self::Delete,
        Self::Display,
        Self::Draw,
        Self::Editor,
        Self::Ellipsis,
        Self::Export,
        Self::ExternalLink,
        Self::Favorite,
        Self::FavoriteFilled,
        Self::File,
        Self::Fit,
        Self::Folder,
        Self::FolderOpen,
        Self::Gif,
        Self::Image,
        Self::Info,
        Self::Inspector,
        Self::Library,
        Self::Maximize,
        Self::Minimize,
        Self::Microphone,
        Self::Pause,
        Self::Play,
        Self::Redo,
        Self::Record,
        Self::Search,
        Self::Select,
        Self::Settings,
        Self::Shape,
        Self::Sort,
        Self::StatusReady,
        Self::Stop,
        Self::SystemAudio,
        Self::Tag,
        Self::Text,
        Self::Theme,
        Self::Undo,
        Self::Video,
        Self::Window,
        Self::ZoomIn,
        Self::ZoomOut,
    ];

    /// Asset identifier consumed by the desktop process' combined asset source.
    pub fn asset_path(self) -> &'static str {
        match self {
            Self::Back => "icons/chevron-left.svg",
            Self::Area => "moonsnap-icons/scan.svg",
            Self::Blur => "icons/asterisk.svg",
            Self::Capture | Self::Image => "moonsnap-icons/camera.svg",
            Self::ZoomIn => "icons/plus.svg",
            Self::Check => "icons/check.svg",
            Self::Close => "icons/close.svg",
            Self::Crop | Self::Editor => "icons/frame.svg",
            Self::Delete => "icons/delete.svg",
            Self::Display => "moonsnap-icons/monitor.svg",
            Self::Draw => "icons/palette.svg",
            Self::Ellipsis => "icons/ellipsis.svg",
            Self::Export => "icons/arrow-up.svg",
            Self::ExternalLink => "icons/external-link.svg",
            Self::Favorite => "icons/star.svg",
            Self::FavoriteFilled => "icons/star-fill.svg",
            Self::File => "icons/file.svg",
            Self::Fit | Self::Maximize => "icons/maximize.svg",
            Self::Folder => "icons/folder.svg",
            Self::FolderOpen => "icons/folder-open.svg",
            Self::Gif => "moonsnap-icons/image-play.svg",
            Self::Info => "icons/info.svg",
            Self::Inspector => "icons/inspector.svg",
            Self::Library => "icons/layout-dashboard.svg",
            Self::Minimize | Self::ZoomOut => "icons/minus.svg",
            Self::Microphone => "moonsnap-icons/microphone.svg",
            Self::Pause => "icons/pause.svg",
            Self::Play => "icons/play.svg",
            Self::Redo => "icons/redo-2.svg",
            Self::Record => "moonsnap-icons/record.svg",
            Self::Search => "icons/search.svg",
            Self::Select => "icons/arrow-up.svg",
            Self::Settings => "icons/settings.svg",
            Self::Shape => "icons/chart-pie.svg",
            Self::Sort => "icons/sort-descending.svg",
            Self::StatusReady => "icons/circle-check.svg",
            Self::Stop => "moonsnap-icons/stop.svg",
            Self::SystemAudio => "moonsnap-icons/volume.svg",
            Self::Tag => "icons/asterisk.svg",
            Self::Text => "icons/case-sensitive.svg",
            Self::Theme => "icons/sun.svg",
            Self::Undo => "icons/undo-2.svg",
            Self::Video => "moonsnap-icons/video.svg",
            Self::Window => "moonsnap-icons/app-window.svg",
        }
    }
}

#[derive(IntoElement)]
pub struct MoonIcon {
    name: MoonIconName,
    size: Pixels,
    color: Option<Hsla>,
}

impl MoonIcon {
    pub fn new(name: MoonIconName) -> Self {
        Self {
            name,
            size: px(15.),
            color: None,
        }
    }

    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }

    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    fn resolved_color(&self, inherited: Hsla) -> Hsla {
        self.color.unwrap_or(inherited)
    }
}

impl RenderOnce for MoonIcon {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let text_color = self.resolved_color(window.text_style().color);
        svg()
            .flex_none()
            .size(self.size)
            .text_color(text_color)
            .path(SharedString::from(self.name.asset_path()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_color_inherits_from_the_control_unless_explicitly_overridden() {
        let inherited: Hsla = gpui::rgb(0xabcdef).into();
        let explicit: Hsla = gpui::rgb(0x123456).into();

        assert_eq!(
            MoonIcon::new(MoonIconName::Settings).resolved_color(inherited),
            inherited
        );
        assert_eq!(
            MoonIcon::new(MoonIconName::Settings)
                .color(explicit)
                .resolved_color(inherited),
            explicit
        );
    }
}
