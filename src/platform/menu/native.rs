use std::{
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
};

use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::{
            Controls::{
                DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_CHECKED, ODS_DISABLED, ODS_GRAYED,
                ODS_SELECTED, ODT_MENU,
            },
            HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
            WindowsAndMessaging::*,
        },
    },
    core::{Error, PCWSTR, PWSTR, Result, w},
};

use crate::{
    config::{
        ColorScheme, DashboardMode, DoNotDisturb, Mode, MonitorMode, MonitorPosition, UiConfig,
        WidgetPosition, WidgetSize, WidgetStyle,
    },
    ui::{ContextMenu, MenuColors, Palette, Rgb, Tokens, px},
};

use super::{
    ABOUT, EXIT, OPEN, REFRESH, REPOSITORY, SETTINGS, Window, brush, colorref, local,
    make_font_with_quality, rounded_region, wide,
};
use crate::platform::{Menu, mouse_menu::MouseMenu, widget::Object};

const CLASS: windows::core::PCWSTR = w!("CodexUsageMonitor.ContextMenuOwner");
const ICON_FACES: [&str; 2] = ["Segoe Fluent Icons", "Segoe MDL2 Assets"];
pub(in crate::platform) const TOGGLE_WIDGET: usize = 1100;
const FIRST_POSITION: usize = 1101;
const COMPACT: usize = 1106;
const STANDARD: usize = 1107;
const DND_OFF: usize = 1108;
const DND_HOUR: usize = 1109;
const DND_FOUR_HOURS: usize = 1110;
const DND_TOMORROW: usize = 1111;
const DND_MANUAL: usize = 1112;
const FIRST_STYLE: usize = 1113;
const FIRST_SIZE: usize = 1118;
const ADAPT_SIZE: usize = 1122;
const ALLOW_FALLBACK: usize = 1123;
const FIRST_SCHEME: usize = 1129;
const MONITOR_PRIMARY: usize = 1125;
const MONITOR_SELECTED: usize = 1126;
const MONITOR_ALL: usize = 1127;
pub(in crate::platform) const MONITOR_SETTINGS: usize = 1128;
const STYLES: [(WidgetStyle, &str); 5] = [
    (WidgetStyle::DualBar, "Dual Bar"),
    (WidgetStyle::DualRing, "Dual Ring"),
    (WidgetStyle::Minimal, "Minimal"),
    (WidgetStyle::Extended, "Extended"),
    (WidgetStyle::TrendBar, "Trend Bar"),
];
const SIZES: [(WidgetSize, &str, &str); 4] = [
    (WidgetSize::Auto, "Авто", "Auto"),
    (WidgetSize::Small, "S", "S"),
    (WidgetSize::Medium, "M", "M"),
    (WidgetSize::Large, "L", "L"),
];
const POSITIONS: [(Option<WidgetPosition>, &str, &str); 5] = [
    (None, "Автоматически", "Automatic"),
    (Some(WidgetPosition::Left), "Слева", "Left"),
    (Some(WidgetPosition::Right), "Справа", "Right"),
    (
        Some(WidgetPosition::Before),
        "Перед значками",
        "Before app icons",
    ),
    (
        Some(WidgetPosition::Beside),
        "Рядом со значками",
        "Beside app icons",
    ),
];

pub(in crate::platform) fn widget_selection(ui: &mut UiConfig, id: usize) -> bool {
    match id {
        TOGGLE_WIDGET => {
            ui.mode = if ui.mode == Mode::Auto {
                Mode::Tray
            } else {
                Mode::Auto
            };
            true
        }
        ADAPT_SIZE => {
            ui.widget.adaptive_size = !ui.widget.adaptive_size;
            true
        }
        ALLOW_FALLBACK => {
            ui.widget.allow_style_fallback = !ui.widget.allow_style_fallback;
            true
        }
        _ => {
            if let Some(&(position, _, _)) = id
                .checked_sub(FIRST_POSITION)
                .and_then(|i| POSITIONS.get(i))
            {
                position != std::mem::replace(&mut ui.position, position)
            } else if let Some(&(style, _)) =
                id.checked_sub(FIRST_STYLE).and_then(|i| STYLES.get(i))
            {
                style != std::mem::replace(&mut ui.widget.style, style)
            } else if let Some(&(size, _, _)) =
                id.checked_sub(FIRST_SIZE).and_then(|i| SIZES.get(i))
            {
                size != std::mem::replace(&mut ui.widget.size, size)
            } else {
                false
            }
        }
    }
}

pub(in crate::platform) fn scheme_selection(id: usize) -> Option<ColorScheme> {
    ColorScheme::ALL.get(id.checked_sub(FIRST_SCHEME)?).copied()
}

pub(in crate::platform) fn monitor_selection(id: usize) -> Option<MonitorMode> {
    match id {
        MONITOR_PRIMARY => Some(MonitorMode::Primary),
        MONITOR_SELECTED => Some(MonitorMode::Selected),
        MONITOR_ALL => Some(MonitorMode::All),
        _ => None,
    }
}

pub(in crate::platform) fn widget_override_selection(
    ui: &mut UiConfig,
    monitor: &str,
    id: usize,
) -> bool {
    let Some((widget, position)) = ui.monitors.widget_for(Some(monitor), false, ui) else {
        return false;
    };
    let mut effective = ui.clone();
    effective.widget = widget;
    effective.position = position;
    if !widget_selection(&mut effective, id) {
        return false;
    }
    let rule = ui.monitors.overrides.entry(monitor.to_owned()).or_default();
    match id {
        TOGGLE_WIDGET => rule.enabled = false,
        ADAPT_SIZE => rule.adaptive_size = Some(effective.widget.adaptive_size),
        ALLOW_FALLBACK => rule.allow_style_fallback = Some(effective.widget.allow_style_fallback),
        _ if (FIRST_STYLE..FIRST_STYLE + STYLES.len()).contains(&id) => {
            rule.style = Some(effective.widget.style)
        }
        _ if (FIRST_SIZE..FIRST_SIZE + SIZES.len()).contains(&id) => {
            rule.size = Some(effective.widget.size)
        }
        _ => {
            rule.position = Some(match effective.position {
                None => MonitorPosition::Auto,
                Some(WidgetPosition::Left) => MonitorPosition::Left,
                Some(WidgetPosition::Right) => MonitorPosition::Right,
                Some(WidgetPosition::Before) => MonitorPosition::Before,
                Some(WidgetPosition::Beside) => MonitorPosition::Beside,
            })
        }
    }
    true
}

pub(in crate::platform) fn popup_selection(id: usize) -> Option<DashboardMode> {
    match id {
        COMPACT => Some(DashboardMode::Compact),
        STANDARD => Some(DashboardMode::Standard),
        _ => None,
    }
}

pub(in crate::platform) fn dnd_selection(id: usize, utc: u64, date: u32) -> Option<DoNotDisturb> {
    match id {
        DND_OFF => Some(DoNotDisturb::Off),
        DND_HOUR => Some(DoNotDisturb::OneHour(utc.saturating_add(3600))),
        DND_FOUR_HOURS => Some(DoNotDisturb::FourHours(utc.saturating_add(14_400))),
        DND_TOMORROW if date != 0 => Some(DoNotDisturb::UntilTomorrow(date)),
        DND_MANUAL => Some(DoNotDisturb::Manual),
        _ => None,
    }
}

pub(in crate::platform) fn register(module: HINSTANCE) -> Result<()> {
    // SAFETY: USER32 copies the class record and calls its procedure on the owning UI thread.
    unsafe {
        let class = WNDCLASSW {
            lpszClassName: CLASS,
            hInstance: module,
            lpfnWndProc: Some(owner_proc),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            Err(Error::from_thread())
        } else {
            Ok(())
        }
    }
}

pub(in crate::platform) fn is_menu_window(hwnd: HWND) -> bool {
    // SAFETY: The class-name buffer is writable, and only HWNDs owned by this UI thread qualify.
    unsafe {
        let mut class = [0u16; 8];
        GetWindowThreadProcessId(hwnd, None) == GetCurrentThreadId()
            && GetClassNameW(hwnd, &mut class) == 6
            && class[..6] == [35, 51, 50, 55, 54, 56] // #32768, the Win32 popup menu class
    }
}

pub(in crate::platform) struct Context<'a> {
    pub owner: HWND,
    pub point: POINT,
    pub tokens: &'a Tokens,
    pub palette: Palette,
    pub ui: &'a UiConfig,
    pub dnd: DoNotDisturb,
    pub can_save: bool,
    pub can_change_widget: bool,
    pub saving: bool,
}

pub(in crate::platform) struct NativeMenu {
    owner: Window,
    root: Menu,
    drawing: Box<Drawing>,
    point: POINT,
}

struct Item {
    label: Vec<u16>,
    glyph: u16,
    submenu: bool,
    separator: bool,
    radio: bool,
}

struct Drawing {
    metrics: ContextMenuPx,
    body: Object,
    icons: Object,
    chevron: Object,
    base: Object,
    highlight: Object,
    line: Object,
    colors: MenuColors,
    accent: Rgb,
    on_highlight: Option<Rgb>,
    items: Vec<Item>,
}

struct ContextMenuPx {
    dpi: u32,
    minimum: i32,
    height: i32,
    separator: i32,
    icon: i32,
    icon_inset: i32,
    label_inset: i32,
    end_inset: i32,
    hover_inset: i32,
    hover_radius: i32,
}

impl ContextMenuPx {
    fn new(tokens: &ContextMenu, dpi: u32) -> Self {
        let p = |n| px(n, dpi);
        Self {
            dpi,
            minimum: p(tokens.minimum_width),
            height: p(tokens.row_height),
            separator: p(tokens.separator_height),
            icon: p(tokens.icon_size),
            icon_inset: p(tokens.icon_inset),
            label_inset: p(tokens.label_inset),
            end_inset: p(tokens.end_inset),
            hover_inset: p(tokens.hover_inset),
            hover_radius: p(tokens.hover_radius),
        }
    }
}

fn font_face(font: &Object) -> Option<String> {
    // SAFETY: The memory DC is private to this call. Restore its prior font before deleting it.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let previous = SelectObject(dc, font.0);
        let mut name = [0; 64];
        let length = if previous.is_invalid() {
            0
        } else {
            let length = GetTextFaceW(dc, Some(&mut name));
            SelectObject(dc, previous);
            length
        };
        let _ = DeleteDC(dc);
        (length > 0).then(|| {
            String::from_utf16_lossy(&name)
                .trim_end_matches('\0')
                .to_owned()
        })
    }
}

pub(in crate::platform) fn resolve_font(
    [preferred, fallback]: [&str; 2],
    size: i32,
    weight: u16,
    dpi: u32,
    quality: FONT_QUALITY,
) -> Result<(Object, bool)> {
    let create = |family| {
        let name = wide(family);
        make_font_with_quality(PCWSTR(name.as_ptr()), size, weight, dpi, quality)
    };
    // GDI can return a valid font handle for a substitute face, so check the realized family.
    if let Ok(font) = create(preferred)
        && font_face(&font).is_some_and(|face| face.eq_ignore_ascii_case(preferred))
    {
        return Ok((font, true));
    }
    create(fallback).map(|font| (font, false))
}

impl NativeMenu {
    pub fn new(ctx: Context<'_>) -> Result<Self> {
        let locale = &ctx.ui.locale;
        let tr = |ru, en| local(locale, ru, en);
        let tokens = &ctx.tokens.context_menu;
        let colors = if ctx.palette.high_contrast {
            MenuColors {
                background: ctx.palette.window,
                hover: ctx.palette.accent,
                text: ctx.palette.text,
                disabled: ctx.palette.secondary,
                separator: ctx.palette.border,
            }
        } else if ctx.palette.dark {
            tokens.dark
        } else {
            tokens.light
        };
        // SAFETY: All handles are created and used on the UI thread. A submenu transfers
        // ownership to its parent only after successful insertion. The root drops before the brushes.
        unsafe {
            let module = HINSTANCE(GetModuleHandleW(None)?.0);
            let owner = Window(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                CLASS,
                w!("Codex Usage Monitor"),
                WS_POPUP,
                ctx.point.x,
                ctx.point.y,
                1,
                1,
                Some(ctx.owner),
                None,
                Some(module),
                None,
            )?);
            let dpi = GetDpiForWindow(owner.0).max(96);
            let (body, _) = resolve_font(
                [&tokens.text_family, &ctx.tokens.font.fallback],
                tokens.text_size,
                400,
                dpi,
                CLEARTYPE_QUALITY,
            )?;
            let (icons, fluent_icons) =
                resolve_font(ICON_FACES, tokens.icon_size, 400, dpi, ANTIALIASED_QUALITY)?;
            let icon_face = wide(if fluent_icons {
                ICON_FACES[0]
            } else {
                ICON_FACES[1]
            });
            let chevron = make_font_with_quality(
                PCWSTR(icon_face.as_ptr()),
                tokens.chevron_size,
                400,
                dpi,
                ANTIALIASED_QUALITY,
            )?;
            let mut drawing = Box::new(Drawing {
                metrics: ContextMenuPx::new(tokens, dpi),
                body,
                icons,
                chevron,
                base: brush(colors.background)?,
                highlight: brush(colors.hover)?,
                line: brush(colors.separator)?,
                colors,
                accent: ctx.palette.accent,
                on_highlight: ctx.palette.high_contrast.then_some(ctx.palette.on_accent),
                items: Vec::new(),
            });
            let root = Menu(CreatePopupMenu()?);
            let widget = Menu(CreatePopupMenu()?);
            let styles = Menu(CreatePopupMenu()?);
            let sizes = Menu(CreatePopupMenu()?);
            let positions = Menu(CreatePopupMenu()?);
            let smart = Menu(CreatePopupMenu()?);
            let dnd = Menu(CreatePopupMenu()?);
            let monitors = Menu(CreatePopupMenu()?);
            let schemes = Menu(CreatePopupMenu()?);
            let help = Menu(CreatePopupMenu()?);
            let enabled = if ctx.can_save {
                MFS_ENABLED
            } else {
                MFS_DISABLED
            };
            let widget_enabled = if ctx.can_change_widget {
                enabled
            } else {
                MFS_DISABLED
            };
            let checked = |value| if value { MFS_CHECKED } else { MFS_UNCHECKED };
            let mut add = |menu: &Menu, id, title, glyph, state, radio, child| {
                drawing.add(menu, id, title, glyph, state, radio, child)
            };
            add(
                &root,
                OPEN,
                tr("Открыть панель", "Open dashboard"),
                0xe8a7,
                MFS_ENABLED,
                false,
                None,
            )?;
            add(
                &root,
                REFRESH,
                tr("Обновить лимиты", "Refresh limits"),
                0xe72c,
                MFS_ENABLED,
                false,
                None,
            )?;
            add(&root, 0, "", 0, MFS_ENABLED, false, None)?;
            add(
                &widget,
                TOGGLE_WIDGET,
                tr("Показывать виджет", "Show widget"),
                0,
                widget_enabled | checked(ctx.ui.mode == Mode::Auto),
                false,
                None,
            )?;
            add(&widget, 0, "", 0, MFS_ENABLED, false, None)?;
            for (index, &(style, name)) in STYLES.iter().enumerate() {
                add(
                    &styles,
                    FIRST_STYLE + index,
                    name,
                    0,
                    widget_enabled | checked(ctx.ui.widget.style == style),
                    true,
                    None,
                )?;
            }
            add(
                &widget,
                0,
                tr("Вариант", "Style"),
                0,
                MFS_ENABLED,
                false,
                Some(styles),
            )?;
            for (index, &(size, ru, en)) in SIZES.iter().enumerate() {
                add(
                    &sizes,
                    FIRST_SIZE + index,
                    tr(ru, en),
                    0,
                    widget_enabled | checked(ctx.ui.widget.size == size),
                    true,
                    None,
                )?;
            }
            add(
                &widget,
                0,
                tr("Размер", "Size"),
                0,
                MFS_ENABLED,
                false,
                Some(sizes),
            )?;
            for (index, &(position, ru, en)) in POSITIONS.iter().enumerate() {
                add(
                    &positions,
                    FIRST_POSITION + index,
                    tr(ru, en),
                    0,
                    widget_enabled | checked(ctx.ui.position == position),
                    true,
                    None,
                )?;
            }
            add(
                &widget,
                0,
                tr("Положение", "Position"),
                0,
                MFS_ENABLED,
                false,
                Some(positions),
            )?;
            add(
                &widget,
                ADAPT_SIZE,
                tr("Уменьшать размер", "Allow smaller sizes"),
                0,
                widget_enabled | checked(ctx.ui.widget.adaptive_size),
                false,
                None,
            )?;
            add(
                &widget,
                ALLOW_FALLBACK,
                tr("Переходить на Minimal", "Allow Minimal fallback"),
                0,
                widget_enabled | checked(ctx.ui.widget.allow_style_fallback),
                false,
                None,
            )?;
            add(
                &root,
                0,
                tr("Виджет", "Widget"),
                0xe8a9,
                MFS_ENABLED,
                false,
                Some(widget),
            )?;
            add(
                &smart,
                COMPACT,
                tr("Компактная панель", "Compact panel"),
                0,
                enabled | checked(ctx.ui.dashboard.mode == DashboardMode::Compact),
                true,
                None,
            )?;
            add(
                &smart,
                STANDARD,
                tr("Стандартная панель", "Standard panel"),
                0,
                enabled | checked(ctx.ui.dashboard.mode == DashboardMode::Standard),
                true,
                None,
            )?;
            add(
                &root,
                0,
                "Dashboard",
                0xe9d9,
                MFS_ENABLED,
                false,
                Some(smart),
            )?;
            for (index, scheme) in ColorScheme::ALL.into_iter().enumerate() {
                add(
                    &schemes,
                    FIRST_SCHEME + index,
                    scheme.label(),
                    0,
                    enabled | checked(ctx.ui.appearance.color_scheme == scheme),
                    true,
                    None,
                )?;
            }
            add(
                &root,
                0,
                tr("Цветовая схема", "Color scheme"),
                0xe790,
                MFS_ENABLED,
                false,
                Some(schemes),
            )?;
            for (id, mode, ru, en) in [
                (MONITOR_PRIMARY, MonitorMode::Primary, "Основной", "Primary"),
                (
                    MONITOR_SELECTED,
                    MonitorMode::Selected,
                    "Выбранный",
                    "Selected",
                ),
                (MONITOR_ALL, MonitorMode::All, "Все", "All"),
            ] {
                add(
                    &monitors,
                    id,
                    tr(ru, en),
                    0,
                    enabled | checked(ctx.ui.monitors.mode == mode),
                    true,
                    None,
                )?;
            }
            add(
                &monitors,
                MONITOR_SETTINGS,
                tr("Настроить…", "Configure…"),
                0xe713,
                MFS_ENABLED | checked(ctx.ui.monitors.mode == MonitorMode::Custom),
                false,
                None,
            )?;
            add(
                &root,
                0,
                tr("Мониторы", "Monitors"),
                0xe7f4,
                MFS_ENABLED,
                false,
                Some(monitors),
            )?;
            for (id, ru, en, selected) in [
                (DND_OFF, "Выключено", "Off", ctx.dnd == DoNotDisturb::Off),
                (
                    DND_HOUR,
                    "На 1 час",
                    "For 1 hour",
                    matches!(ctx.dnd, DoNotDisturb::OneHour(_)),
                ),
                (
                    DND_FOUR_HOURS,
                    "На 4 часа",
                    "For 4 hours",
                    matches!(ctx.dnd, DoNotDisturb::FourHours(_)),
                ),
                (
                    DND_TOMORROW,
                    "До завтра",
                    "Until tomorrow",
                    matches!(ctx.dnd, DoNotDisturb::UntilTomorrow(_)),
                ),
                (
                    DND_MANUAL,
                    "До ручного включения",
                    "Until turned off",
                    ctx.dnd == DoNotDisturb::Manual,
                ),
            ] {
                add(
                    &dnd,
                    id,
                    tr(ru, en),
                    0,
                    enabled | checked(selected),
                    true,
                    None,
                )?;
            }
            add(
                &root,
                0,
                tr("Не беспокоить", "Do not disturb"),
                0xe7ed,
                MFS_ENABLED,
                false,
                Some(dnd),
            )?;
            add(
                &root,
                SETTINGS,
                tr("Настройки…", "Settings…"),
                0xe713,
                if ctx.saving {
                    MFS_DISABLED
                } else {
                    MFS_ENABLED
                },
                false,
                None,
            )?;
            add(
                &help,
                ABOUT,
                tr("О программе", "About"),
                0xe946,
                MFS_ENABLED,
                false,
                None,
            )?;
            add(
                &help,
                REPOSITORY,
                tr("Репозиторий GitHub", "GitHub repository"),
                0xe8a7,
                MFS_ENABLED,
                false,
                None,
            )?;
            add(
                &root,
                0,
                tr("Справка", "Help"),
                0xe897,
                MFS_ENABLED,
                false,
                Some(help),
            )?;
            add(&root, 0, "", 0, MFS_ENABLED, false, None)?;
            add(
                &root,
                EXIT,
                tr("Выход", "Exit"),
                0xf3b1,
                MFS_ENABLED,
                false,
                None,
            )?;
            SetMenuInfo(
                root.0,
                &MENUINFO {
                    cbSize: size_of::<MENUINFO>() as u32,
                    fMask: MIM_BACKGROUND | MIM_APPLYTOSUBMENUS,
                    hbrBack: HBRUSH(drawing.base.0.0),
                    ..Default::default()
                },
            )?;
            Ok(Self {
                owner,
                root,
                drawing,
                point: ctx.point,
            })
        }
    }

    pub fn track(&self) -> usize {
        // SAFETY: The drawing state stays live through the synchronous modal menu loop.
        // The attachment and hook target are cleared before destroying the owner window.
        unsafe {
            let hwnd = self.owner.0;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *self.drawing) as isize);
            let tracking = MouseMenu::track_native(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetForegroundWindow(hwnd);
            let command = TrackPopupMenu(
                self.root.0,
                TPM_RETURNCMD | TPM_LEFTBUTTON | TPM_BOTTOMALIGN,
                self.point.x,
                self.point.y,
                None,
                hwnd,
                None,
            )
            .0 as usize;
            drop(tracking);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            if let Ok(parent) = GetWindow(hwnd, GW_OWNER) {
                let _ = PostMessageW(Some(parent), WM_NULL, WPARAM(0), LPARAM(0));
            }
            command
        }
    }
}

impl Drawing {
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        menu: &Menu,
        id: usize,
        label: &str,
        glyph: u16,
        state: MENU_ITEM_STATE,
        radio: bool,
        child: Option<Menu>,
    ) -> Result<()> {
        let separator = label.is_empty();
        let mut label = wide(label);
        let item = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_ID | MIIM_FTYPE | MIIM_DATA | MIIM_STATE | MIIM_STRING | MIIM_SUBMENU,
            fType: MFT_OWNERDRAW
                | if separator { MFT_SEPARATOR } else { MFT_STRING }
                | if radio { MFT_RADIOCHECK } else { MFT_STRING },
            fState: state,
            wID: id as u32,
            hSubMenu: child.as_ref().map_or(HMENU::default(), |menu| menu.0),
            dwItemData: self.items.len() + 1,
            dwTypeData: PWSTR(label.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: Win32 copies the title, and the optional submenu is live through insertion.
        unsafe { InsertMenuItemW(menu.0, u32::MAX, true, &item)? };
        label.pop();
        self.items.push(Item {
            label,
            glyph,
            submenu: child.is_some(),
            separator,
            radio,
        });
        if let Some(child) = child {
            std::mem::forget(child);
        }
        Ok(())
    }

    fn item(&self, data: usize) -> Option<&Item> {
        data.checked_sub(1).and_then(|index| self.items.get(index))
    }

    fn measure(&self, hwnd: HWND, info: &mut MEASUREITEMSTRUCT) -> bool {
        let Some(item) = self.item(info.itemData) else {
            return false;
        };
        let m = &self.metrics;
        if item.separator {
            info.itemWidth = 1;
            info.itemHeight = m.separator as u32;
        } else {
            let mut extent = SIZE::default();
            // SAFETY: The live owner window supplies the DC and the font is restored before release.
            unsafe {
                let dc = GetDC(Some(hwnd));
                if !dc.is_invalid() {
                    let old = SelectObject(dc, self.body.0);
                    let _ = GetTextExtentPoint32W(dc, &item.label, &mut extent);
                    if !old.is_invalid() {
                        SelectObject(dc, old);
                    }
                    ReleaseDC(Some(hwnd), dc);
                }
                let width = (m.label_inset + extent.cx + m.end_inset).max(m.minimum);
                info.itemWidth = width
                    .saturating_sub(GetSystemMetricsForDpi(SM_CXMENUCHECK, m.dpi))
                    .max(1) as u32;
            }
            info.itemHeight = m.height as u32;
        }
        true
    }

    fn draw(&self, info: &DRAWITEMSTRUCT) -> bool {
        let Some(item) = self.item(info.itemData) else {
            return false;
        };
        let m = &self.metrics;
        let dc = info.hDC;
        let bounds = info.rcItem;
        // SAFETY: USER32 supplies the drawing DC. GDI state is restored before returning.
        unsafe {
            let saved = SaveDC(dc);
            if saved == 0 {
                return false;
            }
            FillRect(dc, &bounds, HBRUSH(self.base.0.0));
            if item.separator {
                let y = (bounds.top + bounds.bottom) / 2;
                FillRect(
                    dc,
                    &RECT {
                        left: bounds.left + m.hover_inset,
                        top: y,
                        right: bounds.right - m.hover_inset,
                        bottom: y + 1,
                    },
                    HBRUSH(self.line.0.0),
                );
            } else {
                let disabled = info.itemState.0 & (ODS_DISABLED.0 | ODS_GRAYED.0) != 0;
                let selected = !disabled && info.itemState.0 & ODS_SELECTED.0 != 0;
                if selected {
                    let shape = rounded_region(
                        RECT {
                            left: bounds.left + m.hover_inset,
                            top: bounds.top + 1,
                            right: bounds.right - m.hover_inset,
                            bottom: bounds.bottom - 1,
                        },
                        m.hover_radius,
                    );
                    if !shape.0.is_invalid() {
                        let _ = FillRgn(dc, HRGN(shape.0.0), HBRUSH(self.highlight.0.0));
                    }
                }
                SetBkMode(dc, TRANSPARENT);
                let foreground = if disabled {
                    self.colors.disabled
                } else if selected {
                    self.on_highlight.unwrap_or(self.colors.text)
                } else {
                    self.colors.text
                };
                let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
                SelectObject(dc, self.icons.0);
                let checked = info.itemState.0 & ODS_CHECKED.0 != 0;
                let glyph = if !checked {
                    item.glyph
                } else if item.radio {
                    0xe915
                } else {
                    0xe73e
                };
                if glyph != 0 {
                    let color = if checked && !disabled && !selected && self.on_highlight.is_none()
                    {
                        self.accent
                    } else {
                        foreground
                    };
                    SetTextColor(dc, colorref(color));
                    let x = bounds.left + m.icon_inset;
                    DrawTextW(
                        dc,
                        &mut [glyph],
                        &mut RECT {
                            left: x,
                            right: x + m.icon,
                            ..bounds
                        },
                        flags | DT_CENTER,
                    );
                }
                SetTextColor(dc, colorref(foreground));
                SelectObject(dc, self.body.0);
                DrawTextW(
                    dc,
                    &mut item.label.clone(),
                    &mut RECT {
                        left: bounds.left + m.label_inset,
                        right: bounds.right - m.end_inset / 2,
                        ..bounds
                    },
                    flags | DT_END_ELLIPSIS,
                );
                if item.submenu {
                    let x = bounds.right - m.end_inset;
                    SelectObject(dc, self.chevron.0);
                    DrawTextW(
                        dc,
                        &mut [0xe76c],
                        &mut RECT {
                            left: x,
                            right: bounds.right - m.hover_inset,
                            ..bounds
                        },
                        flags | DT_CENTER,
                    );
                }
            }
            let _ = RestoreDC(dc, saved);
            if item.submenu {
                // Win32 adds an unthemed submenu arrow after owner drawing; our arrow occupies that gutter.
                ExcludeClipRect(
                    dc,
                    bounds.right - m.end_inset,
                    bounds.top,
                    bounds.right,
                    bounds.bottom,
                );
            }
        }
        true
    }
}

unsafe extern "system" fn owner_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: During tracking GWLP_USERDATA points to a live immutable Drawing. USER32 supplies
    // aligned menu structures on synchronous callbacks. Other window messages stay with USER32.
    unsafe {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let drawing = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Drawing).as_ref()?;
            match msg {
                WM_MEASUREITEM if wp.0 == 0 && InSendMessageEx(None) == ISMEX_NOSEND => {
                    let ptr = lp.0 as *mut MEASUREITEMSTRUCT;
                    if !ptr.is_aligned() {
                        return None;
                    }
                    let info = ptr.as_mut()?;
                    (info.CtlType == ODT_MENU && drawing.measure(hwnd, info)).then_some(LRESULT(1))
                }
                WM_DRAWITEM if wp.0 == 0 && InSendMessageEx(None) == ISMEX_NOSEND => {
                    let ptr = lp.0 as *const DRAWITEMSTRUCT;
                    if !ptr.is_aligned() {
                        return None;
                    }
                    let info = ptr.as_ref()?;
                    (info.CtlType == ODT_MENU && drawing.draw(info)).then_some(LRESULT(1))
                }
                WM_ENTERIDLE if wp.0 == MSGF_MENU as usize => {
                    let window = HWND(lp.0 as *mut _);
                    if is_menu_window(window) {
                        let _ = DwmSetWindowAttribute(
                            window,
                            DWMWA_WINDOW_CORNER_PREFERENCE,
                            (&DWMWCP_ROUND as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
                            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
                        );
                    }
                    None
                }
                WM_CANCELMODE => {
                    let _ = EndMenu();
                    Some(LRESULT(0))
                }
                _ => None,
            }
        }));
        match result {
            Ok(Some(value)) => value,
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn widget_commands_update_only_the_selected_option() {
        let mut ui = UiConfig::default();
        assert!(widget_selection(&mut ui, TOGGLE_WIDGET));
        assert_eq!(ui.mode, Mode::Tray);
        assert!(widget_selection(&mut ui, FIRST_POSITION + 4));
        assert_eq!(ui.position, Some(WidgetPosition::Beside));
        assert!(!widget_selection(&mut ui, FIRST_POSITION + 4));
        assert!(widget_selection(&mut ui, FIRST_POSITION));
        assert_eq!(ui.position, None);
        assert!(!widget_selection(&mut ui, EXIT));
        assert!(widget_selection(&mut ui, FIRST_STYLE + 1));
        assert_eq!(ui.widget.style, WidgetStyle::DualRing);
        assert!(!widget_selection(&mut ui, FIRST_STYLE + 1));
        assert!(widget_selection(&mut ui, FIRST_SIZE));
        assert_eq!(ui.widget.size, WidgetSize::Auto);
        assert!(!widget_selection(&mut ui, FIRST_SIZE));
        assert!(widget_selection(&mut ui, ADAPT_SIZE));
        assert!(widget_selection(&mut ui, ALLOW_FALLBACK));
        assert!(!ui.widget.adaptive_size && !ui.widget.allow_style_fallback);
    }

    #[test]
    fn menu_font_uses_the_explicit_fallback_for_an_unavailable_family() {
        let (font, preferred) = resolve_font(
            ["Codex Usage Monitor nonexistent test face", "Segoe UI"],
            12,
            400,
            96,
            CLEARTYPE_QUALITY,
        )
        .unwrap();
        assert!(!preferred);
        assert_eq!(font_face(&font).as_deref(), Some("Segoe UI"));
    }

    thread_local! {
        static TRACKED_MENU: Cell<HMENU> = const { Cell::new(HMENU(std::ptr::null_mut())) };
        static ROW_HEIGHT: Cell<i32> = const { Cell::new(0) };
        static FALLBACK_CANCEL: Cell<bool> = const { Cell::new(false) };
    }

    unsafe extern "system" fn outside_click(hwnd: HWND, _: u32, timer: usize, _: u32) {
        // SAFETY: Both timers and every window used by the probe belong to the test's UI thread.
        unsafe {
            let _ = KillTimer(Some(hwnd), timer);
            let mut row = RECT::default();
            if GetMenuItemRect(None, TRACKED_MENU.get(), 0, &mut row).is_ok() {
                ROW_HEIGHT.set(row.bottom - row.top);
            }
            let outside = POINT {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN) - 8,
                y: GetSystemMetrics(SM_YVIRTUALSCREEN) - 8,
            };
            super::super::super::mouse_menu::handle_button(WM_LBUTTONDOWN, outside);
        }
    }

    unsafe extern "system" fn fallback_cancel(hwnd: HWND, _: u32, timer: usize, _: u32) {
        // SAFETY: This only ends the active native menu on the test's UI thread.
        unsafe {
            let _ = KillTimer(Some(hwnd), timer);
            FALLBACK_CANCEL.set(true);
            let _ = EndMenu();
        }
    }

    #[test]
    #[ignore = "requires the interactive Windows desktop"]
    fn installed_native_context_menu_measures_rows_and_dismisses_outside_click() {
        let tokens = Tokens::load().unwrap();
        // SAFETY: This probe creates only its own windows and timers; it injects no desktop input.
        unsafe {
            register(HINSTANCE(GetModuleHandleW(None).unwrap().0)).unwrap();
            let menu = NativeMenu::new(Context {
                owner: HWND::default(),
                point: POINT { x: 400, y: 400 },
                tokens: &tokens,
                palette: tokens.themes.dark,
                ui: &UiConfig::default(),
                dnd: DoNotDisturb::Off,
                can_save: true,
                can_change_widget: true,
                saving: false,
            })
            .unwrap();
            let dpi = menu.drawing.metrics.dpi;
            for (font, face, size, quality) in [
                (
                    &menu.drawing.body,
                    tokens.context_menu.text_family.as_str(),
                    tokens.context_menu.text_size,
                    CLEARTYPE_QUALITY,
                ),
                (
                    &menu.drawing.icons,
                    ICON_FACES[0],
                    tokens.context_menu.icon_size,
                    ANTIALIASED_QUALITY,
                ),
                (
                    &menu.drawing.chevron,
                    ICON_FACES[0],
                    tokens.context_menu.chevron_size,
                    ANTIALIASED_QUALITY,
                ),
            ] {
                assert_eq!(font_face(font).as_deref(), Some(face));
                let mut attributes = LOGFONTW::default();
                let length = size_of::<LOGFONTW>() as i32;
                assert_eq!(
                    GetObjectW(font.0, length, Some((&raw mut attributes).cast())),
                    length
                );
                assert_eq!(attributes.lfHeight, -px(size, dpi));
                assert_eq!(attributes.lfQuality, quality);
                println!("{face}: {size} DIP at {dpi} DPI, GDI quality {}", quality.0);
            }
            let widget = GetSubMenu(menu.root.0, 3);
            assert_eq!(GetMenuItemCount(Some(widget)), 7);
            assert_eq!(GetMenuItemCount(Some(GetSubMenu(widget, 2))), 5);
            assert_eq!(GetMenuItemCount(Some(GetSubMenu(widget, 3))), 4);
            assert_eq!(GetMenuItemCount(Some(GetSubMenu(widget, 4))), 5);
            let mut check = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_STATE,
                ..Default::default()
            };
            GetMenuItemInfoW(widget, TOGGLE_WIDGET as u32, false, &mut check).unwrap();
            assert_eq!(check.fState.0 & MFS_CHECKED.0, MFS_CHECKED.0);
            let smart = GetSubMenu(menu.root.0, 4);
            assert_eq!(GetMenuItemCount(Some(smart)), 2);
            GetMenuItemInfoW(smart, STANDARD as u32, false, &mut check).unwrap();
            assert_eq!(check.fState.0 & MFS_CHECKED.0, MFS_CHECKED.0);
            let schemes = GetSubMenu(menu.root.0, 5);
            assert_eq!(
                GetMenuItemCount(Some(schemes)),
                ColorScheme::ALL.len() as i32
            );
            GetMenuItemInfoW(schemes, FIRST_SCHEME as u32, false, &mut check).unwrap();
            assert_eq!(check.fState.0 & MFS_CHECKED.0, MFS_CHECKED.0);
            let monitors = GetSubMenu(menu.root.0, 6);
            assert_eq!(GetMenuItemCount(Some(monitors)), 4);
            GetMenuItemInfoW(monitors, MONITOR_PRIMARY as u32, false, &mut check).unwrap();
            assert_eq!(check.fState.0 & MFS_CHECKED.0, MFS_CHECKED.0);
            let dnd = GetSubMenu(menu.root.0, 7);
            assert_eq!(GetMenuItemCount(Some(dnd)), 5);
            GetMenuItemInfoW(dnd, DND_OFF as u32, false, &mut check).unwrap();
            assert_eq!(check.fState.0 & MFS_CHECKED.0, MFS_CHECKED.0);
            assert_eq!(GetMenuItemCount(Some(GetSubMenu(menu.root.0, 9))), 2);
            TRACKED_MENU.set(menu.root.0);
            let hwnd = menu.owner.0;
            assert_ne!(SetTimer(Some(hwnd), 1, 140, Some(outside_click)), 0);
            assert_ne!(SetTimer(Some(hwnd), 2, 1000, Some(fallback_cancel)), 0);
            assert_eq!(menu.track(), 0);
            let _ = KillTimer(Some(hwnd), 2);
            assert!(
                !FALLBACK_CANCEL.get(),
                "the outside click must end the native menu"
            );
            assert_eq!(ROW_HEIGHT.get(), menu.drawing.metrics.height);
        }
    }
}
