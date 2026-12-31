//! Explicit worker-only lazy I/O. Frozen expression evaluation has no other
//! storage or transport capability. Unvisited branches never acquire values.
use crate::{
    HostContext, RuntimeError,
    artifact::AuthorizedValue,
    artifact::access::ArtifactReader,
    failure::{FailureCode, RuntimeFailure},
    identity::ArtifactId,
};
use htlk_executable::cbor::Value;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    future::Future,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
};

pub(super) struct WorkerArtifactResolver {
    reader: ArtifactReader,
    context: HostContext,
    cache: RefCell<BTreeMap<ArtifactId, Arc<Value>>>,
}

impl WorkerArtifactResolver {
    pub fn new(reader: ArtifactReader, context: HostContext) -> Self {
        Self {
            reader,
            context,
            cache: RefCell::new(BTreeMap::new()),
        }
    }

    pub fn reset(&mut self) {
        self.cache.get_mut().clear();
    }

    pub fn read_on_worker(&self, id: ArtifactId) -> Result<Arc<Value>, RuntimeFailure> {
        if let Some(value) = self.cache.borrow().get(&id).cloned() {
            return Ok(value);
        }
        let accepted = super::step::proposed(&self.reader, &self.context, id)
            .unwrap_or_else(|| read_on_worker(&self.reader, &self.context, id))
            .map_err(|error| {
                RuntimeFailure::new(if error.code() == FailureCode::Input {
                    FailureCode::Digest
                } else {
                    error.code()
                })
            })?;
        let value = Arc::new(accepted.value);
        self.cache.borrow_mut().insert(id, value.clone());
        Ok(value)
    }
}

// Only the independent store worker can complete this read. The evaluating
// thread must never wait here for its own reactor, timer or scheduler.
fn read_on_worker(
    reader: &ArtifactReader,
    context: &HostContext,
    id: ArtifactId,
) -> Result<AuthorizedValue, RuntimeError> {
    struct Thread(std::thread::Thread);
    impl Wake for Thread {
        fn wake(self: Arc<Self>) {
            self.0.unpark()
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark()
        }
    }
    let waker = Waker::from(Arc::new(Thread(std::thread::current())));
    let mut task = Context::from_waker(&waker);
    // Tokio channels can defer a wake until the current task yields when its
    // cooperative budget runs out. This synchronous bridge parks that very
    // thread, so the deferred wake would never run. Exempt just this bounded
    // read from cooperative scheduling. Store and execution limits still apply.
    let read = tokio::task::coop::unconstrained(reader.read(context, id));
    let mut future = std::pin::pin!(read);
    loop {
        match future.as_mut().poll(&mut task) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park(),
        }
    }
}
