//! Library calls and callback signature constraints.
use super::*;

impl ExpressionTypeEnvironment {
    fn signature(
        &self,
        library: &Digest,
        name: &Identifier,
    ) -> Result<&FunctionSignature, ExpressionTypeError> {
        self.libraries
            .get(library)
            .ok_or(ExpressionTypeError::UnknownLibrary)?
            .function(name.as_str())
            .ok_or(ExpressionTypeError::UnknownFunction)
    }
}

impl Checker<'_> {
    #[inline(never)]
    pub(super) fn call(
        &mut self,
        library: Digest,
        name: &Identifier,
        arguments: &[Expression],
        path: &[usize],
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        let sig = self.environment.signature(&library, name)?;
        if sig.parameters().len() != arguments.len() {
            return Err(ExpressionTypeError::Arity);
        }
        let (parameters, returns) = self.instantiate(sig)?;

        let callbacks = self.arguments(&parameters, arguments, path, depth)?;
        self.account(size_of_val(path))?;
        self.account(name.as_str().len() + size_of::<ExpressionCallType>())?;
        let return_constraint = self.copy_port(&returns)?;
        self.calls.try_reserve(1).map_err(allocation)?;
        self.calls.push(ExpressionCallType {
            expression_path: path.to_vec(),
            library,
            name: name.clone(),
            parameters,
            returns: return_constraint,
            callbacks,
        });
        Ok(returns)
    }

    fn arguments(
        &mut self,
        parameters: &[Port],
        arguments: &[Expression],
        path: &[usize],
        depth: usize,
    ) -> Result<Vec<ExpressionCallbackType>, ExpressionTypeError> {
        let mut callbacks = Vec::new();
        for (i, (expected, argument)) in parameters.iter().zip(arguments).enumerate() {
            let child = self.child(path, i)?;
            if let E::FunctionRef { library, name } = argument.kind() {
                let actual = self.callback_type(library, name, expected, &child)?;
                let callback = self.callback_entry(*library, name, &actual, &child, i)?;
                callbacks.try_reserve(1).map_err(allocation)?;
                callbacks.push(callback);
                self.callback_node(&actual, child)?;
            } else {
                self.value_argument(expected, argument, &child, depth)?;
            }
        }
        Ok(callbacks)
    }

    fn value_argument(
        &mut self,
        expected: &Port,
        argument: &Expression,
        child: &[usize],
        depth: usize,
    ) -> Result<(), ExpressionTypeError> {
        let actual = self.infer(argument, child, depth + 1)?;
        self.unify(expected.value_type(), actual.value_type(), 0)?;
        self.constraint(&actual, expected, child, false)
    }

    fn callback_type(
        &mut self,
        library: &Digest,
        name: &Identifier,
        expected: &Port,
        child: &[usize],
    ) -> Result<Port, ExpressionTypeError> {
        let expected_type = self.deref(expected.value_type())?;
        if !matches!(expected_type.kind(), K::Function { .. }) {
            return Err(ExpressionTypeError::CallableAsValue);
        }

        let sig = self.environment.signature(library, name)?;
        let (params, ret) = self.instantiate(sig)?;
        let actual = Port::new(
            self.make(K::Function {
                parameters: params,
                returns: Box::new(ret),
            })?,
            true,
        );
        self.unify(&expected_type, actual.value_type(), 0)?;
        self.constraint(&actual, expected, child, true)?;

        Ok(actual)
    }

    fn callback_entry(
        &mut self,
        library: Digest,
        name: &Identifier,
        actual: &Port,
        child: &[usize],
        i: usize,
    ) -> Result<ExpressionCallbackType, ExpressionTypeError> {
        self.account(size_of::<ExpressionCallbackType>() + name.as_str().len())?;
        self.account(size_of_val(child))?;
        let signature = self.copy_type(actual.value_type())?;

        Ok(ExpressionCallbackType {
            expression_path: child.to_vec(),
            argument_index: i,
            library,
            name: name.clone(),
            signature,
        })
    }

    fn callback_node(
        &mut self,
        actual: &Port,
        child: Vec<usize>,
    ) -> Result<(), ExpressionTypeError> {
        let port = self.copy_port(actual)?;
        self.account(size_of_val(child.as_slice()))?;
        self.nodes.try_reserve(1).map_err(allocation)?;
        self.nodes.push(ExpressionNodeType {
            expression_path: child,
            port,
            callable: true,
            schema_derived: false,
        });

        Ok(())
    }
}
