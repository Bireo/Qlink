//! Interactive and bulk connections for the same viewer share a live budget.
//! An idle registry must never keep the budget or a previous queue alive.
use qlink_media::link_coordinator::{LinkCoordinator, RouteBudgetKind};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak},
};

type Budget = Arc<Mutex<LinkCoordinator>>;
type Registry = Mutex<BTreeMap<String, Weak<Mutex<LinkCoordinator>>>>;

pub(super) fn for_viewer(id: &str, route: RouteBudgetKind, kbps: u32) -> Budget {
    static REGISTRY: Registry = Mutex::new(BTreeMap::new());
    acquire(&REGISTRY, id, route, kbps)
}

fn acquire(registry: &Registry, id: &str, route: RouteBudgetKind, kbps: u32) -> Budget {
    let mut entries = registry.lock().unwrap_or_else(|e| e.into_inner());
    entries.retain(|_, budget| budget.strong_count() != 0);
    if let Some(active) = entries.get(id).and_then(Weak::upgrade) {
        drop(entries);
        if let Ok(mut coord) = active.lock() {
            coord.set_route(route);
        }
        return active;
    }
    let entry = Arc::new(Mutex::new(LinkCoordinator::new(route, kbps)));
    entries.insert(id.to_owned(), Arc::downgrade(&entry));
    entry
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn live_bulk_and_media_share_but_reconnect_gets_a_clean_budget() {
        let registry = Registry::default();
        let open = || acquire(&registry, "viewer-a", RouteBudgetKind::DirectP2p, 24000);
        let media = open();
        let bulk = open();
        let now = Instant::now();
        assert!(Arc::ptr_eq(&bulk, &media));
        let other = acquire(&registry, "viewer-b", RouteBudgetKind::LanDirect, 120000);
        assert!(!Arc::ptr_eq(&other, &media));
        media.lock().unwrap().update(24000, 12000, 250., now);
        assert!(bulk.lock().unwrap().snapshot(now).bulk_paused);
        assert!(!other.lock().unwrap().snapshot(now).bulk_paused);
        let old = Arc::downgrade(&media);
        drop(media);
        assert!(old.upgrade().is_some());
        drop(bulk);
        assert!(old.upgrade().is_none());
        let fresh = open();
        let mut coord = fresh.lock().unwrap();
        assert!(!coord.snapshot(now).bulk_paused);
        assert_eq!(coord.bulk_pace_delay(4096, now), Duration::ZERO);
    }

    #[test]
    fn retired_viewer_ids_are_pruned_without_evicting_live_sessions() {
        let registry = Registry::default();
        let live = acquire(&registry, "active", RouteBudgetKind::LanDirect, 120000);
        for i in 0..1024 {
            let short = acquire(
                &registry,
                &format!("viewer-{i}"),
                RouteBudgetKind::DirectP2p,
                24000,
            );
            assert_eq!(registry.lock().unwrap().len(), 2);
            drop(short);
        }
        let same = acquire(&registry, "active", RouteBudgetKind::LanDirect, 120000);
        assert!(Arc::ptr_eq(&live, &same));
        assert_eq!(registry.lock().unwrap().len(), 1);
    }
}
