//! Bound both the supplied declarations and the retained analysis.
use super::*;
use crate::record_accounting::RecordAccounting;

struct Storage<'a> {
    sizes: SignatureSizes,
    size: usize,
    limits: &'a Limits,
}

impl ExpressionAnalysis {
    pub(crate) fn stored_size(&self, limits: &Limits) -> Result<usize, ExpressionTypeError> {
        let mut storage = Storage {
            sizes: Default::default(),
            size: size_of::<Self>(),
            limits,
        };
        storage.boundary(&self.result, self.boundary.as_ref())?;
        for node in &self.nodes {
            storage.node(node)?;
        }
        for check in &self.checks {
            storage.check(check)?;
        }
        for call in &self.calls {
            storage.call(call)?;
        }
        for path in &self.projection_roots {
            storage.add(size_of_val(path.as_slice()))?;
        }
        Ok(storage.size)
    }
}

impl Storage<'_> {
    fn boundary(
        &mut self,
        result: &Port,
        expected: Option<&Port>,
    ) -> Result<(), ExpressionTypeError> {
        self.ty(result.value_type())?;
        if let Some(port) = expected {
            self.ty(port.value_type())?;
        }
        Ok(())
    }

    fn add(&mut self, bytes: usize) -> Result<(), ExpressionTypeError> {
        self.size = self
            .size
            .checked_add(bytes)
            .ok_or(ExpressionTypeError::InferenceLimit)?;
        if self.size > self.limits.max_document_bytes {
            return Err(ExpressionTypeError::InferenceLimit);
        }
        Ok(())
    }

    fn ty(&mut self, ty: &T) -> Result<(), ExpressionTypeError> {
        let size = self.sizes.measure(ty, self.limits)?;
        self.add(size)
    }

    fn node(&mut self, node: &ExpressionNodeType) -> Result<(), ExpressionTypeError> {
        self.add(size_of::<ExpressionNodeType>())?;
        self.add(size_of_val(node.expression_path.as_slice()))?;
        self.ty(node.port.value_type())
    }

    fn check(&mut self, check: &RuntimeTypeCheck) -> Result<(), ExpressionTypeError> {
        self.add(size_of::<RuntimeTypeCheck>())?;
        self.add(size_of_val(check.expression_path.as_slice()))?;
        match &check.kind {
            RuntimeTypeCheckKind::Value(port) => self.ty(port.value_type()),
            RuntimeTypeCheckKind::Projection { source, step } => {
                self.ty(source)?;
                self.step(step)
            },
            RuntimeTypeCheckKind::SchemaProjection { step, .. } => self.step(step),
            _ => Ok(()),
        }
    }

    fn step(&mut self, step: &PathStep) -> Result<(), ExpressionTypeError> {
        if let PathStep::Field(name) = step {
            self.add(name.len())?;
        }
        Ok(())
    }

    fn call(&mut self, call: &ExpressionCallType) -> Result<(), ExpressionTypeError> {
        self.add(size_of::<ExpressionCallType>())?;
        self.add(call.name.as_str().len())?;
        self.add(size_of_val(call.expression_path.as_slice()))?;
        for port in call.parameters.iter().chain(std::iter::once(&call.returns)) {
            self.add(size_of::<Port>())?;

            self.ty(port.value_type())?;
        }
        for callback in &call.callbacks {
            self.callback(callback)?;
        }
        Ok(())
    }

    fn callback(&mut self, callback: &ExpressionCallbackType) -> Result<(), ExpressionTypeError> {
        self.add(size_of::<ExpressionCallbackType>())?;
        self.add(callback.name.as_str().len())?;
        self.add(size_of_val(callback.expression_path.as_slice()))?;

        self.ty(&callback.signature)
    }
}

impl ExpressionTypeEnvironment {
    pub(super) fn validate(&self, limits: &Limits) -> Result<(), ExpressionTypeError> {
        let mut a = RecordAccounting::new(limits)?;
        a.collection(4, 0).map_err(bound)?;

        self.validate_references(&mut a, limits)?;
        a.collection(self.outcomes.len(), 1).map_err(bound)?;
        for name in &self.outcomes {
            a.text(name.as_str(), 2).map_err(bound)?;
        }

        self.validate_libraries(&mut a, limits)?;
        self.validate_templates(&mut a, limits)
    }

    fn validate_references(
        &self,
        a: &mut RecordAccounting<'_>,
        limits: &Limits,
    ) -> Result<(), ExpressionTypeError> {
        a.collection(self.references.len(), 1).map_err(bound)?;
        for (reference, port) in &self.references {
            match reference {
                ValueReference::Output { node, port } => {
                    a.text(node.as_str(), 2).map_err(bound)?;
                    a.text(port.as_str(), 2).map_err(bound)?;
                },
                ValueReference::Input(n)
                | ValueReference::ScopeOutput(n)
                | ValueReference::Carried(n)
                | ValueReference::Next(n) => a.text(n.as_str(), 2).map_err(bound)?,
            }
            a.value(&port.to_value(TypeContext::Value, limits)?, 2)
                .map_err(bound)?;
        }
        Ok(())
    }

    fn validate_libraries(
        &self,
        a: &mut RecordAccounting<'_>,
        limits: &Limits,
    ) -> Result<(), ExpressionTypeError> {
        a.collection(self.libraries.len(), 1).map_err(bound)?;
        for (id, lib) in &self.libraries {
            if *id != lib.implementation_digest() {
                return Err(ExpressionTypeError::IdentityMismatch);
            }
            a.text(&id.to_string(), 2).map_err(bound)?;
            a.value(&lib.to_value(limits)?, 2).map_err(bound)?;
            for (_, signature) in lib.functions() {
                crate::context::signature(signature)?;
            }
        }
        Ok(())
    }

    fn validate_templates(
        &self,
        a: &mut RecordAccounting<'_>,
        limits: &Limits,
    ) -> Result<(), ExpressionTypeError> {
        a.collection(self.templates.len(), 1).map_err(bound)?;
        for (id, template) in &self.templates {
            if *id != template.digest(limits)? {
                return Err(ExpressionTypeError::IdentityMismatch);
            }
            a.text(&id.to_string(), 2).map_err(bound)?;
            a.value(&template.to_value(limits)?, 2).map_err(bound)?;
            crate::context::template(template)?;
        }
        Ok(())
    }
}
