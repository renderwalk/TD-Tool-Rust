use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;
use td_core::config::AppTheme;

fn hex(rgb: u32) -> Hsla {
    gpui_kit::rgb(rgb).into()
}

pub fn apply_app_theme(app_theme: AppTheme, cx: &mut App) {
    match app_theme {
        AppTheme::StudioDark => {
            Theme::change(ThemeMode::Dark, None, cx);
        }
        AppTheme::StudioLight => {
            Theme::change(ThemeMode::Light, None, cx);
        }
        AppTheme::BlenderDark => {
            Theme::change(ThemeMode::Dark, None, cx);
            Theme::update(cx, |theme| {
                let c = &mut theme.colors;
                // Neutral calibrated studio grays from Blender's default Dark theme
                c.background = hex(0x1D1D1D);
                c.foreground = hex(0xE6E6E6);
                c.border = hex(0x444444);
                c.window_border = hex(0x141414);

                c.sidebar = hex(0x282828);
                c.sidebar_border = hex(0x181818);
                c.sidebar_foreground = hex(0xD9D9D9);
                c.sidebar_accent = hex(0x3A3A3A);
                c.sidebar_accent_foreground = hex(0xFFFFFF);
                c.sidebar_primary = hex(0x4772B3);
                c.sidebar_primary_foreground = hex(0xFFFFFF);

                c.group_box = hex(0x303030);
                c.group_box_foreground = hex(0xE6E6E6);
                c.popover = hex(0x242424);
                c.popover_foreground = hex(0xE6E6E6);
                c.input = hex(0x1D1D1D);

                c.muted = hex(0x3D3D3D);
                c.muted_foreground = hex(0x9E9E9E);
                c.accent = hex(0x3D3D3D);
                c.accent_foreground = hex(0xFFFFFF);

                // Blender's signature active steel blue (#4772B3)
                c.primary = hex(0x4772B3);
                c.primary_hover = hex(0x5680C2);
                c.primary_active = hex(0x3B629B);
                c.primary_foreground = hex(0xFFFFFF);

                c.button = hex(0x545454);
                c.button_hover = hex(0x656565);
                c.button_active = hex(0x4772B3);
                c.button_foreground = hex(0xE6E6E6);

                c.button_primary = hex(0x4772B3);
                c.button_primary_hover = hex(0x5680C2);
                c.button_primary_active = hex(0x3B629B);
                c.button_primary_foreground = hex(0xFFFFFF);

                c.secondary = hex(0x454545);
                c.secondary_hover = hex(0x545454);
                c.secondary_active = hex(0x3A3A3A);
                c.secondary_foreground = hex(0xE6E6E6);
                c.button_secondary = hex(0x454545);
                c.button_secondary_hover = hex(0x545454);
                c.button_secondary_active = hex(0x3A3A3A);
                c.button_secondary_foreground = hex(0xE6E6E6);

                c.list = hex(0x242424);
                c.list_even = hex(0x292929);
                c.list_hover = hex(0x3B3B3B);
                c.list_active = hex(0x354B6E);
                c.list_active_border = hex(0x4772B3);
                c.list_head = hex(0x282828);

                c.table = hex(0x242424);
                c.table_even = hex(0x292929);
                c.table_hover = hex(0x3B3B3B);
                c.table_active = hex(0x354B6E);
                c.table_active_border = hex(0x4772B3);
                c.table_head = hex(0x282828);
                c.table_head_foreground = hex(0xBDBDBD);
                c.table_row_border = hex(0x383838);

                c.title_bar = hex(0x232323);
                c.title_bar_border = hex(0x181818);
                c.status_bar = hex(0x232323);
                c.status_bar_border = hex(0x181818);

                c.ring = hex(0x5680C2);
                c.caret = hex(0x5680C2);
                c.selection = hex(0x4772B3).opacity(0.45);
                c.progress_bar = hex(0x4772B3);

                c.info = hex(0x5680C2);
                c.info_hover = hex(0x6892D4);
                c.info_active = hex(0x4772B3);
                c.info_foreground = hex(0xFFFFFF);

                c.success = hex(0x47A86A);
                c.success_hover = hex(0x54B877);
                c.success_active = hex(0x3C915B);
                c.success_foreground = hex(0xFFFFFF);

                // Blender selection orange for warnings/highlights
                c.warning = hex(0xED8936);
                c.warning_hover = hex(0xF69B4F);
                c.warning_active = hex(0xD97826);
                c.warning_foreground = hex(0x1D1D1D);

                c.danger = hex(0xD9534F);
                c.danger_hover = hex(0xE56460);
                c.danger_active = hex(0xC0423E);
                c.danger_foreground = hex(0xFFFFFF);
                c.button_danger = hex(0xC94642);
                c.button_danger_hover = hex(0xD9534F);
                c.button_danger_active = hex(0xB03A36);
                c.button_danger_foreground = hex(0xFFFFFF);

                c.scrollbar = hex(0x232323);
                c.scrollbar_thumb = hex(0x5A5A5A);
                c.scrollbar_thumb_hover = hex(0x757575);
            });
        }
        AppTheme::AtomOneDark => {
            Theme::change(ThemeMode::Dark, None, cx);
            Theme::update(cx, |theme| {
                let c = &mut theme.colors;
                // Classic Atom One Dark cool slate-blue palette
                c.background = hex(0x282C34);
                c.foreground = hex(0xD7DAE0);
                c.border = hex(0x3B4048);
                c.window_border = hex(0x181A1F);

                c.sidebar = hex(0x21252B);
                c.sidebar_border = hex(0x181A1F);
                c.sidebar_foreground = hex(0xABB2BF);
                c.sidebar_accent = hex(0x2C313A);
                c.sidebar_accent_foreground = hex(0xD7DAE0);
                c.sidebar_primary = hex(0x528BFF);
                c.sidebar_primary_foreground = hex(0xFFFFFF);

                c.group_box = hex(0x2C313C);
                c.group_box_foreground = hex(0xD7DAE0);
                c.popover = hex(0x21252B);
                c.popover_foreground = hex(0xD7DAE0);
                c.input = hex(0x1D1F23);

                c.muted = hex(0x333842);
                c.muted_foreground = hex(0x7F848E);
                c.accent = hex(0x323842);
                c.accent_foreground = hex(0xD7DAE0);

                // Signature Atom One Dark electric blue (#528BFF / #61AFEF)
                c.primary = hex(0x528BFF);
                c.primary_hover = hex(0x61AFEF);
                c.primary_active = hex(0x4078F2);
                c.primary_foreground = hex(0xFFFFFF);

                c.button = hex(0x353B45);
                c.button_hover = hex(0x3E4451);
                c.button_active = hex(0x4B5263);
                c.button_foreground = hex(0xD7DAE0);

                c.button_primary = hex(0x528BFF);
                c.button_primary_hover = hex(0x61AFEF);
                c.button_primary_active = hex(0x4078F2);
                c.button_primary_foreground = hex(0xFFFFFF);

                c.secondary = hex(0x353B45);
                c.secondary_hover = hex(0x3E4451);
                c.secondary_active = hex(0x4B5263);
                c.secondary_foreground = hex(0xD7DAE0);
                c.button_secondary = hex(0x353B45);
                c.button_secondary_hover = hex(0x3E4451);
                c.button_secondary_active = hex(0x4B5263);
                c.button_secondary_foreground = hex(0xD7DAE0);

                c.list = hex(0x21252B);
                c.list_even = hex(0x252932);
                c.list_hover = hex(0x2C313A);
                c.list_active = hex(0x2F394A);
                c.list_active_border = hex(0x528BFF);
                c.list_head = hex(0x21252B);

                c.table = hex(0x21252B);
                c.table_even = hex(0x252932);
                c.table_hover = hex(0x2C313A);
                c.table_active = hex(0x2F394A);
                c.table_active_border = hex(0x528BFF);
                c.table_head = hex(0x21252B);
                c.table_head_foreground = hex(0x9DA5B4);
                c.table_row_border = hex(0x323741);

                c.title_bar = hex(0x21252B);
                c.title_bar_border = hex(0x181A1F);
                c.status_bar = hex(0x21252B);
                c.status_bar_border = hex(0x181A1F);

                c.ring = hex(0x528BFF);
                c.caret = hex(0x528BFF);
                c.selection = hex(0x3E4451);
                c.progress_bar = hex(0x61AFEF);

                // One Dark syntax accents
                c.info = hex(0x56B6C2);
                c.info_hover = hex(0x67C4D0);
                c.info_active = hex(0x46A2AE);
                c.info_foreground = hex(0x21252B);

                c.success = hex(0x98C379);
                c.success_hover = hex(0xA6CE89);
                c.success_active = hex(0x83B163);
                c.success_foreground = hex(0x21252B);

                c.warning = hex(0xE5C07B);
                c.warning_hover = hex(0xEDCC8E);
                c.warning_active = hex(0xD4AC63);
                c.warning_foreground = hex(0x21252B);

                c.danger = hex(0xE06C75);
                c.danger_hover = hex(0xE87E86);
                c.danger_active = hex(0xCF5963);
                c.danger_foreground = hex(0xFFFFFF);
                c.button_danger = hex(0xD15B65);
                c.button_danger_hover = hex(0xE06C75);
                c.button_danger_active = hex(0xBE4953);
                c.button_danger_foreground = hex(0xFFFFFF);

                c.scrollbar = hex(0x21252B);
                c.scrollbar_thumb = hex(0x4B5263);
                c.scrollbar_thumb_hover = hex(0x5C6370);
            });
        }
    }
}
