use super::{super::monitor_manager::MonitorInfo, *};
use crate::config::{MonitorConfig, MonitorMode, MonitorOverride, MonitorPosition};

pub(super) const MODE: usize = 2300;
pub(super) const SELECTED: usize = 2301;
pub(super) const TARGET: usize = 2302;
pub(super) const STATUS: usize = 2303;
pub(super) const ENABLED: usize = 2304;
pub(super) const STYLE: usize = 2305;
pub(super) const SIZE: usize = 2306;
pub(super) const POSITION: usize = 2307;
pub(super) const ADAPT: usize = 2308;
pub(super) const FALLBACK: usize = 2309;

pub(super) const MODES: [MonitorMode; 4] = [
    MonitorMode::Primary,
    MonitorMode::Selected,
    MonitorMode::All,
    MonitorMode::Custom,
];
const POSITIONS: [MonitorPosition; 5] = [
    MonitorPosition::Auto,
    MonitorPosition::Left,
    MonitorPosition::Right,
    MonitorPosition::Before,
    MonitorPosition::Beside,
];

pub(super) struct Editor {
    form: HWND,
    locale: Locale,
    config: MonitorConfig,
    detected: Option<Vec<MonitorInfo>>,
    keys: Vec<String>,
    editing: Option<String>,
}

impl Editor {
    pub fn new(form: HWND, config: MonitorConfig, locale: Locale) -> Self {
        Self {
            form,
            locale,
            config,
            detected: None,
            keys: Vec::new(),
            editing: None,
        }
    }

    pub fn read(&self) -> MonitorConfig {
        self.config.clone()
    }

    pub fn reset(&mut self) {
        self.config = MonitorConfig::default();
        self.rebuild();
    }

    pub fn update(&mut self, monitors: Option<Vec<MonitorInfo>>) {
        if self.detected != monitors || self.keys.is_empty() {
            self.detected = monitors;
            self.rebuild();
        }
    }

    fn hwnd(&self, id: usize) -> Option<HWND> {
        // SAFETY: The editor is attached to the live settings form on the UI thread.
        unsafe { GetDlgItem(Some(self.form), id as i32).ok() }
    }

    fn choice(&self, id: usize) -> usize {
        self.hwnd(id)
            .and_then(|hwnd| {
                // SAFETY: All choice IDs belong to native combo controls on this thread.
                usize::try_from(unsafe { SendMessageW(hwnd, CB_GETCURSEL, None, None).0 }).ok()
            })
            .unwrap_or_default()
    }

    fn checked(&self) -> bool {
        // SAFETY: ENABLED belongs to the editor's native checkbox.
        self.hwnd(ENABLED)
            .is_some_and(|hwnd| unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None).0 == 1 })
    }

    fn write(&self, id: usize, value: Value) {
        if let Some(hwnd) = self.hwnd(id) {
            value.write(hwnd);
        }
    }

    fn rebuild(&mut self) {
        use std::collections::BTreeMap;
        let t = |ru, en| local(&self.locale, ru, en);
        let mut options = BTreeMap::new();
        for monitor in self.detected.iter().flatten() {
            let display = &monitor.display;
            if let Some(id) = &display.id {
                let role = if display.primary {
                    t("основной", "primary")
                } else {
                    t("дополнительный", "secondary")
                };
                let dpi = monitor.dpi.map_or_else(
                    || t("панель не подтверждена", "taskbar unverified").to_owned(),
                    |dpi| format!("{}%", dpi * 100 / 96),
                );
                options.insert(id.clone(), format!("{} · {role} · {dpi}", display.label));
            }
        }
        for id in self
            .config
            .overrides
            .keys()
            .chain(self.config.selected.iter())
        {
            options.entry(id.clone()).or_insert_with(|| {
                let code = id.chars().take(8).collect::<String>();
                format!(
                    "{} · {code}",
                    if self.detected.is_some() {
                        t("Отключённый монитор", "Disconnected monitor")
                    } else {
                        t("Сохранённый монитор", "Saved monitor")
                    }
                )
            });
        }
        self.keys = options.keys().cloned().collect();
        self.editing = self
            .editing
            .take()
            .filter(|id| options.contains_key(id))
            .or_else(|| self.keys.first().cloned());
        let index = |id: Option<&String>| self.keys.iter().position(|key| Some(key) == id);
        for (control, first, selected) in [
            (
                SELECTED,
                Some(if self.detected.is_none() {
                    self.no_scan_label()
                } else {
                    t("Выберите монитор", "Choose a monitor")
                }),
                index(self.config.selected.as_ref()).map_or(0, |i| i + 1),
            ),
            (
                TARGET,
                self.keys.is_empty().then(|| {
                    if self.detected.is_none() {
                        self.no_scan_label()
                    } else {
                        t("Нет доступных мониторов", "No identified monitors")
                    }
                }),
                index(self.editing.as_ref()).unwrap_or_default(),
            ),
        ] {
            if let Some(hwnd) = self.hwnd(control) {
                // SAFETY: The combo copies each label synchronously during CB_ADDSTRING.
                unsafe {
                    SendMessageW(hwnd, CB_RESETCONTENT, None, None);
                    for label in first
                        .into_iter()
                        .chain(options.values().map(String::as_str))
                    {
                        let label = wide(label);
                        SendMessageW(
                            hwnd,
                            CB_ADDSTRING,
                            None,
                            Some(LPARAM(label.as_ptr() as isize)),
                        );
                    }
                }
                self.write(control, Value::Choice(Vec::new(), selected));
            }
        }
        self.write(
            MODE,
            Value::Choice(
                Vec::new(),
                MODES
                    .iter()
                    .position(|mode| *mode == self.config.mode)
                    .unwrap_or_default(),
            ),
        );
        self.load_rule();
        self.status();
    }

    fn no_scan_label(&self) -> &'static str {
        local(
            &self.locale,
            "Список мониторов ещё не получен",
            "Monitor list not available yet",
        )
    }

    fn status(&self) {
        let t = |ru, en| local(&self.locale, ru, en);
        let label = match self.config.mode {
            _ if self.detected.is_none() => self.no_scan_label(),
            MonitorMode::Primary => t(
                "Виджет на основной панели задач",
                "Widget on the primary taskbar",
            ),
            MonitorMode::All => t(
                "Виджет на подтверждённых панелях задач",
                "Widget on verified taskbars",
            ),
            MonitorMode::Custom => t(
                "Параметры выбранного монитора",
                "Settings for the monitor below",
            ),
            MonitorMode::Selected
                if self.config.selected.as_ref().is_some_and(|selected| {
                    self.detected
                        .iter()
                        .flatten()
                        .any(|monitor| monitor.display.id.as_ref() == Some(selected))
                }) =>
            {
                t(
                    "Виджет на выбранном мониторе",
                    "Widget on the selected monitor",
                )
            }
            MonitorMode::Selected => t(
                "Монитор недоступен. Доступ через трей.",
                "Selected monitor unavailable. Use the tray icon.",
            ),
        };
        let ambiguous = self
            .detected
            .iter()
            .flatten()
            .filter(|monitor| monitor.display.id.is_none())
            .count();
        let text = if ambiguous > 0 {
            format!(
                "{}\n{} {}",
                label,
                t("Без уникального ID:", "Without a unique ID:"),
                ambiguous
            )
        } else {
            label.to_owned()
        };
        if let Some(hwnd) = self.hwnd(STATUS) {
            let text = wide(&text);
            // SAFETY: The label copies the string before returning.
            unsafe {
                let _ = SetWindowTextW(hwnd, PCWSTR(text.as_ptr()));
            }
        }
    }

    fn load_rule(&self) {
        let rule = self
            .editing
            .as_ref()
            .and_then(|id| self.config.overrides.get(id))
            .cloned()
            .unwrap_or_default();
        let style = rule
            .style
            .and_then(|style| STYLES.iter().position(|value| *value == style));
        let size = rule
            .size
            .and_then(|size| SIZES.iter().position(|value| *value == size));
        let position = rule
            .position
            .and_then(|position| POSITIONS.iter().position(|value| *value == position));
        for (id, index) in [
            (STYLE, style.map_or(0, |i| i + 1)),
            (SIZE, size.map_or(0, |i| i + 1)),
            (POSITION, position.map_or(0, |i| i + 1)),
            (ADAPT, flag_index(rule.adaptive_size)),
            (FALLBACK, flag_index(rule.allow_style_fallback)),
        ] {
            self.write(id, Value::Choice(Vec::new(), index));
        }
        self.write(ENABLED, Value::Check(rule.enabled));
        use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
        let editing = self.config.mode == MonitorMode::Custom && self.editing.is_some();
        for (id, enabled) in [
            (SELECTED, self.config.mode == MonitorMode::Selected),
            (TARGET, editing),
            (ENABLED, editing),
            (STYLE, editing),
            (SIZE, editing),
            (POSITION, editing),
            (ADAPT, editing),
            (FALLBACK, editing),
        ] {
            if let Some(hwnd) = self.hwnd(id) {
                // SAFETY: EnableWindow updates only a control owned by this UI thread.
                unsafe {
                    let _ = EnableWindow(hwnd, enabled);
                }
            }
        }
    }

    pub fn command(&mut self, id: usize) {
        match id {
            MODE => {
                self.config.mode = MODES[self.choice(MODE).min(MODES.len() - 1)];
                self.load_rule();
            }
            SELECTED => self.config.selected = selected(&self.keys, self.choice(SELECTED)).cloned(),
            TARGET => {
                self.editing = self.keys.get(self.choice(TARGET)).cloned();
                self.load_rule();
            }
            ENABLED | STYLE | SIZE | POSITION | ADAPT | FALLBACK => {
                if let Some(target) = self.editing.clone() {
                    let rule = MonitorOverride {
                        enabled: self.checked(),
                        style: selected(&STYLES, self.choice(STYLE)).copied(),
                        size: selected(&SIZES, self.choice(SIZE)).copied(),
                        position: selected(&POSITIONS, self.choice(POSITION)).copied(),
                        adaptive_size: flag_value(self.choice(ADAPT)),
                        allow_style_fallback: flag_value(self.choice(FALLBACK)),
                    };
                    if rule == MonitorOverride::default() {
                        self.config.overrides.remove(&target);
                    } else {
                        self.config.overrides.insert(target, rule);
                    }
                }
            }
            _ => return,
        }
        self.status();
    }
}

fn selected<T>(options: &[T], choice: usize) -> Option<&T> {
    options.get(choice.checked_sub(1)?)
}

fn flag_index(flag: Option<bool>) -> usize {
    flag.map_or(0, |enabled| if enabled { 1 } else { 2 })
}

fn flag_value(index: usize) -> Option<bool> {
    match index {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}
