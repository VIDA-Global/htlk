use super::support::*;
use iri_string::types::{UriReferenceStr as Reference, UriStr};
library!("htlk.uri","uri.rs",
    is_valid(string) -> boolean = |a,_,m| boolean(UriStr::new(text(a,0,m)?).is_ok());
    is_absolute(string) -> boolean = |a,_,m| boolean(UriStr::new(text(a,0,m)?).is_ok());
    is_relative(string) -> boolean = |a,_,m| boolean(Reference::new(text(a,0,m)?).is_ok_and(|u|u.scheme_str().is_none()));
    is_http(string) -> boolean = |a,_,m| boolean(scheme(uri(a,m)?,"http"));
    is_https(string) -> boolean = |a,_,m| boolean(scheme(uri(a,m)?,"https"));
    has_scheme(string,string) -> boolean = |a,_,m| boolean(scheme(uri(a,m)?,text(a,1,m)?));
    has_host(string,string) -> boolean = |a,_,m| {
        let x=text(a,1,m)?;
        boolean(host(uri(a,m)?).is_some_and(|v|v.eq_ignore_ascii_case(x)))
    };
    has_port(string,integer) -> boolean = |a,_,m| boolean(port(uri(a,m)?)?==Some(integer(a,1)?));
    has_query(string) -> boolean = |a,_,m| boolean(uri(a,m)?.query_str().is_some());
    has_fragment(string) -> boolean = |a,_,m| boolean(uri(a,m)?.fragment_str().is_some());
    has_credentials(string) -> boolean = |a,_,m| boolean(uri(a,m)?.authority_components().and_then(|v|v.userinfo()).is_some());
    same_origin(string,string) -> boolean = |a,_,m| {
        let first=origin(uri(a,m)?)?;
        let second=origin(Reference::new(text(a,1,m)?).map_err(|_|E::OperandType)?)?;
        boolean(first.is_some()&&first==second)
    };
    scheme(string) -> string = |a,_,m| string(uri(a,m)?.scheme_str().ok_or(E::InvalidProjection)?.to_ascii_lowercase());
    host(string) -> opt_string = |a,_,m| optional_text(host(uri(a,m)?));
    port(string) -> opt_integer = |a,_,m| port(uri(a,m)?)?.map_or(Ok(V::Absent),number);
    path(string) -> string = |a,_,m| string(uri(a,m)?.path_str());
    query(string) -> opt_string = |a,_,m| optional_text(uri(a,m)?.query_str());
    fragment(string) -> opt_string = |a,_,m| optional_text(uri(a,m)?.fragment_str());
    query_param(string,string) -> opt_string = |a,_,m| {
        let key=text(a,1,m)?;
        for item in uri(a,m)?.query_str().into_iter().flat_map(|s|s.split('&')){
            let (k,v)=item.split_once('=').unwrap_or((item,""));
            if percent_decode(k)?==key{return string(percent_decode(v)?)}
        }
        Ok(V::Absent)
    };
    normalize(string) -> string = |a,_,m| string(UriStr::new(text(a,0,m)?).map_err(|_|E::OperandType)?.normalize().to_string());
    resolve(string,string) -> string = |a,_,m| {
        let base=UriStr::new(text(a,0,m)?).map_err(|_|E::OperandType)?;
        let reference=Reference::new(text(a,1,m)?).map_err(|_|E::OperandType)?;
        string(reference.resolve_against(base.to_absolute_and_fragment().0).to_string())
    };
    percent_encode(string) -> string = |a,_,m| percent_encode(text(a,0,m)?,m);
    percent_decode(string) -> string = |a,_,m| string(percent_decode(text(a,0,m)?)?);
);

fn uri<'a>(a: &'a [Arg], m: &mut Meter<'_>) -> Result<&'a Reference, E> {
    Reference::new(text(a, 0, m)?).map_err(|_| E::OperandType)
}

fn scheme(u: &Reference, key: &str) -> bool {
    u.scheme_str().is_some_and(|v| v.eq_ignore_ascii_case(key))
}

fn host(u: &Reference) -> Option<&str> {
    u.authority_components()
        .map(|v| v.host())
        .filter(|s| !s.is_empty())
}

fn port(u: &Reference) -> Result<Option<i64>, E> {
    u.authority_components()
        .and_then(|v| v.port())
        .filter(|s| !s.is_empty())
        .map(|v| v.parse::<u16>().map(i64::from).map_err(|_| E::OperandType))
        .transpose()
}

fn origin(u: &Reference) -> Result<Option<(String, String, Option<i64>)>, E> {
    let (Some(s), Some(h)) = (u.scheme_str(), host(u)) else {
        return Ok(None);
    };
    let s = s.to_ascii_lowercase();
    let p = port(u)?.or(match s.as_str() {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    });
    Ok(Some((s, h.to_ascii_lowercase(), p)))
}
