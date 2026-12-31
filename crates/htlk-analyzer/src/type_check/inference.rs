//! Static inference and expression-local constraints.
use super::*;

impl Checker<'_> {
    pub(super) fn infer(
        &mut self,
        expr: &Expression,
        path: &[usize],
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        self.step(depth)?;
        let nodes_before = self.nodes.len();
        let checks_before = self.checks.len();

        let result = self.infer_kind(expr, path, depth);
        let result = match result {
            Ok(port) => port,
            Err(error) => {
                self.mark_error(path);
                return Err(error);
            },
        };
        self.record_node(expr, &result, path, (nodes_before, checks_before), depth)?;
        Ok(result)
    }

    fn infer_kind(
        &mut self,
        expr: &Expression,
        path: &[usize],
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        match expr.kind() {
            E::Not(value) => self.infer_not(value, path, depth),
            E::Get { value, path: steps } => self.infer_get(value, steps, path, depth),
            E::Binary { operator, left, right } => {
                self.infer_binary(*operator, left, right, path, depth)
            },
            E::List(items) => self.infer_list(items, path, depth),
            E::Record(fields) => self.infer_record(fields, path, depth),
            E::Call {
                function: FunctionId::Core(core),
                arguments,
            } => self.infer_core(*core, &arguments[0], path, depth),
            E::Call {
                function: FunctionId::Library { library, name },
                arguments,
            } => self.call(*library, name, arguments, path, depth),
            E::Render { template, arguments } => {
                self.infer_render(template, arguments, path, depth)
            },
            _ => self.infer_leaf(expr, path, depth),
        }
    }

    #[inline(never)]
    fn record_node(
        &mut self,
        expr: &Expression,
        result: &Port,
        path: &[usize],
        before: (usize, usize),
        depth: usize,
    ) -> Result<(), ExpressionTypeError> {
        let port = self.copy_port(result)?;
        let schema_derived = self.schema_origin_flag(expr, &port, before.0, before.1, depth)?;
        self.account(size_of_val(path))?;
        self.nodes.try_reserve(1).map_err(allocation)?;
        self.nodes.push(ExpressionNodeType {
            expression_path: path.to_vec(),
            port,
            callable: false,
            schema_derived,
        });
        Ok(())
    }

    #[inline(never)]
    fn schema_origin_flag(
        &mut self,
        expr: &Expression,
        port: &Port,
        nodes_before: usize,
        checks_before: usize,
        depth: usize,
    ) -> Result<bool, ExpressionTypeError> {
        let mut derived = schema_head(port.value_type());
        if matches!(
            expr.kind(),
            E::Ref { .. } | E::Get { .. } | E::Record(_) | E::List(_)
        ) {
            let work = self.nodes.len() - nodes_before + self.checks.len() - checks_before;
            self.work = self
                .work
                .checked_add(work)
                .ok_or(ExpressionTypeError::InferenceLimit)?;
            self.step(depth)?;
            derived |= self.nodes[nodes_before..]
                .iter()
                .any(|node| node.schema_derived)
                || self.checks[checks_before..].iter().any(|check| {
                    matches!(check.kind, RuntimeTypeCheckKind::SchemaProjection { .. })
                });
        }
        Ok(derived)
    }

    #[inline(never)]
    fn infer_leaf(
        &mut self,
        expr: &Expression,
        path: &[usize],
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        match expr.kind() {
            E::Literal(literal) => Ok(Port::new(T::builtin(literal_type(literal)), true)),
            E::Regex { pattern, flags } => self.infer_regex(pattern, flags),
            E::Ref { source, path: steps } => self.infer_reference(source, steps, path, depth),
            E::Status(node) => self.infer_outcome(node, true),
            E::Error(node) => self.infer_outcome(node, false),
            E::FunctionRef { .. } => Err(ExpressionTypeError::CallableAsValue),
            _ => unreachable!("recursive expressions use separate dispatch helpers"),
        }
    }

    fn infer_regex(&mut self, pattern: &str, flags: &str) -> Result<Port, ExpressionTypeError> {
        self.account(pattern.len().saturating_add(size_of::<(String, String)>()))?;
        let key = (pattern.to_owned(), flags.to_owned());
        if !self.regex_literals.contains(&key) {
            if let Some(cache) = self.shared.as_deref_mut() {
                cache.literals.validate(&key, self.regex)?;
            } else {
                crate::validate_regex(pattern, flags, self.regex)
                    .map_err(ExpressionTypeError::Regex)?;
            }
            self.regex_literals.insert(key);
        }

        Ok(Port::new(T::builtin(P::Regex), true))
    }

    fn infer_reference(
        &mut self,
        source: &ValueReference,
        steps: &[PathStep],
        path: &[usize],
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        crate::context::reference(source, self.context)?;
        let port = self
            .environment
            .references
            .get(source)
            .ok_or(ExpressionTypeError::UnknownReference)?;

        let port = self.copy_port(port)?;
        self.project_path(port, steps, path, depth, false)
    }

    fn infer_outcome(
        &mut self,
        node: &Identifier,
        status: bool,
    ) -> Result<Port, ExpressionTypeError> {
        crate::context::outcome(self.context)?;
        if !self.environment.outcomes.contains(node) {
            return Err(ExpressionTypeError::UnknownOutcome);
        }
        let ty = if status {
            self.make(K::Enum(
                ["succeeded", "failed", "skipped", "cancelled"]
                    .map(String::from)
                    .to_vec(),
            ))?
        } else {
            self.union(vec![T::builtin(P::Error), T::builtin(P::Null)])?
        };
        Ok(Port::new(ty, true))
    }

    #[inline(never)]
    fn infer_get(
        &mut self,
        value: &Expression,
        steps: &[PathStep],
        path: &[usize],
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        let child = self.child(path, 0)?;
        let port = self.infer(value, &child, depth + 1)?;

        self.check_constructor(value, steps)?;
        let schema_context = self
            .nodes
            .last()
            .is_some_and(|node| node.expression_path == child && node.schema_derived);

        self.project_path(port, steps, path, depth, schema_context)
    }

    fn check_constructor(
        &mut self,
        value: &Expression,
        steps: &[PathStep],
    ) -> Result<(), ExpressionTypeError> {
        // Schema-origin metadata on one constructed member does not make the
        // authored record itself schema-open. Check known constructor layers
        // before allowing dynamic fields on schema-derived structural hints.
        let mut syntax = value;
        for step in steps {
            match (syntax.kind(), step) {
                (E::Record(fields), PathStep::Field(name)) => {
                    self.account(
                        fields
                            .iter()
                            .map(|(key, _)| key.len().saturating_add(1))
                            .sum(),
                    )?;
                    syntax = fields
                        .iter()
                        .find(|(key, _)| key == name)
                        .map(|(_, e)| e)
                        .ok_or(ExpressionTypeError::InvalidProjection)?;
                },
                (E::List(items), PathStep::Index(index)) => {
                    let Some(item) = usize::try_from(*index).ok().and_then(|i| items.get(i)) else {
                        break;
                    };
                    syntax = item;
                },
                _ => break,
            }
        }
        Ok(())
    }

    fn project_path(
        &mut self,
        mut port: Port,
        steps: &[PathStep],
        path: &[usize],
        depth: usize,
        mut schema_context: bool,
    ) -> Result<Port, ExpressionTypeError> {
        if let K::Schema(schema) = port.value_type().kind()
            && !steps.is_empty()
            && self.schemas.is_some()
        {
            return self.schema_path(*schema, steps, path);
        }
        for step in steps {
            port = self.project(&port, step, path, depth + 1, &mut schema_context)?;
        }
        Ok(port)
    }

    #[inline(never)]
    fn infer_not(
        &mut self,
        value: &Expression,
        path: &[usize],
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        let child = self.child(path, 0)?;
        let port = self.infer(value, &child, depth + 1)?;
        self.require(&port, T::builtin(P::Boolean), &child)?;
        Ok(Port::new(T::builtin(P::Boolean), true))
    }

    #[inline(never)]
    fn infer_binary(
        &mut self,
        operator: B,
        left: &Expression,
        right: &Expression,
        path: &[usize],
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        let lp = self.child(path, 0)?;
        let rp = self.child(path, 1)?;
        let left = self.infer(left, &lp, depth + 1)?;
        let right = self.infer(right, &rp, depth + 1)?;
        self.binary_constraints(operator, &left, &right, [&lp, &rp], path)?;
        Ok(Port::new(T::builtin(P::Boolean), true))
    }

    #[inline(never)]
    fn binary_constraints(
        &mut self,
        operator: B,
        left: &Port,
        right: &Port,
        operands: [&[usize]; 2],
        path: &[usize],
    ) -> Result<(), ExpressionTypeError> {
        let [lp, rp] = operands;
        if matches!(operator, B::And | B::Or) {
            self.require(left, T::builtin(P::Boolean), lp)?;
            self.require(right, T::builtin(P::Boolean), rp)?;
        } else {
            self.require_present(left, lp)?;
            self.require_present(right, rp)?;
            self.constrain_comparison(left, right, operator, path)?;
        }
        Ok(())
    }

    fn require_present(&mut self, port: &Port, path: &[usize]) -> Result<(), ExpressionTypeError> {
        if !port.required() {
            self.add_check(path, RuntimeTypeCheckKind::Present)?;
        }
        Ok(())
    }

    fn constrain_comparison(
        &mut self,
        left: &Port,
        right: &Port,
        operator: B,
        path: &[usize],
    ) -> Result<(), ExpressionTypeError> {
        let left = self.copy_type(left.value_type())?;
        let right = self.copy_type(right.value_type())?;
        if matches!(left.kind(), K::Var(_)) || matches!(right.kind(), K::Var(_)) {
            self.unify(&left, &right, 0)?;
        }
        self.account(size_of_val(path))?;
        self.operations.push(OperationConstraint::Compare(
            path.to_vec(),
            operator,
            left,
            right,
        ));
        Ok(())
    }

    #[inline(never)]
    fn infer_list(
        &mut self,
        items: &[Expression],
        path: &[usize],
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        let types = self.list_types(items, path, depth)?;
        let item = if types.is_empty() {
            self.fresh(false)?
        } else {
            self.union(types)?
        };
        Ok(Port::new(self.make(K::List(Box::new(item)))?, true))
    }

    fn list_types(
        &mut self,
        items: &[Expression],
        path: &[usize],
        depth: usize,
    ) -> Result<Vec<T>, ExpressionTypeError> {
        let mut types = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let child = self.child(path, i)?;
            let item = self.infer(item, &child, depth + 1)?;

            self.require_present(&item, &child)?;
            types.try_reserve(1).map_err(allocation)?;
            types.push(self.copy_type(item.value_type())?);
        }
        Ok(types)
    }

    #[inline(never)]
    fn infer_record(
        &mut self,
        fields: &[(String, Expression)],
        path: &[usize],
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        let mut result = Vec::new();
        for (i, (name, value)) in fields.iter().enumerate() {
            let child = self.child(path, i)?;
            let value = self.infer(value, &child, depth + 1)?;
            result.try_reserve(1).map_err(allocation)?;
            result.push((name.clone(), value));
        }
        Ok(Port::new(self.make(K::Record(result))?, true))
    }

    #[inline(never)]
    fn infer_core(
        &mut self,
        core: C,
        argument: &Expression,
        path: &[usize],
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        let child = self.child(path, 0)?;
        let actual = self.infer(argument, &child, depth + 1)?;
        if core == C::Present {
            return Ok(Port::new(T::builtin(P::Boolean), true));
        }
        let ty = self.copy_type(actual.value_type())?;
        self.account(size_of_val(child.as_slice()))?;
        self.operations
            .push(OperationConstraint::Length(child.clone(), ty));
        if !actual.required() {
            self.add_check(&child, RuntimeTypeCheckKind::Present)?;
        }
        Ok(Port::new(T::builtin(P::Integer), true))
    }

    #[inline(never)]
    fn infer_render(
        &mut self,
        template: &Digest,
        arguments: &[(Identifier, Expression)],
        path: &[usize],
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        let template = self
            .environment
            .templates
            .get(template)
            .ok_or(ExpressionTypeError::UnknownTemplate)?;
        if template.parameters().len() != arguments.len() {
            return Err(ExpressionTypeError::Arity);
        }
        for (i, ((name, expected), (actual_name, value))) in
            template.parameters().iter().zip(arguments).enumerate()
        {
            if name != actual_name {
                return Err(ExpressionTypeError::Arity);
            }
            let child = self.child(path, i)?;
            let actual = self.infer(value, &child, depth + 1)?;
            let expected = Port::new(self.copy_type(expected.value_type())?, true);
            self.constraint(&actual, &expected, &child, false)?;
        }
        Ok(Port::new(T::builtin(P::String), true))
    }
}

fn literal_type(literal: &L) -> P {
    match literal {
        L::String(_) => P::String,
        L::Integer(_) => P::Integer,
        L::Float(_) => P::Float,
        L::Boolean(_) => P::Boolean,
        L::Null => P::Null,
        L::Bytes(_) => P::Bytes,
    }
}
