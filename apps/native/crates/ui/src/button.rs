use std::rc::Rc;

use gpui::{
    App, ClickEvent, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    prelude::FluentBuilder as _, px,
};
use gpui_base::Button;

use crate::{MoonIcon, MoonIconName, palette};

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    Primary,
    #[default]
    Secondary,
    Quiet,
    Destructive,
}

#[derive(IntoElement)]
pub struct MoonButton {
    id: ElementId,
    label: SharedString,
    accessibility_label: SharedString,
    icon: Option<MoonIconName>,
    variant: ButtonVariant,
    disabled: bool,
    selected: bool,
    compact: bool,
    square: bool,
    on_click: Option<ClickHandler>,
}

impl MoonButton {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        let label = label.into();
        Self {
            id: id.into(),
            accessibility_label: label.clone(),
            label,
            icon: None,
            variant: ButtonVariant::Secondary,
            disabled: false,
            selected: false,
            compact: false,
            square: false,
            on_click: None,
        }
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    pub fn icon_only(
        id: impl Into<ElementId>,
        icon: MoonIconName,
        accessibility_label: impl Into<SharedString>,
    ) -> Self {
        Self::new(id, "").icon(icon).square(accessibility_label)
    }

    pub fn icon(mut self, icon: MoonIconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn square(mut self, accessibility_label: impl Into<SharedString>) -> Self {
        self.compact = true;
        self.square = true;
        self.accessibility_label = accessibility_label.into();
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for MoonButton {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let colors = palette();
        let disabled = self.disabled;
        let compact = self.compact;
        let square = self.square;
        let icon = self.icon;
        let has_label = !self.label.is_empty();
        let (background, foreground, border, hover) = match self.variant {
            ButtonVariant::Primary => (
                colors.accent,
                colors.accent_text,
                colors.accent,
                colors.accent_hover,
            ),
            ButtonVariant::Secondary => (
                colors.surface,
                colors.text,
                colors.border,
                colors.surface_hover,
            ),
            ButtonVariant::Quiet => (
                gpui::transparent_black(),
                colors.text_muted,
                gpui::transparent_black(),
                colors.surface_hover,
            ),
            ButtonVariant::Destructive => (
                colors.danger,
                colors.text,
                colors.danger,
                colors.danger_hover,
            ),
        };

        Button::new(self.id)
            .accessibility_label(self.accessibility_label)
            .disabled(disabled)
            .selected(self.selected)
            .h(if square {
                px(30.)
            } else if compact {
                px(22.)
            } else {
                px(34.)
            })
            .when(square, |button| button.w(px(30.)).p_0())
            .when(!square, |button| {
                button.px(if compact { px(9.) } else { px(12.) })
            })
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .rounded(if square {
                px(9.)
            } else if compact {
                px(7.)
            } else {
                px(8.)
            })
            .border_1()
            .border_color(border)
            .bg(background)
            .text_color(foreground)
            .when(compact, |button| button.text_xs())
            .when(!compact, |button| button.text_sm())
            .cursor_pointer()
            .styles(|styles| {
                styles
                    .selected(|style| {
                        style
                            .bg(colors.surface_selected)
                            .border_color(colors.accent)
                            .text_color(colors.text)
                    })
                    .disabled(|style| style.opacity(0.42))
            })
            .when(!disabled, |button| {
                button
                    .hover(|style| style.bg(hover))
                    .active(|style| style.bg(colors.surface_pressed))
                    .focus_visible(|style| style.border_color(colors.focus_ring).border_2())
            })
            .when_some(self.on_click, |button, handler| {
                button.on_click(move |event, window, cx| handler(event, window, cx))
            })
            .when_some(icon, |button, icon| button.child(MoonIcon::new(icon)))
            .when(has_label, |button| button.child(self.label))
    }
}
