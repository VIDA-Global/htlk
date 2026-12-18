//! Parse bounded authentication fields without splitting quoted commas.
use super::*;

impl OAuthChallenge {
    /// Parses all WWW-Authenticate fields, including quoted commas/escapes and
    /// other schemes. Ambiguous bearer challenges and duplicate parameters fail.
    /// An unadorned 401 yields well-known discovery; unrelated statuses yield None.
    pub fn from_headers(
        status: StatusCode,
        headers: &HeaderMap,
        limits: &OAuthLimits,
    ) -> Result<Option<Self>, OAuthError> {
        limits.validate()?;
        if !matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Ok(None);
        }
        let params = parameters(headers, limits)?;
        let insufficient_scope = params
            .get("error")
            .is_some_and(|e| e == "insufficient_scope");
        if status == StatusCode::FORBIDDEN && !insufficient_scope {
            return Ok(None);
        }
        if params
            .get("error")
            .is_some_and(|e| e != "invalid_token" && e != "insufficient_scope")
        {
            return Err(OAuthError::Challenge);
        }
        let metadata = params
            .get("resource_metadata")
            .map(|s| Url::parse(s).map_err(|_| OAuthError::Challenge))
            .transpose()?;
        let scopes = params
            .get("scope")
            .map(|s| parse_scopes(s, OAuthError::Challenge))
            .transpose()?;
        Ok(Some(Self {
            metadata,
            scopes,
            insufficient_scope,
        }))
    }
}

fn parameters(
    headers: &HeaderMap,
    limits: &OAuthLimits,
) -> Result<BTreeMap<String, String>, OAuthError> {
    let mut bytes = 0usize;
    let mut bearer: Option<BTreeMap<String, String>> = None;
    // Repeated WWW-Authenticate fields form one ordered list. A parameter
    // continues the preceding scheme, even across a field boundary.
    let mut active = None;
    for header in headers.get_all("www-authenticate") {
        bytes = bytes
            .checked_add(header.as_bytes().len())
            .ok_or(OAuthError::Limit)?;
        if bytes > limits.bytes {
            return Err(OAuthError::Limit);
        }
        parse_challenges(
            header.to_str().map_err(|_| OAuthError::Challenge)?,
            &mut bearer,
            &mut active,
        )?;
    }
    Ok(bearer.unwrap_or_default())
}

fn token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

fn segments(header: &str) -> Result<Vec<&str>, OAuthError> {
    if header.bytes().any(|b| !matches!(b, 0x20..=0x7e | b'\t')) {
        return Err(OAuthError::Challenge);
    }
    let mut segments = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escape = false;
    for (i, byte) in header.bytes().enumerate() {
        if escape {
            escape = false;
            continue;
        }
        match byte {
            b'\\' if quoted => escape = true,
            b'"' => quoted = !quoted,
            b',' if !quoted => {
                segments.push(&header[start..i]);
                start = i + 1;
            },
            _ => {},
        }
    }
    if quoted || escape {
        return Err(OAuthError::Challenge);
    }
    segments.push(&header[start..]);
    Ok(segments)
}

enum Scheme {
    Bearer,
    Other,
}

fn parse_challenges(
    header: &str,
    bearer: &mut Option<BTreeMap<String, String>>,
    active: &mut Option<Scheme>,
) -> Result<(), OAuthError> {
    for segment in segments(header)? {
        let segment = segment.trim();
        let end = segment.bytes().take_while(|b| token(*b)).count();
        if end == 0 {
            return Err(OAuthError::Challenge);
        }
        let rest = segment[end..].trim_start();
        if rest.starts_with('=') {
            if matches!(
                active.as_ref().ok_or(OAuthError::Challenge)?,
                Scheme::Bearer
            ) {
                insert(bearer, segment)?;
            }
            continue;
        }
        if segment[..end].eq_ignore_ascii_case("Bearer") {
            begin(bearer, &segment[end..])?;
            *active = Some(Scheme::Bearer);
        } else {
            *active = Some(Scheme::Other);
        }
    }
    Ok(())
}

fn begin(bearer: &mut Option<BTreeMap<String, String>>, tail: &str) -> Result<(), OAuthError> {
    if bearer.is_some() {
        return Err(OAuthError::Challenge);
    }
    *bearer = Some(BTreeMap::new());
    if tail.is_empty() {
        return Ok(());
    }
    if !tail.as_bytes()[0].is_ascii_whitespace() {
        return Err(OAuthError::Challenge);
    }
    insert(bearer, tail.trim_start())
}

fn insert(
    bearer: &mut Option<BTreeMap<String, String>>,
    parameter: &str,
) -> Result<(), OAuthError> {
    let (name, value) = parameter.split_once('=').ok_or(OAuthError::Challenge)?;
    let name = name.trim();
    let value = value.trim();
    if name.is_empty() || !name.bytes().all(token) {
        return Err(OAuthError::Challenge);
    }
    let decoded = if value.starts_with('"') {
        quoted(value)?
    } else {
        if value.is_empty() || !value.bytes().all(token) {
            return Err(OAuthError::Challenge);
        }
        value.to_owned()
    };
    if bearer
        .as_mut()
        .ok_or(OAuthError::Challenge)?
        .insert(name.to_ascii_lowercase(), decoded)
        .is_some()
    {
        return Err(OAuthError::Challenge);
    }
    Ok(())
}

fn quoted(value: &str) -> Result<String, OAuthError> {
    if value.len() < 2 || !value.ends_with('"') {
        return Err(OAuthError::Challenge);
    }
    let mut out = String::new();
    let mut bytes = value.as_bytes()[1..value.len() - 1].iter().copied();
    while let Some(byte) = bytes.next() {
        out.push(char::from(match byte {
            b'\\' => bytes.next().ok_or(OAuthError::Challenge)?,
            b'"' => return Err(OAuthError::Challenge),
            other => other,
        }));
    }
    Ok(out)
}
