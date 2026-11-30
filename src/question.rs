//! A host can park a request on a typed native question before admitting target work.
//!
//! The question is an ordinary native input wait on a fixed graph. Pass the
//! returned run ID only to the owning attached engine, then use the runtime's
//! authenticated `submit_reply` and `reconcile_reply` with the exact wait ID.
//! A string answer carries information only and grants no approval authority.

use crate::{compiler, runtime};
use compiler::executable::{ExecutionLimits, Identifier, cbor::Value, digest::Digest};
use runtime::{
    HostContext, RunStarted, Runtime, RuntimeError,
    execution::WaitView,
    failure::{FailureCode, RuntimeFailure},
    identity::RunId,
    records::InputValue,
};
use std::collections::BTreeMap;

const TOPIC: &str = "htlk.workflow_question";
const SOURCE: &str = r#"ir_version="0.1" graph htlk.host_question {
  inputs={prompt=json} outputs={answer=string}
  nodes{answer_question=wait(string){topic="htlk.workflow_question" timeout_ms=1800000}}
  edges{
    edge request{from=inputs.prompt to=answer_question.inputs.request}
    edge response{from=answer_question.outputs.value to=outputs.answer}
  }
}"#;
const EMPTY_CATALOGS: &[u8] = br#"{
  "tools":{"catalog_version":"0.1","mcp_protocol_version":"2025-11-25","servers":{},"schema_documents":{},"tools":[]},
  "resources":{"catalog_version":"0.1","mcp_protocol_version":"2025-11-25","servers":{},"schema_documents":{},"resources":[],"templates":[]},
  "prompts":{"catalog_version":"0.1","mcp_protocol_version":"2025-11-25","servers":{},"schema_documents":{},"prompts":[]}
}"#;

/// The fixed provider-free question graph compiled under a host's normal profile.
pub struct QuestionProgram(compiler::CompilationArtifact);

/// Exact typed inputs, absolute deadline and execution caps for one question.
pub struct QuestionRequest {
    inputs: BTreeMap<Identifier, InputValue>,
    limits: ExecutionLimits,
    deadline_ms: i64,
}

/// An authorized open question and its exact native request data.
pub struct OpenQuestion {
    /// Native addressed input wait. Its purpose remains `input`.
    pub wait: WaitView,
    /// The prompt read from the separately authorized native artifact.
    pub prompt: String,
}

impl QuestionProgram {
    /// Compile the fixed source with no provider catalog. The prompt is never source.
    ///
    /// # Errors
    /// Returns the compiler's diagnostics if the host profile cannot compile it.
    pub fn compile(compiler: &compiler::Compiler) -> Result<Self, compiler::CompilationFailure> {
        let catalogs =
            compiler::MCPCatalogInputs::from_json(EMPTY_CATALOGS, &compiler.config().limits)?;
        Ok(Self(
            compiler.compile_source(SOURCE, &catalogs)?.into_artifact(),
        ))
    }

    /// The exact graph identity the host can freeze with admission.
    pub fn fingerprint(&self) -> Digest {
        self.0.fingerprint
    }

    /// Expose the original deterministic envelope for ordinary public registration or retention.
    pub fn executable_bytes(&self) -> &[u8] {
        &self.0.executable_bytes
    }

    /// Bind a nonempty prompt to a host-selected absolute epoch-millisecond deadline.
    /// The host can lower the processing timeout further; neither cap extends the
    /// native runtime profile. Admission and replay use the same frozen values.
    ///
    /// # Errors
    /// Returns invalid prompt, timeout or deadline arguments.
    pub fn request(
        prompt: String,
        deadline_ms: i64,
        max_time_ms: u64,
    ) -> Result<QuestionRequest, RuntimeError> {
        if prompt.trim().is_empty() || prompt.len() > 32_768 || deadline_ms <= 0 {
            return Err(input_error());
        }
        let limits = ExecutionLimits::new()
            .with_timeout_ms(max_time_ms)
            .map_err(|_| input_error())?
            .with_max_concurrency(1)
            .map_err(|_| input_error())?
            .with_max_mcp_calls(0)
            .map_err(|_| input_error())?;
        Ok(QuestionRequest {
            inputs: BTreeMap::from([(prompt_port(), InputValue::Inline(Value::Text(prompt)))]),
            limits,
            deadline_ms,
        })
    }

    /// Calculate the ordinary absolute native admission digest before submitting.
    ///
    /// # Errors
    /// Returns native ingress errors for an out-of-bounds request.
    pub fn request_digest(
        &self,
        runtime: &Runtime,
        actor: &HostContext,
        request: &QuestionRequest,
    ) -> Result<Digest, RuntimeError> {
        runtime.start_run_request_digest(
            actor,
            self.fingerprint(),
            &request.inputs,
            Some(&request.limits),
            Some(request.deadline_ms),
        )
    }

    /// Independently register the compiler envelope and admit the question.
    /// Admission launches no engine. The host still owns placement, active
    /// processing accounting, and custody of the admitted run ID.
    ///
    /// # Errors
    /// Returns current authorization, independent envelope admission, deadline,
    /// idempotency, or durable storage errors.
    pub async fn start(
        &self,
        runtime: &Runtime,
        actor: &HostContext,
        request: &QuestionRequest,
        key: &str,
    ) -> Result<RunStarted, RuntimeError> {
        if let Some(original) = self.reconcile(runtime, actor, request, key).await? {
            return Ok(original);
        }
        runtime
            .register_graph(actor, self.executable_bytes(), &[])
            .await?;
        runtime
            .start_run_not_after(
                actor,
                self.fingerprint(),
                &request.inputs,
                key,
                Some(&request.limits),
                request.deadline_ms,
            )
            .await
    }

    /// Look up the exact native admission without starting or attaching work.
    /// Absence is not proof that an uncertain admission did not commit.
    ///
    /// # Errors
    /// Returns current authorization, conflicting identity, or native lookup errors.
    pub async fn reconcile(
        &self,
        runtime: &Runtime,
        actor: &HostContext,
        request: &QuestionRequest,
        key: &str,
    ) -> Result<Option<RunStarted>, RuntimeError> {
        runtime
            .reconcile_run_start(
                actor,
                self.fingerprint(),
                &request.inputs,
                key,
                Some(&request.limits),
                Some(request.deadline_ms),
            )
            .await
    }

    /// Inspect the host's previously bound question run, using both current run
    /// and artifact authorization. A topic alone cannot identify a question.
    ///
    /// # Errors
    /// Returns native read errors, a different graph or request, or inconsistent
    /// wait evidence. No wait is returned before it opens or after it closes.
    pub async fn inspect_open(
        &self,
        runtime: &Runtime,
        reader: &HostContext,
        run: &RunId,
        request: &QuestionRequest,
    ) -> Result<Option<OpenQuestion>, RuntimeError> {
        let observed = runtime.inspect_run(reader, run).await?;
        if observed.header.fingerprint != self.fingerprint() || !observed.extensions.is_empty() {
            return Err(input_error());
        }
        let mut waits = observed.waits.into_iter();
        let Some(wait) = waits.next() else {
            return Ok(None);
        };
        if waits.next().is_some()
            || wait.purpose != "input"
            || wait.topic != TOPIC
            || wait.generation != 0
            || wait.scope_instance_id != observed.header.root_scope
            || wait.expires_at > request.deadline_ms
            || wait.state != "open"
        {
            return Err(input_error());
        }
        let artifact = runtime
            .read_artifact(reader, wait.request_artifact_id.ok_or_else(input_error)?)
            .await?;
        let Some(InputValue::Inline(Value::Text(expected))) = request.inputs.get(&prompt_port())
        else {
            return Err(input_error());
        };
        if !matches!(&artifact.value, Value::Text(text) if text == expected) {
            return Err(input_error());
        }
        Ok(Some(OpenQuestion {
            wait,
            prompt: expected.clone(),
        }))
    }
}

fn prompt_port() -> Identifier {
    "prompt".parse().expect("fixed question input name")
}

fn input_error() -> RuntimeError {
    RuntimeFailure::new(FailureCode::Input).into()
}
