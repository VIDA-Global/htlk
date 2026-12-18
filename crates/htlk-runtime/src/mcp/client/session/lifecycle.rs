//! Fence session generations before opening a durable epoch. Track every wire through cleanup.
use super::*;
#[cfg(all(test, feature = "sqlite"))]
mod tests;
use crate::store::McpStoredSession;
impl Supervisor {
    pub(super) async fn open(&self, request: Opening) -> Result<Arc<Wire>, RuntimeFailure> {
        let Opening {
            owner,
            server,
            limits,
            lifetime,
            ..
        } = &request;
        let stop = &self.stop;
        if lifetime.is_cancelled() || stop.is_cancelled() {
            return Err(fail(FailureCode::Cancelled));
        }
        let key = (
            owner.key(),
            owner.generation(),
            server
                .digest(limits)
                .map_err(FailureCode::McpIdentity.redact())?,
        );
        let (entry, created) = self.entry(key, &request)?;
        let SessionEntry {
            slot, stop: token, ..
        } = entry.clone();
        if created {
            self.watch(key, entry);
        }
        let result = slot
            .get_or_init(|| self.initialize(request, key.2, token.clone()))
            .await
            .clone();
        if token.is_cancelled() && result.is_ok() {
            return Err(fail(FailureCode::Cancelled));
        }
        result
    }
    fn entry(
        &self,
        key: SessionKey,
        request: &Opening,
    ) -> Result<(SessionEntry, bool), RuntimeFailure> {
        let Opening {
            owner, lifetime, ..
        } = request;
        let mut registry = self
            .registry
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        registry.fence(owner, self.config.limits.owner_identities)?;
        // Active-run failure is sticky even after transport cleanup. Once its
        // original lifetime ends, only the small non-evicting fence remains.
        registry.sessions.retain(|_, entry| {
            !entry.lifetime.is_cancelled() && (entry.run_owned || !entry.stop.is_cancelled())
        });
        if !registry.sessions.contains_key(&key)
            && registry.sessions.len() >= self.config.limits.pending_requests
        {
            return Err(fail(FailureCode::McpTransport));
        }
        let created = !registry.sessions.contains_key(&key);
        let entry = registry
            .sessions
            .entry(key)
            .or_insert_with(|| {
                let mut token = McpCancellation::linked(&self.stop);
                token.parents.push(lifetime.state.clone());
                token.parents.extend(lifetime.parents.iter().cloned());
                SessionEntry {
                    slot: Arc::new(tokio::sync::OnceCell::new()),
                    stop: Arc::new(token),
                    lifetime: lifetime.clone(),
                    run_owned: matches!(owner.scope(), McpOwnerScope::Run(_)),
                }
            })
            .clone();
        Ok((entry, created))
    }
    fn watch(&self, key: SessionKey, entry: SessionEntry) {
        let registry = self.registry.clone();
        let shutdown = self.stop.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = shutdown.cancelled() => {},
                _ = entry.lifetime.cancelled() => {},
                _ = entry.stop.cancelled(), if !entry.run_owned => {},
            }
            if let Ok(mut registry) = registry.lock()
                && registry
                    .sessions
                    .get(&key)
                    .is_some_and(|current| Arc::ptr_eq(&current.slot, &entry.slot))
            {
                registry.sessions.remove(&key);
            }
        });
    }
    async fn initialize(
        &self,
        request: Opening,
        digest: Digest,
        token: Arc<McpCancellation>,
    ) -> Result<Arc<Wire>, RuntimeFailure> {
        let owner = request.owner.clone();
        let stored_session = self.epoch(&owner, digest).await?;
        let started = self.start(request, token, stored_session.clone());
        let wire = match started {
            Ok(wire) => wire,
            Err(error) => {
                if let (Some(persistence), Some(session)) =
                    (&self.config.persistence, stored_session)
                    && let Ok(now) = persistence.clock.now_ms()
                {
                    let _ = persistence
                        .store
                        .close_mcp_epoch(&owner, session.id, now)
                        .await;
                }
                return Err(error);
            }
        };
        self.track(&wire);
        match wire.initialize().await {
            Ok(()) => Ok(wire),
            Err(error) => {
                wire.close().await;
                Err(error)
            }
        }
    }
    async fn epoch(
        &self,
        owner: &McpOwner,
        digest: Digest,
    ) -> Result<Option<McpStoredSession>, RuntimeFailure> {
        let Some(persistence) = &self.config.persistence else {
            return Ok(None);
        };
        persistence
            .store
            .open_mcp_epoch(owner, digest, persistence.clock.now_ms()?)
            .await
            .map(Some)
            .map_err(RuntimeFailure::from_store)
    }
    fn start(
        &self,
        request: Opening,
        token: Arc<McpCancellation>,
        stored_session: Option<McpStoredSession>,
    ) -> Result<Arc<Wire>, RuntimeFailure> {
        let epoch = stored_session.as_ref().map_or_else(
            || self.epochs.fetch_add(1, Ordering::Relaxed),
            |session| session.epoch,
        );
        let mut registry = self
            .registry
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        // A shutdown can occur while the durable epoch is being opened.
        // Start and register the wire without suspending after this check.
        if token.is_cancelled() {
            return Err(fail(FailureCode::Cancelled));
        }
        registry.wires.retain(|wire| !*wire.closed.borrow());
        if registry.wires.len() >= self.config.limits.pending_requests {
            return Err(fail(FailureCode::McpTransport));
        }
        let wire = Wire::start(self, request, epoch, token, stored_session)?;
        registry.wires.push(wire.clone());
        Ok(wire)
    }
    fn track(&self, wire: &Arc<Wire>) {
        let cleanup_registry = self.registry.clone();
        let tracked = wire.clone();
        tokio::spawn(async move {
            let mut closed = tracked.closed.subscribe();
            if closed.wait_for(|done| *done).await.is_ok()
                && let Ok(mut registry) = cleanup_registry.lock()
            {
                registry.wires.retain(|wire| !Arc::ptr_eq(wire, &tracked));
            }
        });
    }
}
impl RegistryState {
    fn fence(&mut self, owner: &McpOwner, maximum: usize) -> Result<(), RuntimeFailure> {
        if self
            .generations
            .get(&owner.key())
            .is_some_and(|generation| *generation > owner.generation())
        {
            return Err(fail(FailureCode::Fenced));
        }
        if !self.generations.contains_key(&owner.key()) && self.generations.len() >= maximum {
            return Err(fail(FailureCode::Budget));
        }
        self.generations.insert(owner.key(), owner.generation());
        for ((id, generation, _), entry) in &self.sessions {
            if *id == owner.key() && *generation < owner.generation() {
                entry.stop.cancel();
                if entry.run_owned {
                    entry.lifetime.cancel();
                }
            }
        }
        Ok(())
    }
}
