//! A single lazy lookup per connection attempt. Polling another branch of
//! select! never discards its in-flight resolution. No task outlives the race.
use std::{future::Future, net::SocketAddr, pin::Pin};

pub(super) struct Lookup<F> {
    future: Pin<Box<F>>,
    result: Option<Vec<SocketAddr>>,
}

impl<F: Future<Output = Vec<SocketAddr>>> Lookup<F> {
    pub(super) fn new(future: F) -> Self {
        Self {
            future: Box::pin(future),
            result: None,
        }
    }

    pub(super) async fn addresses(&mut self) -> &[SocketAddr] {
        if self.result.is_none() {
            self.result = Some(self.future.as_mut().await);
        }
        self.result.as_deref().unwrap_or_default()
    }

    pub(super) async fn best(&mut self, spec: &str) -> Option<SocketAddr> {
        // Keep the prior on-demand retry after a failed background lookup,
        // e.g. when a mobile interface did not yet have DNS at dial time.
        if self.result.as_ref().is_some_and(Vec::is_empty) {
            return super::resolve_relay_addr(spec).await;
        }
        super::select_best_relay_addr(self.addresses().await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    const LOCAL: &str = "127.0.0.1:3479";

    #[tokio::test]
    async fn a_pending_name_cannot_hold_back_an_immediately_ready_direct_path() {
        let calls = AtomicUsize::new(0);
        let (tx, rx) = tokio::sync::oneshot::channel::<Vec<SocketAddr>>();
        let mut lookup = Lookup::new(async {
            calls.fetch_add(1, Ordering::Relaxed);
            rx.await.unwrap()
        });
        for _ in 0..10 {
            tokio::select! {
                biased;
                _ = lookup.addresses()=>panic!("DNS has no answer"),
                _ = std::future::ready(())=>{}
            }
        }
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        drop(lookup);
        assert!(
            tx.send(vec![]).is_err(),
            "no detached consumer after direct success"
        );
    }

    #[tokio::test]
    async fn fallback_joins_the_original_query_and_reuses_its_success() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut lookup = Lookup::new(async { rx.await.unwrap() });
        tokio::select! {
            biased;
            _ = lookup.addresses()=>panic!("DNS has no answer yet"),
            _ = std::future::ready(())=>{}
        }
        let addr = LOCAL.parse().unwrap();
        tx.send(vec![addr]).unwrap();
        assert_eq!(lookup.best("").await, Some(addr));
        assert_eq!(lookup.best("").await, Some(addr));
        assert_eq!(lookup.addresses().await, &[addr]);
    }

    #[tokio::test]
    async fn disabled_preparation_is_lazy_and_does_not_touch_a_name() {
        let mut lookup = Lookup::new(async { panic!("disabled lookup was polled") });
        tokio::select! {
            _=lookup.addresses(), if false=>panic!("disabled"),
            _=std::future::ready(())=>{}
        }
        assert!(lookup.result.is_none());
    }

    #[tokio::test]
    async fn early_failure_does_not_suppress_normal_on_demand_retry() {
        let mut lookup = Lookup::new(async { Vec::new() });
        assert!(lookup.addresses().await.is_empty());
        assert_eq!(lookup.best(LOCAL).await, Some(LOCAL.parse().unwrap()));
    }
}
