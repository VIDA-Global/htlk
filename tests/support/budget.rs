use htlk::runtime::{
    HostContext, Runtime,
    execution::{ProcessingBudget, ProcessingGrant},
    failure::{FailureCode, RuntimeFailure},
    identity::RunId,
    mcp::McpFuture,
    store::RunLease,
};
use std::{
    sync::atomic::{AtomicBool, AtomicI64, Ordering},
    time::Duration,
};

#[derive(Default)]
pub struct Budget {
    suspended: AtomicBool,
    granted: AtomicI64,
    settled: AtomicI64,
    pub refused: AtomicI64,
}

impl Budget {
    pub async fn suspend(
        &self,
        runtime: &Runtime,
        caller: &HostContext,
        run: &RunId,
        retained: bool,
    ) -> i64 {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let view = runtime.inspect_run(caller, run).await.unwrap();
            if view.blocked
                && view.header.owner.is_some() == retained
                && self.granted.load(Ordering::SeqCst) == self.settled.load(Ordering::SeqCst)
            {
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "not blocked: {:?}",
                view.header
            );
            actix::clock::sleep(Duration::from_millis(2)).await;
        }
        let grants = self.granted.load(Ordering::SeqCst);
        assert!(grants > 0);
        self.assert_idle(grants);
        self.set_suspended(true);
        grants
    }

    pub fn settled_grants(&self) -> i64 {
        let grants = self.granted.load(Ordering::SeqCst);
        self.assert_idle(grants);
        grants
    }

    pub fn set_suspended(&self, suspended: bool) {
        self.suspended.store(suspended, Ordering::SeqCst);
    }

    pub fn assert_idle(&self, grants: i64) {
        assert_eq!(self.granted.load(Ordering::SeqCst), grants);
        assert_eq!(self.settled.load(Ordering::SeqCst), grants);
    }
}

impl ProcessingBudget for Budget {
    fn reserve<'a>(&'a self, _: &'a RunLease) -> McpFuture<'a, Option<ProcessingGrant>> {
        Box::pin(async {
            if self.suspended.load(Ordering::SeqCst) {
                self.refused.fetch_add(1, Ordering::SeqCst);
                return Err(RuntimeFailure::new(FailureCode::Policy));
            }
            Ok(Some(ProcessingGrant {
                id: self.granted.fetch_add(1, Ordering::SeqCst),
                allowance: Duration::from_secs(5),
            }))
        })
    }

    fn settle<'a>(
        &'a self,
        _: &'a RunLease,
        grant: ProcessingGrant,
        _: Duration,
    ) -> McpFuture<'a, ()> {
        Box::pin(async move {
            assert_eq!(self.settled.fetch_add(1, Ordering::SeqCst), grant.id);
            Ok(())
        })
    }
}
