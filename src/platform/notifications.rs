use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::{
    config::{DoNotDisturb, Locale},
    domain::{
        clock::{Clock, SystemClock},
        notifications::{Event, Level, Notice},
        state::{Connection, Freshness},
        usage::WindowKind,
    },
    history::Delivery,
};

use super::{
    App,
    popup::{local, local_time},
    usage_view,
};

pub(super) fn time_fields(now: SystemTime) -> (u64, u32, Option<u16>) {
    let seconds = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs());
    let Some(time) = local_time(now) else {
        return (seconds, 0, None);
    };
    let date = u32::from(time.wYear) * 10_000 + u32::from(time.wMonth) * 100 + u32::from(time.wDay);
    (seconds, date, Some(time.wHour * 60 + time.wMinute))
}

impl App {
    fn notifications_allowed(&self, now: SystemTime) -> bool {
        if !self.config.general.notifications {
            return false;
        }
        let (seconds, date, minute) = time_fields(now);
        let policy = &self.config.notifications;
        policy.dnd.effective(seconds, date) == DoNotDisturb::Off
            && (!policy.quiet_hours.enabled
                || minute.is_some_and(|minute| !policy.quiet_hours.contains(minute)))
    }

    pub(super) fn observe_limit_notifications(&mut self) {
        if self.update.state.connection() != Connection::Online {
            return;
        }
        let now = SystemClock.now();
        let enabled = self.notifications_allowed(now.utc);
        if self.notification_scope != self.update.notification_scope {
            self.notification_scope = self.update.notification_scope.clone();
            self.crossings.rebase();
            self.smart_alerts.forget_usage();
        }
        let view = usage_view(&self.update, &self.config.provider, now.monotonic);
        let Some(snapshot) = view.snapshot.filter(|_| view.freshness == Freshness::Fresh) else {
            return;
        };
        let rules = self.config.notifications.smart;
        let mut notices = self.smart_alerts.limits(snapshot, rules);
        let has_scope = self.notification_scope.is_some();
        for alert in self
            .crossings
            .observe(snapshot, self.thresholds, enabled)
            .into_iter()
            .flatten()
        {
            if has_scope
                && notices.iter().any(|notice| {
                    notice.event == Event::Exhausted && notice.window == Some(alert.kind)
                })
            {
                continue;
            }
            notices.push(Notice {
                event: match alert.level {
                    Level::Warning => Event::Warning,
                    Level::Critical => Event::Critical,
                },
                window: Some(alert.kind),
                reset: snapshot
                    .window(alert.kind)
                    .and_then(|window| window.reset_at_utc),
                remaining: Some(alert.remaining),
            });
        }
        self.dispatch_notices(notices, self.update.confirmed_at, now.utc);
    }

    pub(super) fn observe_connection_notifications(&mut self) {
        let now = SystemClock.now();
        if let Some(notice) = self.smart_alerts.connection(
            now.monotonic,
            self.update.state.connection(),
            self.config.notifications.smart,
        ) {
            self.dispatch_notices([notice], None, now.utc);
        }
    }

    pub(super) fn observe_smart_analytics(&mut self) {
        if self.update.state.connection() != Connection::Online {
            return;
        }
        let Some(data) = self.current_analytics() else {
            return;
        };
        let now = SystemClock.now();
        let view = usage_view(&self.update, &self.config.provider, now.monotonic);
        let Some(snapshot) = view.snapshot else {
            return;
        };
        let notices = self.smart_alerts.analytics(
            snapshot,
            &data.windows,
            data.observed_at,
            self.config.notifications.smart,
        );
        self.dispatch_notices(notices, Some(data.observed_at), now.utc);
    }

    fn dispatch_notices(
        &self,
        notices: impl IntoIterator<Item = Notice>,
        observation: Option<Instant>,
        at: SystemTime,
    ) {
        if !self.notifications_allowed(at) {
            return;
        }
        for notice in notices {
            let legacy = matches!(notice.event, Event::Warning | Event::Critical);
            match (&self.history, &self.notification_scope) {
                (Some(history), Some(scope))
                    if match history.status() {
                        crate::history::Status::Unavailable => false,
                        crate::history::Status::ClearPending => !legacy,
                        _ => true,
                    } =>
                {
                    history.reserve(Delivery {
                        notice,
                        scope: scope.clone(),
                        at,
                        observation,
                    });
                }
                _ if legacy => self
                    .tray
                    .notify("Codex Usage", &message(&self.locale, notice)),
                _ => {}
            }
        }
    }

    pub(super) fn show_reserved_notifications(&self) {
        let Some(history) = &self.history else { return };
        let now = SystemClock.now();
        let allowed = self.notifications_allowed(now.utc);
        for delivery in history.take_deliveries() {
            if !allowed
                || self.notification_scope.as_ref() != Some(&delivery.scope)
                || !delivery
                    .notice
                    .event
                    .enabled(self.config.notifications.smart)
            {
                continue;
            }
            let connection = self.update.state.connection();
            let current = if let Some(observation) = delivery.observation {
                self.update.confirmed_at == Some(observation)
                    && delivery.notice.reset.is_none_or(|reset| reset > now.utc)
                    && now
                        .monotonic
                        .saturating_duration_since(observation)
                        .as_secs()
                        < self.config.provider.stale_seconds
                    && matches!(connection, Connection::Online | Connection::Refreshing)
            } else {
                match delivery.notice.event {
                    Event::ConnectionLost => matches!(
                        connection,
                        Connection::Offline | Connection::Unauthorized | Connection::Unsupported
                    ),
                    Event::ConnectionRestored => connection == Connection::Online,
                    _ => false,
                }
            };
            if current {
                self.tray
                    .notify("Codex Usage", &message(&self.locale, delivery.notice));
            }
        }
    }
}

fn message(locale: &Locale, notice: Notice) -> String {
    let window = match notice.window {
        Some(WindowKind::FiveHours) => "5H",
        Some(WindowKind::SevenDays) => "7D",
        None => "",
    };
    let remaining = notice
        .remaining
        .map(|value| value.to_string())
        .unwrap_or_default();
    let tr = |ru, en| local(locale, ru, en);
    match notice.event {
        Event::Warning => format!("{} · {window} {remaining}", tr("Предупреждение", "Warning")),
        Event::Critical => format!(
            "{} · {window} {remaining}",
            tr("Критический остаток", "Critical remaining")
        ),
        Event::Exhausted => format!("{window} · {}", tr("Лимит исчерпан", "Limit exhausted")),
        Event::Reset => format!(
            "{window} · {} {remaining}",
            tr("Лимит восстановлен. Доступно", "Limit reset. Available")
        ),
        Event::ForecastRisk {
            minutes,
            reset_minutes,
        } => match locale {
            Locale::Russian => format!(
                "Лимит {window} может закончиться через {minutes} мин. До сброса {reset_minutes} мин."
            ),
            Locale::English => {
                format!("{window} may run out in {minutes} min. Reset is in {reset_minutes} min.")
            }
        },
        Event::HighPace(ratio) => format!(
            "{window} · {} {:.1}×",
            tr("Высокий темп расхода", "High usage pace"),
            ratio
        ),
        Event::Spike(rate) => format!(
            "{window} · {} {:.1}{}",
            tr("Расход вырос до", "Usage rose to"),
            rate,
            tr("%/ч", "%/h")
        ),
        Event::ConnectionLost => tr(
            "Нет связи с Codex 5 минут",
            "Codex has been offline for 5 minutes",
        )
        .into(),
        Event::ConnectionRestored => {
            tr("Связь с Codex восстановлена", "Codex connection restored").into()
        }
    }
}
