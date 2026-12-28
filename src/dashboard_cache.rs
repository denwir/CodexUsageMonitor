use std::time::{Duration, Instant};

const GRACE: Duration = Duration::from_secs(20);

/// The Dashboard's UI-thread resources, not the resident tray HWND or the data model.
/// Keep them warm for quick hover/reopen. The existing age tick, not another timer,
/// drops the whole value after an uninterrupted hidden interval.
pub(super) struct DashboardCache<T> {
    resource: Option<T>,
    hidden_since: Option<Instant>,
}

impl<T> DashboardCache<T> {
    pub(super) fn cold() -> Self {
        Self {
            resource: None,
            hidden_since: None,
        }
    }

    pub(super) fn get_mut(&mut self) -> Option<&mut T> {
        self.resource.as_mut()
    }

    pub(super) fn show<E>(&mut self, create: impl FnOnce() -> Result<T, E>) -> Result<(), E> {
        if self.resource.is_none() {
            self.resource = Some(create()?);
        }
        self.hidden_since = None;
        Ok(())
    }

    pub(super) fn hide(&mut self, now: Instant, release_surface: impl FnOnce(&mut T)) {
        if self.hidden_since.is_none()
            && let Some(resource) = &mut self.resource
        {
            release_surface(resource);
            self.hidden_since = Some(now);
        }
    }

    pub(super) fn release_if_idle(&mut self, now: impl FnOnce() -> Instant) {
        if self
            .hidden_since
            .is_some_and(|start| now().saturating_duration_since(start) >= GRACE)
        {
            *self = Self::cold();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    struct Tracked(Rc<Cell<u32>>);

    impl Drop for Tracked {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    #[test]
    fn hide_releases_surface_once_then_reclaims_the_resource_at_deadline() {
        let start = Instant::now();
        let drops = Rc::new(Cell::new(0));
        let mut cache = DashboardCache::cold();
        cache.show(|| Ok::<_, ()>(Tracked(drops.clone()))).unwrap();
        let surface_was_reset = Cell::new(false);
        cache.hide(start, |_| surface_was_reset.set(true));
        cache.hide(start + GRACE / 2, |_| panic!("duplicate hide"));
        assert!(surface_was_reset.get());
        cache.release_if_idle(|| start + GRACE - Duration::from_nanos(1));
        assert_eq!(drops.get(), 0);
        cache.release_if_idle(|| start + GRACE);
        assert!(cache.get_mut().is_none());
        assert_eq!(drops.get(), 1);
        cache.release_if_idle(|| panic!("cold caches must not even read the clock"));
    }

    #[test]
    fn quick_reopen_cancels_stale_expiry_and_next_hide_has_its_own_deadline() {
        let start = Instant::now();
        let mut cache = DashboardCache::cold();
        cache.show(|| Ok::<_, ()>(1)).unwrap();
        cache.hide(start, |_| {});
        cache
            .show(|| -> Result<i32, ()> { panic!("warm reopen must reuse") })
            .unwrap();
        cache.release_if_idle(|| panic!("never expire a visible renderer"));
        cache.hide(start + GRACE / 2, |_| {});
        cache.release_if_idle(|| start + GRACE);
        assert_eq!(cache.get_mut(), Some(&mut 1));
        cache.release_if_idle(|| start + GRACE * 2);
        cache.show(|| Ok::<_, ()>(2)).unwrap();
        assert_eq!(cache.get_mut(), Some(&mut 2));
    }

    #[test]
    fn failed_initialization_keeps_the_cache_cold_and_retryable() {
        let mut cache = DashboardCache::cold();
        assert_eq!(
            cache.show(|| Err::<String, _>("factory failed")),
            Err("factory failed")
        );
        cache.hide(Instant::now(), |_| panic!("no renderer to reset"));
        cache.release_if_idle(|| panic!("no idle renderer"));
        assert!(cache.get_mut().is_none());
        cache
            .show(|| Ok::<_, ()>(String::from("new locale")))
            .unwrap();
        assert_eq!(cache.get_mut().unwrap(), "new locale");
    }
}
