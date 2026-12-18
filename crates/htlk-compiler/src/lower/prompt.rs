use super::*;

impl Session<'_> {
    pub fn prompt(&mut self, module: usize, name: &str) -> Result<Digest> {
        let (m, d) = self.resolve(module, name)?;
        let key = (m, d.name.clone());
        if let Some(id) = self.prompts.get(&key) {
            return Ok(*id);
        }
        let DeclKind::Prompt(parameters, text) = d.kind else {
            return Err(fail("C_NAME", "expected prompt declaration"));
        };
        let (parts, slots) = parts(&text)?;
        let params = self.parameters(m, parameters, slots)?;
        let template = PromptTemplate::new(params, parts, self.l()).map_err(expression_error)?;
        crate::analyzer::check_prompt_template(&template, self.l())
            .map_err(|e| fail("C_PROMPT", e))?;
        let id = template.digest(self.l()).map_err(|e| fail("C_PROMPT", e))?;
        self.pool.templates.insert(id, template);
        self.prompts.insert(key, id);
        self.source_map.push(SourceMapEntry {
            canonical_path: format!("/templates/{id}"),
            span: d.span,
            declaration_name: Some(d.name),
        });
        self.report_limit()?;
        Ok(id)
    }

    fn parameters(
        &mut self,
        m: usize,
        parameters: Option<Vec<(String, Ty)>>,
        slots: BTreeSet<String>,
    ) -> Result<Vec<(Identifier, Port)>> {
        let mut params = vec![];
        if let Some(parameters) = parameters {
            for (n, t) in parameters {
                params.push((identifier(&n)?, Port::new(self.ty(m, &t)?, true)));
            }
        } else {
            for n in slots {
                params.push((
                    identifier(&n)?,
                    Port::new(ValueType::builtin(BuiltinType::String), true),
                ));
            }
        }
        Ok(params)
    }
}

fn parts(text: &str) -> Result<(Vec<TemplatePart>, BTreeSet<String>)> {
    let mut parts = vec![];
    let mut literal = String::new();
    let mut slots = BTreeSet::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    literal.push('{');
                    continue;
                }
                parts.push(TemplatePart::Text(std::mem::take(&mut literal)));
                let name = slot(&mut chars)?;
                let id = identifier(&name).map_err(|_| fail("C_PROMPT", "invalid prompt slot"))?;
                slots.insert(name);
                parts.push(TemplatePart::Slot(id));
            },
            '}' => {
                if chars.next() != Some('}') {
                    return Err(fail("C_PROMPT", "unescaped closing prompt brace"));
                }
                literal.push('}');
            },
            _ => literal.push(c),
        }
    }
    parts.push(TemplatePart::Text(literal));
    Ok((parts, slots))
}

fn slot(chars: &mut impl Iterator<Item = char>) -> Result<String> {
    let mut name = String::new();
    loop {
        match chars.next() {
            Some('}') => break,
            Some(c) => name.push(c),
            None => return Err(fail("C_PROMPT", "unterminated prompt slot")),
        }
    }
    Ok(name)
}
