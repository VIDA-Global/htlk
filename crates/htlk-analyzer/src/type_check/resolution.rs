//! Resolve inferred constraints before materializing the ordered analysis.
use super::*;

impl Checker<'_> {
    pub(super) fn analyze(
        mut self,
        expression: &Expression,
        expected: Option<&Port>,
    ) -> Result<ExpressionAnalysis, ExpressionTypeError> {
        self.validate_inputs(expression, expected)?;
        let result = self.infer(expression, &[], 0)?;
        if let Some(expected) = expected {
            self.unify(result.value_type(), expected.value_type(), 0)?;
            self.constraint(&result, expected, &[], false)?;
        }

        self.resolve_generics()?;
        self.resolve_constraints()?;
        self.finish(expression, result, expected)
    }

    fn validate_inputs(
        &mut self,
        expression: &Expression,
        expected: Option<&Port>,
    ) -> Result<(), ExpressionTypeError> {
        expression.to_value(self.limits)?;
        self.environment.validate(
            self.limits,
            self.shared.as_deref_mut().map(|cache| &mut cache.libraries),
        )?;
        if let Some(port) = expected {
            port.to_value(TypeContext::Value, self.limits)?;
        }
        Ok(())
    }

    fn resolve_generics(&mut self) -> Result<(), ExpressionTypeError> {
        self.solve_deferred()?;
        for name in self.mandatory.clone() {
            let resolved = self.substitute(
                &T::new(K::Var(name), TypeContext::Signature, self.limits)?,
                0,
            )?;
            if has_variable(&resolved) {
                return Err(ExpressionTypeError::UnresolvedGeneric);
            }
        }
        for name in self.holes.clone() {
            self.bindings
                .entry(name)
                .or_insert_with(|| T::builtin(P::Json));
        }
        Ok(())
    }

    fn resolve_constraints(&mut self) -> Result<(), ExpressionTypeError> {
        for operation in std::mem::take(&mut self.operations) {
            self.resolve_operation(operation)?;
        }
        for constraint in std::mem::take(&mut self.constraints) {
            self.resolve_constraint(constraint)?;
        }
        Ok(())
    }

    fn resolve_operation(
        &mut self,
        operation: OperationConstraint,
    ) -> Result<(), ExpressionTypeError> {
        let (path, relation, kind) = match operation {
            OperationConstraint::Compare(path, op, left, right) => (
                path,
                self.resolve_comparison(op, &left, &right)?,
                RuntimeTypeCheckKind::Comparison(op),
            ),
            OperationConstraint::Length(path, ty) => {
                let ty = self.substitute(&ty, 0)?;

                (path, length_match(&ty), RuntimeTypeCheckKind::Length)
            },
        };
        match relation {
            Match::Never => {
                self.mark_error(&path);
                Err(ExpressionTypeError::OperandType)
            },
            Match::Runtime => self.add_check(&path, kind),
            Match::Yes => Ok(()),
        }
    }

    fn resolve_comparison(
        &mut self,
        op: B,
        left: &T,
        right: &T,
    ) -> Result<Match, ExpressionTypeError> {
        let left = self.substitute(left, 0)?;
        let right = self.substitute(right, 0)?;
        Ok(comparison(
            op,
            self.refined_families(&left)?,
            self.refined_families(&right)?,
        ))
    }

    fn resolve_constraint(&mut self, constraint: Constraint) -> Result<(), ExpressionTypeError> {
        let actual = self.substitute_port(&constraint.actual, 0)?;
        let expected = self.substitute_port(&constraint.expected, 0)?;
        let relation = self.compatible(actual.value_type(), expected.value_type(), 0)?;

        let missing = expected.required() && !actual.required();
        if relation == Match::Never || constraint.callback && (relation != Match::Yes || missing) {
            return self.reject(&constraint);
        }
        self.require_boundary(&constraint.path, missing, relation, expected)
    }

    fn require_boundary(
        &mut self,
        path: &[usize],
        missing: bool,
        relation: Match,
        expected: Port,
    ) -> Result<(), ExpressionTypeError> {
        if missing {
            self.add_check(path, RuntimeTypeCheckKind::Present)?;
        }
        if relation == Match::Runtime {
            self.add_check(path, RuntimeTypeCheckKind::Value(expected))?;
        }
        Ok(())
    }

    fn reject(&mut self, constraint: &Constraint) -> Result<(), ExpressionTypeError> {
        self.mark_error(&constraint.path);
        Err(if constraint.callback {
            ExpressionTypeError::CallbackMismatch
        } else {
            ExpressionTypeError::TypeMismatch
        })
    }

    fn finish(
        &mut self,
        expression: &Expression,
        result: Port,
        expected: Option<&Port>,
    ) -> Result<ExpressionAnalysis, ExpressionTypeError> {
        let result = self.substitute_port(&result, 0)?;
        result.to_value(TypeContext::Value, self.limits)?;

        let nodes = self.resolve_nodes()?;
        let checks = self.resolve_checks()?;
        let calls = self.resolve_calls()?;
        let projection_roots = self.projection_origins(expression, &nodes)?;
        let analysis = ExpressionAnalysis {
            result,
            boundary: expected.map(|port| self.copy_port(port)).transpose()?,
            nodes,
            checks,
            calls,
            projection_roots,
        };
        analysis.stored_size(self.limits)?;
        Ok(analysis)
    }

    fn resolve_nodes(&mut self) -> Result<Vec<ExpressionNodeType>, ExpressionTypeError> {
        let mut nodes = std::mem::take(&mut self.nodes);
        for node in &mut nodes {
            node.port = self.substitute_port(&node.port, 0)?;
            node.port.to_value(
                if node.callable {
                    TypeContext::Signature
                } else {
                    TypeContext::Value
                },
                self.limits,
            )?;
        }
        nodes.sort_unstable_by(|a, b| a.expression_path.cmp(&b.expression_path));
        Ok(nodes)
    }

    fn resolve_checks(&mut self) -> Result<Vec<RuntimeTypeCheck>, ExpressionTypeError> {
        let mut checks = std::mem::take(&mut self.checks);
        for check in &mut checks {
            match &mut check.kind {
                RuntimeTypeCheckKind::Projection { source, .. } => {
                    *source = self.substitute(source, 0)?;
                    source.to_value(TypeContext::Value, self.limits)?;
                },
                RuntimeTypeCheckKind::Value(port) => {
                    *port = self.substitute_port(port, 0)?;
                    port.to_value(TypeContext::Value, self.limits)?;
                },
                _ => (),
            }
        }
        checks.sort_by(|a, b| a.expression_path.cmp(&b.expression_path));
        Ok(checks)
    }

    fn resolve_calls(&mut self) -> Result<Vec<ExpressionCallType>, ExpressionTypeError> {
        let mut calls = std::mem::take(&mut self.calls);
        for call in &mut calls {
            self.resolve_call(call)?;
        }
        calls.sort_unstable_by(|a, b| a.expression_path.cmp(&b.expression_path));
        Ok(calls)
    }

    fn resolve_call(&mut self, call: &mut ExpressionCallType) -> Result<(), ExpressionTypeError> {
        for parameter in &mut call.parameters {
            *parameter = self.substitute_port(parameter, 0)?;
            parameter.to_value(TypeContext::Signature, self.limits)?;
        }
        call.returns = self.substitute_port(&call.returns, 0)?;
        call.returns.to_value(TypeContext::Value, self.limits)?;
        for callback in &mut call.callbacks {
            callback.signature = self.substitute(&callback.signature, 0)?;
            callback
                .signature
                .to_value(TypeContext::Signature, self.limits)?;
        }
        Ok(())
    }
}
