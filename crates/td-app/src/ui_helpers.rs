use gpui_kit::component::{ActiveTheme as _, scroll::ScrollableElement as _};
use gpui_kit::*;

#[derive(Clone, Copy)]
pub enum BadgeKind {
    Neutral,
    Info,
    Success,
    Warning,
    Danger,
}

pub fn panel_header(title: &str, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .flex()
        .items_center()
        .pb_2()
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(title.to_string()),
        )
}

pub fn section_card(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_lg()
        .bg(theme.group_box)
        .border_1()
        .border_color(theme.border)
}

pub fn section_title(title: &str, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.muted_foreground)
        .child(title.to_uppercase())
}

pub fn field_label(label: &str, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.muted_foreground)
        .child(label.to_string())
}

pub fn status_badge(label: impl Into<SharedString>, kind: BadgeKind, cx: &App) -> Div {
    let theme = cx.theme();
    let (bg, fg) = match kind {
        BadgeKind::Neutral => (theme.muted, theme.muted_foreground),
        BadgeKind::Info => (theme.info.opacity(0.18), theme.info),
        BadgeKind::Success => (theme.success.opacity(0.18), theme.success),
        BadgeKind::Warning => (theme.warning.opacity(0.20), theme.warning),
        BadgeKind::Danger => (theme.danger.opacity(0.18), theme.danger),
    };
    div()
        .px_2()
        .py(px(2.))
        .rounded_sm()
        .bg(bg)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(label.into())
}

pub fn feedback_banner(message: &str, is_error: bool, cx: &App) -> Div {
    let theme = cx.theme();
    let (bg, border, fg) = if is_error {
        (
            theme.danger.opacity(0.12),
            theme.danger.opacity(0.45),
            theme.danger,
        )
    } else {
        (
            theme.success.opacity(0.12),
            theme.success.opacity(0.45),
            theme.success,
        )
    };
    div()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_sm()
        .text_color(fg)
        .child(message.to_string())
}

pub fn log_console(id: impl Into<ElementId>, lines: &[String], empty_hint: &str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let content = if lines.is_empty() {
        div()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(empty_hint.to_string())
            .into_any_element()
    } else {
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(lines.iter().map(|line| {
                let color = if line.contains("[ERROR]") || line.contains("[stderr]") {
                    theme.danger
                } else if line.contains("[DONE]") {
                    theme.success
                } else if line.contains("[SKIP]") {
                    theme.info
                } else if line.contains("[DELETE]")
                    || line.contains("[RMDIR]")
                    || line.contains("[RETRY")
                    || line.contains("[WARN]")
                    || line.contains("[CANCEL")
                {
                    theme.warning
                } else {
                    theme.foreground
                };
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(color)
                    .child(line.clone())
            }))
            .into_any_element()
    };

    div()
        .id(id)
        .flex_1()
        .min_h(px(140.))
        .p_3()
        .rounded_md()
        .bg(theme.background)
        .border_1()
        .border_color(theme.border)
        .overflow_y_scrollbar()
        .child(content)
        .into_any_element()
}
