use super::support::*;
library!("htlk.mcp-validation","validation.rs",
    is_tool_error(mcp) -> boolean = |a,_,_| boolean(object(field(value(a,0)?,"protocol_result")?)?.get("isError")==Some(&Value::Bool(true)));
    has_declared_schema(mcp) -> boolean = |a,_,_| boolean(declared(a)?!="not_configured");
    declared_schema_valid(mcp) -> boolean = |a,_,_| boolean(declared(a)?=="valid");
    declared_schema_invalid(mcp) -> boolean = |a,_,_| boolean(declared(a)?=="invalid");
    has_validation_errors(mcp) -> boolean = |a,_,m| boolean(!errors(a,m)?.is_empty());
    validation_error_count(mcp) -> integer = |a,_,m| number(errors(a,m)?.len() as i64);
    validation_errors(mcp) -> list_json = |a,_,m| collect(errors(a,m)?,m);
    has_selected_candidate(mcp) -> boolean = |a,_,_| boolean(selected(a)?.is_some());
    selected_candidate_id(mcp) -> opt_string = |a,_,m| optional(selected(a)?,m);
    has_multiple_candidates(mcp) -> boolean = |a,_,_| boolean(candidates(a)?.len()>1);
    has_unique_candidate(mcp) -> boolean = |a,_,_| boolean(candidates(a)?.len()==1);
    is_ambiguous(mcp) -> boolean = |a,_,_| boolean(as_text(field(extraction(a)?,"status")?)?=="ambiguous");
    is_recovered(mcp) -> boolean = |a,_,m| boolean(origin(a,m)?==Some("text"));
    is_structured_source(mcp) -> boolean = |a,_,m| boolean(origin(a,m)?==Some("structured_content"));
    is_text_source(mcp) -> boolean = |a,_,m| boolean(origin(a,m)?==Some("text"));
    selection_source(mcp) -> opt_string = |a,_,m| optional_text(origin(a,m)?);
    has_required_data(mcp,list_string) -> boolean = |a,_,m| {
        let Some(x)=object(value(a,0)?)?.get("data") else{return boolean(false)};
        for p in array(a,1,m)?{if pointer(x,as_text(p)?,m)?.is_none(){return boolean(false)}}
        boolean(true)
    };
    data_matches_schema(mcp,string) -> boolean = |a,c,m| {
        let Some(x)=object(value(a,0)?)?.get("data") else{return boolean(false)};
        boolean(super::schema::valid(x,text(a,1,m)?,c,m)?)
    };
);

fn extraction(a: &[Arg]) -> Result<&Value, E> {
    field(value(a, 0)?, "extraction")
}

fn selected(a: &[Arg]) -> Result<Option<&Value>, E> {
    Ok(object(extraction(a)?)?.get("selected_candidate_id"))
}

fn candidates(a: &[Arg]) -> Result<&[Value], E> {
    let Value::Array(xs) = field(extraction(a)?, "candidates")? else {
        return Err(E::OperandType);
    };
    Ok(xs)
}

fn origin<'a>(a: &'a [Arg], m: &mut Meter<'_>) -> Result<Option<&'a str>, E> {
    let Some(id) = selected(a)? else {
        return Ok(None);
    };
    let xs = candidates(a)?;
    m.visit(xs.len() as u64)?;
    for x in xs {
        if field(x, "id")? == id {
            return source_origin(x, m);
        }
    }
    Err(E::InvalidProjection)
}

fn source_origin<'a>(x: &'a Value, m: &mut Meter<'_>) -> Result<Option<&'a str>, E> {
    let Value::Array(sources) = field(x, "sources")? else {
        return Err(E::OperandType);
    };
    m.visit(sources.len() as u64)?;
    let mut text = false;
    for source in sources {
        let origin = as_text(field(source, "origin")?)?;
        if origin == "structured_content" {
            return Ok(Some(origin));
        }
        text |= origin == "text";
    }
    Ok(text.then_some("text"))
}

fn declared(a: &[Arg]) -> Result<&str, E> {
    as_text(field(
        field(field(value(a, 0)?, "validation")?, "declared_schema")?,
        "status",
    )?)
}

fn errors<'a>(a: &'a [Arg], m: &mut Meter<'_>) -> Result<Vec<&'a Value>, E> {
    let assessments = object(field(value(a, 0)?, "validation")?)?;
    m.visit(assessments.len() as u64)?;
    let mut out = Vec::new();
    for (_, assessment) in assessments.iter() {
        if matches!(
            as_text(field(assessment, "status")?)?,
            "missing" | "invalid"
        ) {
            out.push(assessment);
        }
    }
    Ok(out)
}
