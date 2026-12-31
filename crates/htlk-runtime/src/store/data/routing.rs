//! An assignment is permanent routing metadata. Only a local host receipt
//! can answer whether work was accepted or the arguments conflict.
use super::*;
use crate::store::runs::HostRequest;

struct Scope {
    address: String,
    bytes: Vec<u8>,
}

impl Scope {
    fn new(principal: &str, target: &str, key: &str, limits: &Limits) -> Result<Self, StoreError> {
        if key.is_empty() || key.len() > limits.max_document_bytes {
            return Err(StoreError::Invalid);
        }
        let fields = [principal, "start_run", target, key].map(|s| Value::Text(s.to_owned()));
        let bytes =
            cbor::encode(&Value::Array(fields.into()), limits).map_err(StoreError::invalid)?;
        let address = htlk_executable::digest::hash_bytes(&bytes).to_string();
        Ok(Self { address, bytes })
    }

    fn lookup(&self, db: &db::Connection) -> Result<Option<String>, StoreError> {
        let row = db
            .query_row(
                "SELECT scope,owner FROM start_assignments WHERE address=?1",
                [&self.address],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((bytes, owner)) = row else {
            return Ok(None);
        };
        if bytes != self.bytes || !valid_namespace(&owner) {
            return Err(StoreError::Corrupt);
        }
        Ok(Some(owner))
    }
}

impl DataStore {
    /// Look up a start's routing assignment for a trusted host. Authenticate
    /// first. A returned owner is not an acceptance receipt; retry the original
    /// request there under current policy, even after a lost acknowledgment.
    ///
    /// # Errors
    /// Returns invalid scope, corrupt assignment or database errors.
    pub async fn start_owner(
        &self,
        context: &crate::HostContext,
        fingerprint: Digest,
        key: &str,
    ) -> Result<Option<String>, StoreError> {
        let scope = Scope::new(
            context.principal(),
            &fingerprint.to_string(),
            key,
            &self.config().limits,
        )?;
        self.registry
            .connection
            .read(move |db| scope.lookup(db))
            .await
            .map_err(StoreError::from_worker)
    }

    pub(crate) async fn assign(
        &self,
        request: &HostRequest,
        owner: &str,
    ) -> Result<(), StoreError> {
        if request.method != "start_run" || !valid_namespace(owner) {
            return Err(StoreError::Invalid);
        }
        let scope = Scope::new(
            &request.principal,
            &request.target,
            &request.key,
            &self.config().limits,
        )?;
        let owner = owner.to_owned();
        self.registry
            .connection
            .call(move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute(
                    "INSERT OR IGNORE INTO start_assignments(address,scope,owner) VALUES(?1,?2,?3)",
                    params![&scope.address, &scope.bytes, &owner],
                )?;
                let actual = scope.lookup(&tx)?.ok_or(StoreError::Corrupt)?;
                if actual != owner {
                    return Err(StoreError::Fenced);
                }
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(StoreError::from_worker)
    }
}
