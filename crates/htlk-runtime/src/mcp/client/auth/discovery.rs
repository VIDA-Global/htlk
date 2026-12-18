//! Bind protected-resource metadata to the registered issuer before using endpoints.
use super::*;
#[cfg(test)]
mod tests;

impl OAuthClient {
    /// Discovers protected-resource metadata, then the pre-registered issuer's
    /// OAuth/OIDC metadata in specification priority order. Header-provided metadata
    /// is authoritative; it is not silently replaced by well-known data on failure.
    /// Only 404/405 fall through; redirects, bad metadata and trust failures abort.
    pub async fn discover(&self, challenge: &OAuthChallenge) -> Result<OAuthDiscovery, OAuthError> {
        let deadline = Instant::now() + self.limits.timeout;
        let mut remaining = self.limits.discovery_requests;
        let resources = match &challenge.metadata {
            Some(url) => vec![url.clone()],
            None => resource_locations(self.binding.resource()),
        };
        let resource = self
            .first_document(
                resources,
                OAuthEndpointKind::ResourceMetadata,
                deadline,
                &mut remaining,
            )
            .await?;
        let map = object(resource.value(), OAuthError::Metadata)?;
        let issuer_identifier = self.resource_issuer(map)?;
        let supported_scopes = strings(map, "scopes_supported", OAuthError::Metadata)?
            .map(validate_scopes)
            .transpose()?;
        let scopes = challenge.scopes.clone().or(supported_scopes);
        let metadata = self
            .first_document(
                issuer_locations(&self.registration.issuer),
                OAuthEndpointKind::AuthorizationServerMetadata,
                deadline,
                &mut remaining,
            )
            .await?;
        let map = object(metadata.value(), OAuthError::Metadata)?;
        self.server(map, issuer_identifier, scopes)
    }

    fn resource_issuer(&self, map: &Map) -> Result<String, OAuthError> {
        let audience = Url::parse(text(map, "resource", OAuthError::Metadata)?)
            .map_err(|_| OAuthError::Metadata)?;
        if audience != self.binding.resource {
            return Err(OAuthError::Metadata);
        }
        let issuers = strings(map, "authorization_servers", OAuthError::Metadata)?
            .ok_or(OAuthError::Metadata)?;
        if issuers.is_empty() || issuers.len() > self.ceilings.max_issuers {
            return Err(OAuthError::Metadata);
        }
        let issuer_identifier = issuers
            .iter()
            .find(|s| Url::parse(s).is_ok_and(|u| u == self.registration.issuer))
            .cloned()
            .ok_or(OAuthError::Metadata)?;
        Ok(issuer_identifier)
    }

    fn server(
        &self,
        map: &Map,
        issuer_identifier: String,
        scopes: Option<Vec<String>>,
    ) -> Result<OAuthDiscovery, OAuthError> {
        // Exact issuer string comparison is required by RFC 8414 (not URL-normalized).
        if text(map, "issuer", OAuthError::Metadata)? != issuer_identifier {
            return Err(OAuthError::Metadata);
        }
        check_flow(map)?;
        let (grants, issuer_in_callback) = grants(map)?;
        self.check_auth(map)?;
        let (authorization, token) = self.endpoints(map)?;
        Ok(OAuthDiscovery {
            binding: self.binding.clone(),
            issuer: self.registration.issuer.clone(),
            issuer_identifier,
            authorization,
            token,
            scopes,
            refresh: grants.is_none_or(|g| g.iter().any(|s| s == "refresh_token")),
            issuer_in_callback,
            client_id: self.registration.client_id.clone(),
        })
    }

    fn check_auth(&self, map: &Map) -> Result<(), OAuthError> {
        let auth = strings(
            map,
            "token_endpoint_auth_methods_supported",
            OAuthError::Metadata,
        )?
        .unwrap_or_else(|| vec!["client_secret_basic".into()]);
        if !auth.iter().any(|s| s == self.registration.auth_method()) {
            return Err(OAuthError::Metadata);
        }
        Ok(())
    }

    fn endpoints(&self, map: &Map) -> Result<(Url, Url), OAuthError> {
        let authorization = Url::parse(text(map, "authorization_endpoint", OAuthError::Metadata)?)
            .map_err(|_| OAuthError::Metadata)?;
        let token = Url::parse(text(map, "token_endpoint", OAuthError::Metadata)?)
            .map_err(|_| OAuthError::Metadata)?;
        self.endpoint(OAuthEndpointKind::Authorization, &authorization)?;
        self.endpoint(OAuthEndpointKind::Token, &token)?;
        // Reserved query parameters would create ambiguous authorization requests.
        if authorization
            .query_pairs()
            .any(|(k, _)| reserved_authorization(&k))
        {
            return Err(OAuthError::Metadata);
        }
        Ok((authorization, token))
    }
}

fn check_flow(map: &Map) -> Result<(), OAuthError> {
    let methods = strings(
        map,
        "code_challenge_methods_supported",
        OAuthError::Metadata,
    )?
    .ok_or(OAuthError::Metadata)?;
    let responses = strings(map, "response_types_supported", OAuthError::Metadata)?
        .ok_or(OAuthError::Metadata)?;
    if !methods.iter().any(|s| s == "S256") || !responses.iter().any(|s| s == "code") {
        return Err(OAuthError::Metadata);
    }
    Ok(())
}

fn grants(map: &Map) -> Result<(Option<Vec<String>>, bool), OAuthError> {
    let grants = strings(map, "grant_types_supported", OAuthError::Metadata)?;
    let issuer_in_callback = match map.get("authorization_response_iss_parameter_supported") {
        None => false,
        Some(Value::Bool(value)) => *value,
        _ => return Err(OAuthError::Metadata),
    };
    if grants
        .as_ref()
        .is_some_and(|g| !g.iter().any(|s| s == "authorization_code"))
    {
        return Err(OAuthError::Metadata);
    }
    Ok((grants, issuer_in_callback))
}
