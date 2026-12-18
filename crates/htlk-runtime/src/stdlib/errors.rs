//! Classification of graph-visible error fields only.
use super::support::*;
library!("htlk.error","errors.rs",
    exists(error) -> boolean = |a,_,_| boolean(value(a,0)?!=&Value::Null);
    has_code(error,string) -> boolean = |a,_,m| boolean(part(a,"code",m)?==Some(text(a,1,m)?));
    has_any_code(error,list_string) -> boolean = |a,_,m| {
        let Some(code)=part(a,"code",m)? else{return boolean(false)};
        m.inspect(value(a,1)?)?;
        boolean(array(a,1,m)?.iter().any(|x|matches!(x,Value::Text(s) if s==code)))
    };
    has_prefix(error,string) -> boolean = |a,_,m| {
        let p=text(a,1,m)?;
        boolean(part(a,"code",m)?.is_some_and(|s|s.starts_with(p)))
    };
    message_contains(error,string) -> boolean = |a,_,m| {
        let p=text(a,1,m)?;
        boolean(part(a,"message",m)?.is_some_and(|s|s.contains(p)))
    };
    message_matches(error,regex) -> boolean = |a,_,m| {
        let Some(s)=part(a,"message",m)? else{return boolean(false)};
        let r=value(a,1)?;
        let p=as_text(field(r,"pattern")?)?;
        m.charge((p.len() as u64+1).saturating_mul(s.len() as u64+1))?;
        boolean(crate::evaluate::compile_regex_for_match(p,as_text(field(r,"flags")?)?,m)?.is_match(s))
    };
    is_timeout(error) -> boolean = |a,_,m| boolean(category(a,m)?=="timeout");
    is_validation_error(error) -> boolean = |a,_,m| boolean(category(a,m)?=="validation");
    is_contract_error(error) -> boolean = |a,_,m| boolean(category(a,m)?=="contract");
    is_expression_error(error) -> boolean = |a,_,m| boolean(part(a,"code",m)?.is_some_and(|s|s.starts_with("E_EXPRESSION")));
    is_limit_error(error) -> boolean = |a,_,m| boolean(category(a,m)?=="limit");
    is_authorization_error(error) -> boolean = |a,_,m| boolean(category(a,m)?=="authorization");
    is_mcp_error(error) -> boolean = |a,_,m| boolean(part(a,"code",m)?.is_some_and(|s|s.starts_with("MCP_")));
    category(error) -> string = |a,_,m| string(category(a,m)?);
);

fn part<'a>(a: &'a [Arg], key: &str, m: &mut Meter<'_>) -> Result<Option<&'a str>, E> {
    let x = value(a, 0)?;
    if *x == Value::Null {
        return Ok(None);
    }
    let s = as_text(field(x, key)?)?;
    m.charge(s.len() as u64)?;
    Ok(Some(s))
}

fn category(a: &[Arg], m: &mut Meter<'_>) -> Result<&'static str, E> {
    let code = part(a, "code", m)?;
    Ok(classify(code))
}

fn classify(code: Option<&str>) -> &'static str {
    match code {
        None => "none",
        Some("MCP_TIMEOUT" | "E_TIMEOUT" | "E_WAIT_EXPIRED") => "timeout",
        Some("E_INPUT" | "E_OUTPUT_SCHEMA" | "MCP_APPLICATION_SCHEMA" | "MCP_INFERRED_SCHEMA") => {
            "validation"
        },
        Some("E_PRECONDITIONS" | "E_POSTCONDITIONS" | "MCP_DECLARED_CONTRACT") => "contract",
        Some("E_EXPRESSION" | "E_EXPRESSION_ABSENT") => "expression",
        Some("E_LOOP_LIMIT" | "E_BUDGET" | "E_EXPRESSION_LIMIT") => "limit",
        Some("E_POLICY" | "E_APPROVAL_DENIED") => "authorization",
        Some(s) if s.starts_with("MCP_") => "mcp",
        _ => "other",
    }
}
