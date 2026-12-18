//! Validate callbacks and bind token responses to the request and its dispatch time.
use super::*;
#[cfg(test)]
mod tests;

impl OAuthClient {
    pub(super) fn callback(
        &self,
        pending: &OAuthPendingAuthorization,
        callback: &Url,
    ) -> Result<String, OAuthError> {
        if callback.as_str().len() > self.limits.bytes || callback.fragment().is_some() {
            return Err(OAuthError::Callback);
        }
        let mut base = callback.clone();
        base.set_query(None);
        if base != pending.redirect {
            return Err(OAuthError::Callback);
        }
        let params = callback_params(callback)?;
        if params.get("state") != Some(&pending.state) {
            return Err(OAuthError::Callback);
        }
        if params
            .get("iss")
            .is_some_and(|s| s != &pending.discovery.issuer_identifier)
            || params
                .get("resource")
                .is_some_and(|s| s != self.binding.resource.as_str())
        {
            return Err(OAuthError::Callback);
        }
        if pending.discovery.issuer_in_callback && !params.contains_key("iss") {
            return Err(OAuthError::Callback);
        }
        code(params)
    }

    pub(super) async fn token_request(
        &self,
        discovery: &OAuthDiscovery,
        fields: Vec<(&str, String)>,
        prior: Option<(String, Option<Vec<String>>)>,
    ) -> Result<OAuthTokens, OAuthError> {
        self.endpoint(OAuthEndpointKind::Token, &discovery.token)?;
        let request = self.request(discovery, fields)?;
        let dispatched = Instant::now();
        let response = request.send().await.map_err(network_error)?;
        let status = response.status();
        if status.is_redirection() {
            return Err(OAuthError::Redirect);
        }
        let document = self.document(response).await?;
        let map = object(document.value(), OAuthError::Token)?;
        check_status(status, map, prior.is_some())?;
        self.issue(discovery, prior, dispatched, map)
    }

    fn issue(
        &self,
        discovery: &OAuthDiscovery,
        prior: Option<(String, Option<Vec<String>>)>,
        dispatched: Instant,
        map: &Map,
    ) -> Result<OAuthTokens, OAuthError> {
        let (access, refresh) = credentials(map)?;
        let inherited = prior
            .as_ref()
            .map_or(&discovery.scopes, |(_, scopes)| scopes);
        let scopes = granted_scopes(map, inherited)?;
        let expires_in = lifetime(map)?;
        let expires = expires_in
            .map(|d| dispatched.checked_add(d).ok_or(OAuthError::Token))
            .transpose()?;
        Ok(OAuthTokens {
            binding: self.binding.clone(),
            issuer: self.registration.issuer.clone(),
            client_id: self.registration.client_id.clone(),
            access,
            refresh: refresh.or_else(|| prior.map(|(refresh, _)| refresh)),
            scopes,
            expires,
            expires_in,
        })
    }

    fn request(
        &self,
        discovery: &OAuthDiscovery,
        mut fields: Vec<(&str, String)>,
    ) -> Result<reqwest::RequestBuilder, OAuthError> {
        fields.push(("resource", self.binding.resource.to_string()));
        let mut request = self
            .http
            .post(discovery.token.clone())
            .timeout(self.limits.timeout)
            .header("accept", "application/json");
        match &self.registration.authentication {
            OAuthClientAuthentication::None => {
                fields.push(("client_id", self.registration.client_id.clone()))
            },
            OAuthClientAuthentication::ClientSecretPost(secret) => {
                fields.push(("client_id", self.registration.client_id.clone()));
                fields.push(("client_secret", secret.clone()));
            },
            OAuthClientAuthentication::ClientSecretBasic(secret) => {
                let raw = format!(
                    "{}:{}",
                    form_component(&self.registration.client_id),
                    form_component(secret)
                );
                let mut header = HeaderValue::from_str(&format!("Basic {}", STANDARD.encode(raw)))
                    .map_err(|_| OAuthError::Configuration)?;
                header.set_sensitive(true);
                request = request.header("authorization", header);
            },
        }
        let body = form(fields, self.limits.bytes)?;
        Ok(request
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body))
    }
}

fn form(fields: Vec<(&str, String)>, maximum: usize) -> Result<String, OAuthError> {
    // No reqwest form/json feature or serde dependency is needed.
    let mut body_url =
        Url::parse("https://form.invalid/").map_err(|_| OAuthError::Configuration)?;
    {
        let mut query = body_url.query_pairs_mut();
        for (k, v) in fields {
            query.append_pair(k, &v);
        }
    }
    let body = body_url.query().unwrap_or_default().to_owned();
    if body.len() > maximum {
        return Err(OAuthError::Limit);
    }
    Ok(body)
}

fn callback_params(callback: &Url) -> Result<BTreeMap<String, String>, OAuthError> {
    let mut params = BTreeMap::new();
    for (key, value) in callback.query_pairs() {
        if params
            .insert(key.into_owned(), value.into_owned())
            .is_some()
        {
            return Err(OAuthError::Callback);
        }
    }
    Ok(params)
}

fn code(mut params: BTreeMap<String, String>) -> Result<String, OAuthError> {
    if params.contains_key("error") {
        if params.contains_key("code") {
            return Err(OAuthError::Callback);
        }
        return Err(OAuthError::Denied);
    }
    params
        .remove("code")
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .ok_or(OAuthError::Callback)
}

fn check_status(status: StatusCode, map: &Map, refresh: bool) -> Result<(), OAuthError> {
    if status != StatusCode::OK {
        return Err(
            if refresh && matches!(map.get("error"), Some(Value::Text(s)) if s == "invalid_grant") {
                OAuthError::RefreshRejected
            } else {
                OAuthError::TokenRejected
            },
        );
    }
    if map.get("error").is_some()
        || !text(map, "token_type", OAuthError::Token)?.eq_ignore_ascii_case("Bearer")
    {
        return Err(OAuthError::Token);
    }
    Ok(())
}

fn credentials(map: &Map) -> Result<(String, Option<String>), OAuthError> {
    let access = text(map, "access_token", OAuthError::Token)?.to_owned();
    if !valid_access(&access) {
        return Err(OAuthError::Token);
    }
    let refresh = optional_text(map, "refresh_token", OAuthError::Token)?.map(str::to_owned);
    if refresh
        .as_ref()
        .is_some_and(|s| s.is_empty() || s.chars().any(char::is_control))
    {
        return Err(OAuthError::Token);
    }
    Ok((access, refresh))
}

fn granted_scopes(
    map: &Map,
    inherited: &Option<Vec<String>>,
) -> Result<Option<Vec<String>>, OAuthError> {
    let scopes = optional_text(map, "scope", OAuthError::Token)?
        .map(|s| parse_scopes(s, OAuthError::Token))
        .transpose()?
        .or_else(|| inherited.clone());
    if let (Some(granted), Some(requested)) = (&scopes, inherited)
        && granted.iter().any(|s| !requested.contains(s))
    {
        return Err(OAuthError::Token);
    }
    Ok(scopes)
}

fn lifetime(map: &Map) -> Result<Option<Duration>, OAuthError> {
    let expires_in = match map.get("expires_in") {
        None => None,
        Some(Value::Integer(n)) if *n >= 0 => Some(Duration::from_secs(*n as u64)),
        _ => return Err(OAuthError::Token),
    };
    Ok(expires_in)
}
