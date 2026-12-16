//! Accumulate possible member types and presence across a projection step.
use super::*;
struct Projection<'a> {
    path: &'a [usize],
    step: &'a PathStep,
    schema_context: &'a mut bool,
    optional: bool,
    projected: Vec<T>,
}
impl Checker<'_> {
    pub(super) fn project(
        &mut self,
        port: &Port,
        step: &PathStep,
        path: &[usize],
        depth: usize,
        schema_context: &mut bool,
    ) -> Result<Port, ExpressionTypeError> {
        self.step(depth)?;
        // Projection execution checks each intermediate for presence. Attaching
        // that obligation to the final AST node would reject a legitimate absent
        // final member after a present optional parent.
        let ty = self.deref(port.value_type())?;

        let mut result = Projection {
            path,
            step,
            schema_context,
            optional: false,
            projected: Vec::new(),
        };
        for member in alternatives(&ty) {
            self.step(depth)?;
            self.project_member(member, &mut result)?;
        }
        self.finish_projection(&ty, result)
    }
    fn finish_projection(
        &mut self,
        ty: &T,
        result: Projection<'_>,
    ) -> Result<Port, ExpressionTypeError> {
        let Projection {
            projected,
            optional,
            schema_context,
            path,
            step,
        } = result;
        if projected.is_empty() {
            return Err(ExpressionTypeError::InvalidProjection);
        }
        let source = self.copy_type(ty)?;
        self.add_check(
            path,
            RuntimeTypeCheckKind::Projection {
                source,
                step: step.clone(),
            },
        )?;
        Ok(Port::new(
            self.union(projected)?,
            !(optional || *schema_context),
        ))
    }

    fn project_member(
        &mut self,
        member: &T,
        result: &mut Projection<'_>,
    ) -> Result<(), ExpressionTypeError> {
        match (member.kind(), result.step) {
            (K::Record(fields), PathStep::Field(key)) => {
                return self.project_field(fields, key, *result.schema_context, result);
            }
            (K::Map(t), PathStep::Field(_)) | (K::List(t), PathStep::Index(_)) => {
                result.projected.push(self.copy_type(t)?)
            }
            (
                K::Builtin(
                    p @ (P::Error
                    | P::Regex
                    | P::McpResourceResult
                    | P::McpPromptResult
                    | P::McpToolResult),
                ),
                PathStep::Field(key),
            ) => {
                return self.project_builtin(*p, key, result);
            }
            (K::Builtin(P::Json), _) => {
                result.projected.push(T::builtin(P::Json));
                result.optional |= *result.schema_context;
            }
            (K::Schema(id), _) => self.project_schema(*id, result)?,
            _ => (),
        }
        Ok(())
    }
    fn project_builtin(
        &mut self,
        p: P,
        key: &str,
        result: &mut Projection<'_>,
    ) -> Result<(), ExpressionTypeError> {
        let shape = self.builtin_record(p)?;
        let K::Record(fields) = shape.kind() else {
            unreachable!("builtin record")
        };

        self.project_field(fields, key, false, result)
    }
    fn project_field(
        &mut self,
        fields: &[(String, Port)],
        key: &str,
        open: bool,
        result: &mut Projection<'_>,
    ) -> Result<(), ExpressionTypeError> {
        if let Some(p) = self.field(fields, key)? {
            result.projected.push(self.copy_type(p.value_type())?);
            result.optional |= !p.required();
        } else {
            result.optional = true;
            if open {
                result.projected.push(T::builtin(P::Json));
            }
        }
        Ok(())
    }
    fn project_schema(
        &mut self,
        id: Digest,
        result: &mut Projection<'_>,
    ) -> Result<(), ExpressionTypeError> {
        let step = result.step;
        *result.schema_context = true;
        self.add_check(
            result.path,
            RuntimeTypeCheckKind::SchemaProjection {
                schema: id,
                step: step.clone(),
            },
        )?;
        result.projected.push(if self.schemas.is_some() {
            self.schema_hint(id, std::slice::from_ref(step))?
                .value_type()
                .clone()
        } else {
            T::builtin(P::Json)
        });
        result.optional = true;

        Ok(())
    }
}
