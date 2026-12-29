//! Synchronous in-process orchestration for trusted backend implementations.
//! This crate has no platform backend, shell parser, OS sandbox, durable journal, or wire
//! service is provided by this milestone. Backend evidence must be verified.

mod capture;
mod evidence;

pub use capture::{CaptureBuffer, CapturedOutput, InvalidCaptureLimit, Stream};
pub use evidence::{
    CleanupEvidence, ConfigStatus, ConfiguredResourceLimits, MetricObservation,
    ObservedResourceMetrics, ResourceEvidence,
};

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use aer_protocol::{
    AdmissionError, BackendCapabilities, ExecutionState, Limits, OperatorPolicy, Request,
    Requirements, ValidatedRequest, ValidationError, admit,
};

/// Monotonic, shareable cancellation intent. Cancellation is not evidence
/// that a process has stopped.
#[derive(Debug, Clone, Default)]
pub struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

pub struct ExecutionControl<'a> {
    deadline: Instant,
    cancellation: &'a CancellationToken,
}

impl<'a> ExecutionControl<'a> {
    pub fn new(deadline: Instant, cancellation: &'a CancellationToken) -> Self {
        Self {
            deadline,
            cancellation,
        }
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub fn deadline_elapsed(&self) -> bool {
        Instant::now() >= self.deadline
    }

    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    Code(i32),
    Signal(i32),
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotStarted {
    SpawnFailed,
    Cancelled,
    DeadlineElapsed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Termination {
    Exited(ExitReason),
    Cancelled,
    TimedOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cleanup {
    Confirmed,
    Unconfirmed,
}

#[derive(Debug)]
pub enum Output {
    Unavailable,
    Captured(CapturedOutput),
}

/// A trusted backend must distinguish known non-execution, known termination
/// with cleanup evidence, and uncertain execution. Never fabricate evidence.
#[derive(Debug)]
pub enum BackendReport {
    NotStarted(NotStarted),
    Terminated {
        termination: Termination,
        cleanup: Cleanup,
        output: Output,
    },
    Indeterminate {
        output: Output,
    },
}

/// Combined execution report and structured resource evidence returned by a
/// backend implementation.
#[derive(Debug)]
pub struct BackendOutcome {
    pub report: BackendReport,
    pub resources: ResourceEvidence,
}

impl From<BackendReport> for BackendOutcome {
    fn from(report: BackendReport) -> Self {
        Self {
            report,
            resources: ResourceEvidence::not_requested(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uncertainty {
    BackendIndeterminate,
    CleanupUnconfirmed,
    OutputBudgetViolated,
    ContradictoryControlReport,
}

impl fmt::Display for Uncertainty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::BackendIndeterminate => "backend reported an indeterminate outcome",
            Self::CleanupUnconfirmed => "required process cleanup could not be confirmed",
            Self::OutputBudgetViolated => "backend output exceeded the requested retention budget",
            Self::ContradictoryControlReport => {
                "backend reported cancellation or timeout without matching control evidence"
            }
        };
        f.write_str(msg)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    NotStarted(NotStarted),
    Terminated(Termination),
    Indeterminate(Uncertainty),
}

impl Outcome {
    pub fn state(self) -> ExecutionState {
        match self {
            Self::NotStarted(NotStarted::SpawnFailed) => ExecutionState::SpawnFailed,
            Self::NotStarted(NotStarted::Cancelled) | Self::Terminated(Termination::Cancelled) => {
                ExecutionState::Cancelled
            }
            Self::NotStarted(NotStarted::DeadlineElapsed)
            | Self::Terminated(Termination::TimedOut) => ExecutionState::TimedOut,
            Self::Terminated(Termination::Exited(_)) => ExecutionState::Exited,
            Self::Indeterminate(_) => ExecutionState::Indeterminate,
        }
    }

    /// Only describes observed exit code and confirmed cleanup; does not
    /// establish task correctness, isolation, or complete output.
    pub fn exited_zero(self) -> bool {
        self == Self::Terminated(Termination::Exited(ExitReason::Code(0)))
    }
}

/// Local receipt, not a signed attestation or portable wire record.
/// The ID is monotonic within one Runtime instance only.
#[derive(Debug)]
pub struct Receipt {
    operation_id: u64,
    backend_id: &'static str,
    state: ExecutionState,
    outcome: Outcome,
    cleanup: CleanupEvidence,
    output: Output,
    resources: ResourceEvidence,
    elapsed: Duration,
    cancellation_requested: bool,
    deadline_elapsed: bool,
    limits: Limits,
    requirements: Requirements,
    capabilities: BackendCapabilities,
    operator_policy: OperatorPolicy,
}

impl Receipt {
    pub fn operation_id(&self) -> u64 {
        self.operation_id
    }

    pub fn backend_id(&self) -> &'static str {
        self.backend_id
    }

    pub fn state(&self) -> ExecutionState {
        self.state
    }

    pub fn outcome(&self) -> Outcome {
        self.outcome
    }

    pub fn cleanup(&self) -> CleanupEvidence {
        self.cleanup
    }

    pub fn output(&self) -> &Output {
        &self.output
    }

    pub fn resources(&self) -> &ResourceEvidence {
        &self.resources
    }

    pub fn elapsed(&self) -> Duration {
        self.elapsed
    }

    pub fn cancellation_requested(&self) -> bool {
        self.cancellation_requested
    }

    pub fn deadline_elapsed(&self) -> bool {
        self.deadline_elapsed
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn requirements(&self) -> Requirements {
        self.requirements
    }

    pub fn capabilities(&self) -> BackendCapabilities {
        self.capabilities
    }

    pub fn operator_policy(&self) -> OperatorPolicy {
        self.operator_policy
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    InvalidRequest(ValidationError),
    Admission(AdmissionError),
    Authorization(AuthorizationError),
    OperationIdExhausted,
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(err) => write!(f, "invalid request: {err}"),
            Self::Admission(err) => write!(f, "admission rejected: {err}"),
            Self::Authorization(err) => write!(f, "authorization rejected: {err}"),
            Self::OperationIdExhausted => f.write_str("runtime operation ID sequence exhausted"),
        }
    }
}

impl std::error::Error for Rejection {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidRequest(err) => Some(err),
            Self::Admission(err) => Some(err),
            Self::Authorization(err) => Some(err),
            Self::OperationIdExhausted => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationError {
    ProgramNotAllowed,
    ArgumentsUnsupported,
    BackendUnavailable,
}

impl fmt::Display for AuthorizationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::ProgramNotAllowed => "program alias is not authorized by operator configuration",
            Self::ArgumentsUnsupported => "arguments exceed backend platform constraints",
            Self::BackendUnavailable => "backend instance is unavailable or quarantined",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for AuthorizationError {}

/// Implementations are trusted code, not untrusted plugins. A declaration
/// does not prove that a capability is enforced. A native supervisor must
/// enforce deadlines, cancellation, memory bounds and cleanup itself. It
/// must additionally authorize executable identity, cwd and environment
/// before launch. This synchronous layer cannot preempt a blocked backend.
pub trait Backend {
    /// Static diagnostic identifier for this backend implementation.
    fn identity(&self) -> &'static str {
        "unspecified"
    }

    /// Operator-configured backend resource limits, if any, reported even when
    /// execution stops before dispatch.
    fn requested_resources(&self) -> Option<ConfiguredResourceLimits> {
        None
    }

    fn capabilities(&self) -> BackendCapabilities;

    /// Authorize the validated request against operator-controlled configuration.
    fn authorize(&self, request: &ValidatedRequest) -> Result<(), AuthorizationError>;

    fn execute(
        &mut self,
        request: &ValidatedRequest,
        control: &ExecutionControl<'_>,
    ) -> BackendReport;

    /// Execute and return structured resource evidence alongside the portable
    /// [`BackendReport`]. Backends that do not override this method report
    /// [`ResourceEvidence::not_requested`].
    fn execute_with_evidence(
        &mut self,
        request: &ValidatedRequest,
        control: &ExecutionControl<'_>,
    ) -> BackendOutcome {
        BackendOutcome::from(self.execute(request, control))
    }
}

/// One request at a time. Backend and policy are operator-supplied, never
/// selected by fields of an agent request. No retry or fallback is implicit.
pub struct Runtime<B> {
    backend: B,
    policy: OperatorPolicy,
    next_id: u64,
}

impl<B: Backend> Runtime<B> {
    pub fn new(backend: B, policy: OperatorPolicy) -> Self {
        Self {
            backend,
            policy,
            next_id: 1,
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn policy(&self) -> OperatorPolicy {
        self.policy
    }

    pub fn execute(
        &mut self,
        request: Request,
        cancellation: &CancellationToken,
    ) -> Result<Receipt, Rejection> {
        let request = request.validate().map_err(Rejection::InvalidRequest)?;
        let capabilities = self.backend.capabilities();
        admit(&request, capabilities, self.policy).map_err(Rejection::Admission)?;
        self.backend
            .authorize(&request)
            .map_err(Rejection::Authorization)?;

        let operation_id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(Rejection::OperationIdExhausted)?;
        let backend_id = self.backend.identity();
        let limits = request.limits();
        let started = Instant::now();
        let deadline = started
            .checked_add(Duration::from_millis(limits.timeout_ms))
            .unwrap_or(started);
        let control = ExecutionControl {
            deadline,
            cancellation,
        };

        let backend_outcome = if control.is_cancelled() {
            BackendOutcome {
                report: BackendReport::NotStarted(NotStarted::Cancelled),
                resources: ResourceEvidence::requested_not_started(
                    self.backend.requested_resources(),
                ),
            }
        } else if control.deadline_elapsed() {
            BackendOutcome {
                report: BackendReport::NotStarted(NotStarted::DeadlineElapsed),
                resources: ResourceEvidence::requested_not_started(
                    self.backend.requested_resources(),
                ),
            }
        } else {
            self.backend.execute_with_evidence(&request, &control)
        };

        let returned = Instant::now();
        let cancellation_requested = control.is_cancelled();
        let deadline_elapsed = returned >= control.deadline();
        let (outcome, cleanup, output) = normalize(
            backend_outcome.report,
            limits.output_bytes,
            cancellation_requested,
            deadline_elapsed,
        );
        let state = advance_lifecycle(outcome);
        Ok(Receipt {
            operation_id,
            backend_id,
            state,
            outcome,
            cleanup,
            output,
            resources: backend_outcome.resources,
            elapsed: returned.saturating_duration_since(started),
            cancellation_requested,
            deadline_elapsed,
            limits,
            requirements: request.requirements(),
            capabilities,
            operator_policy: self.policy,
        })
    }
}

/// Drive the protocol's explicit state machine to guarantee every emitted
/// receipt reaches a legal terminal state from Accepted.
fn advance_lifecycle(outcome: Outcome) -> ExecutionState {
    let accepted = ExecutionState::Accepted;
    let target = outcome.state();
    match outcome {
        Outcome::NotStarted(_) | Outcome::Indeterminate(_) => accepted
            .transition(target)
            .unwrap_or(ExecutionState::Indeterminate),
        Outcome::Terminated(_) => accepted
            .transition(ExecutionState::Running)
            .and_then(|running| running.transition(target))
            .unwrap_or(ExecutionState::Indeterminate),
    }
}

fn normalize(
    report: BackendReport,
    budget: usize,
    cancellation_requested: bool,
    deadline_elapsed: bool,
) -> (Outcome, CleanupEvidence, Output) {
    let (mut outcome, mut cleanup, output) = match report {
        BackendReport::NotStarted(reason) => (
            Outcome::NotStarted(reason),
            CleanupEvidence::NotApplicable,
            Output::Unavailable,
        ),
        BackendReport::Terminated {
            termination,
            cleanup: Cleanup::Confirmed,
            output,
        } => (
            Outcome::Terminated(termination),
            CleanupEvidence::Confirmed,
            output,
        ),
        BackendReport::Terminated {
            cleanup: Cleanup::Unconfirmed,
            output,
            ..
        } => (
            Outcome::Indeterminate(Uncertainty::CleanupUnconfirmed),
            CleanupEvidence::Unconfirmed,
            output,
        ),
        BackendReport::Indeterminate { output } => (
            Outcome::Indeterminate(Uncertainty::BackendIndeterminate),
            CleanupEvidence::Unconfirmed,
            output,
        ),
    };

    if matches!(&output, Output::Captured(captured) if captured.retained_bytes() > budget) {
        return (
            Outcome::Indeterminate(Uncertainty::OutputBudgetViolated),
            CleanupEvidence::Unconfirmed,
            Output::Unavailable,
        );
    }

    let contradictory = match outcome {
        Outcome::NotStarted(NotStarted::Cancelled)
        | Outcome::Terminated(Termination::Cancelled) => !cancellation_requested,
        Outcome::NotStarted(NotStarted::DeadlineElapsed)
        | Outcome::Terminated(Termination::TimedOut) => !deadline_elapsed,
        _ => false,
    };
    if contradictory {
        outcome = Outcome::Indeterminate(Uncertainty::ContradictoryControlReport);
        cleanup = CleanupEvidence::Unconfirmed;
    }
    (outcome, cleanup, output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aer_protocol::{Isolation, Network};

    struct Scripted {
        capabilities: BackendCapabilities,
        report: Option<BackendReport>,
        calls: usize,
    }

    impl Backend for Scripted {
        fn identity(&self) -> &'static str {
            "scripted-test-backend"
        }

        fn capabilities(&self) -> BackendCapabilities {
            self.capabilities
        }

        fn authorize(&self, request: &ValidatedRequest) -> Result<(), AuthorizationError> {
            if request.program() == "fixture" {
                Ok(())
            } else {
                Err(AuthorizationError::ProgramNotAllowed)
            }
        }

        fn execute(
            &mut self,
            request: &ValidatedRequest,
            _control: &ExecutionControl<'_>,
        ) -> BackendReport {
            self.calls += 1;
            assert_eq!(request.program(), "fixture");
            assert_eq!(request.args(), ["", "a b", "; $HOME"]);
            self.report.take().expect("one backend call per request")
        }
    }

    fn capabilities() -> BackendCapabilities {
        BackendCapabilities {
            direct_exec: true,
            process_tree_cleanup: true,
            cooperative_process_group: false,
            filesystem_isolation: true,
            network_deny: true,
            max_timeout_ms: 30_000,
            max_output_bytes: 64,
        }
    }

    fn request() -> Request {
        Request {
            program: "fixture".into(),
            args: vec!["".into(), "a b".into(), "; $HOME".into()],
            requirements: Requirements::default(),
            limits: Limits {
                timeout_ms: 30_000,
                output_bytes: 8,
            },
        }
    }

    fn runtime(report: BackendReport) -> Runtime<Scripted> {
        Runtime::new(
            Scripted {
                capabilities: capabilities(),
                report: Some(report),
                calls: 0,
            },
            OperatorPolicy::default(),
        )
    }

    fn captured(bytes: &[u8]) -> Output {
        let mut buffer = CaptureBuffer::new(64).unwrap();
        buffer.push(Stream::Stdout, bytes);
        Output::Captured(buffer.finish(true))
    }

    fn exited(code: i32, cleanup: Cleanup, output: Output) -> BackendReport {
        BackendReport::Terminated {
            termination: Termination::Exited(ExitReason::Code(code)),
            cleanup,
            output,
        }
    }

    #[test]
    fn validation_failure_never_dispatches() {
        let mut runtime = runtime(BackendReport::NotStarted(NotStarted::SpawnFailed));
        let mut request = request();
        request.program.clear();
        let error = runtime
            .execute(request, &CancellationToken::default())
            .unwrap_err();
        assert_eq!(
            error,
            Rejection::InvalidRequest(ValidationError::EmptyProgram)
        );
        assert_eq!(runtime.backend.calls, 0);
    }

    #[test]
    fn authorization_rejection_never_dispatches() {
        let mut runtime = runtime(BackendReport::NotStarted(NotStarted::SpawnFailed));
        let mut request = request();
        request.program = "not-approved".into();
        assert_eq!(
            runtime
                .execute(request, &CancellationToken::default())
                .unwrap_err(),
            Rejection::Authorization(AuthorizationError::ProgramNotAllowed)
        );
        assert_eq!(runtime.backend.calls, 0);
        assert_eq!(runtime.next_id, 1);
    }

    #[test]
    fn policy_rejection_never_dispatches() {
        let mut runtime = runtime(BackendReport::NotStarted(NotStarted::SpawnFailed));
        let mut request = request();
        request.requirements = Requirements {
            isolation: Isolation::TrustedLocal,
            network: Network::Inherit,
        };
        assert_eq!(
            runtime
                .execute(request, &CancellationToken::default())
                .unwrap_err(),
            Rejection::Admission(AdmissionError::TrustedLocalForbidden)
        );
        assert_eq!(runtime.backend.calls, 0);
    }

    #[test]
    fn missing_cleanup_capability_never_dispatches() {
        let mut runtime = runtime(BackendReport::NotStarted(NotStarted::SpawnFailed));
        runtime.backend.capabilities.process_tree_cleanup = false;
        assert_eq!(
            runtime
                .execute(request(), &CancellationToken::default())
                .unwrap_err(),
            Rejection::Admission(AdmissionError::ProcessTreeCleanupUnsupported)
        );
        assert_eq!(runtime.backend.calls, 0);
    }

    #[test]
    fn shared_precancellation_never_dispatches() {
        let mut runtime = runtime(BackendReport::NotStarted(NotStarted::SpawnFailed));
        let token = CancellationToken::default();
        let cloned = token.clone();
        cloned.cancel();
        let receipt = runtime.execute(request(), &token).unwrap();
        assert_eq!(
            receipt.outcome(),
            Outcome::NotStarted(NotStarted::Cancelled)
        );
        assert_eq!(receipt.outcome().state(), ExecutionState::Cancelled);
        assert_eq!(receipt.cleanup(), CleanupEvidence::NotApplicable);
        assert_eq!(
            receipt.resources().config_status,
            ConfigStatus::NotRequested
        );
        assert_eq!(receipt.resources().observed, MetricObservation::Unavailable);
        assert_eq!(runtime.backend.calls, 0);
        assert!(matches!(receipt.output(), Output::Unavailable));
    }

    #[test]
    fn confirmed_exit_preserves_raw_output_and_evidence() {
        let mut runtime = runtime(exited(0, Cleanup::Confirmed, captured(&[0, 255])));
        let receipt = runtime
            .execute(request(), &CancellationToken::default())
            .unwrap();
        assert_eq!(receipt.operation_id(), 1);
        assert_eq!(receipt.backend_id(), "scripted-test-backend");
        assert_eq!(receipt.state(), ExecutionState::Exited);
        assert_eq!(receipt.cleanup(), CleanupEvidence::Confirmed);
        assert_eq!(receipt.outcome().state(), ExecutionState::Exited);
        assert!(receipt.outcome().exited_zero());
        assert!(!receipt.cancellation_requested());
        assert!(!receipt.deadline_elapsed());
        assert_eq!(receipt.limits(), request().limits);
        assert_eq!(receipt.requirements(), request().requirements);
        assert_eq!(receipt.capabilities(), capabilities());
        assert_eq!(receipt.operator_policy(), OperatorPolicy::default());
        let Output::Captured(output) = receipt.output() else {
            panic!("expected capture");
        };
        assert_eq!(output.stdout(), &[0, 255]);
        assert_eq!(runtime.backend.calls, 1);
    }

    #[test]
    fn nonzero_exit_is_not_success_and_is_not_replayed() {
        let mut runtime = runtime(exited(7, Cleanup::Confirmed, Output::Unavailable));
        let receipt = runtime
            .execute(request(), &CancellationToken::default())
            .unwrap();
        assert_eq!(
            receipt.outcome(),
            Outcome::Terminated(Termination::Exited(ExitReason::Code(7)))
        );
        assert!(!receipt.outcome().exited_zero());
        assert_eq!(runtime.backend.calls, 1);
    }

    #[test]
    fn unconfirmed_cleanup_cannot_report_success() {
        let mut runtime = runtime(exited(0, Cleanup::Unconfirmed, captured(b"ok")));
        let receipt = runtime
            .execute(request(), &CancellationToken::default())
            .unwrap();
        assert_eq!(
            receipt.outcome(),
            Outcome::Indeterminate(Uncertainty::CleanupUnconfirmed)
        );
        assert_eq!(receipt.cleanup(), CleanupEvidence::Unconfirmed);
        assert!(!receipt.outcome().exited_zero());
        assert_eq!(runtime.backend.calls, 1);
    }

    #[test]
    fn excessive_backend_output_is_discarded() {
        let mut runtime = runtime(exited(0, Cleanup::Confirmed, captured(b"123456789")));
        let receipt = runtime
            .execute(request(), &CancellationToken::default())
            .unwrap();
        assert_eq!(
            receipt.outcome(),
            Outcome::Indeterminate(Uncertainty::OutputBudgetViolated)
        );
        assert!(matches!(receipt.output(), Output::Unavailable));
        assert_eq!(runtime.backend.calls, 1);
    }

    #[test]
    fn unknown_outcome_preserves_partial_output_but_never_replays() {
        let mut buffer = CaptureBuffer::new(8).unwrap();
        buffer.push(Stream::Stderr, b"partial");
        let mut runtime = runtime(BackendReport::Indeterminate {
            output: Output::Captured(buffer.finish(false)),
        });
        let receipt = runtime
            .execute(request(), &CancellationToken::default())
            .unwrap();
        assert_eq!(
            receipt.outcome(),
            Outcome::Indeterminate(Uncertainty::BackendIndeterminate)
        );
        let Output::Captured(output) = receipt.output() else {
            panic!("expected partial capture");
        };
        assert!(!output.is_lossless());
        assert_eq!(runtime.backend.calls, 1);
    }

    #[test]
    fn control_claims_require_matching_intent_or_elapsed_deadline() {
        for (reason, cancelled, timed_out) in [
            (NotStarted::Cancelled, false, false),
            (NotStarted::DeadlineElapsed, false, false),
        ] {
            let (outcome, cleanup, _) =
                normalize(BackendReport::NotStarted(reason), 8, cancelled, timed_out);
            assert_eq!(
                outcome,
                Outcome::Indeterminate(Uncertainty::ContradictoryControlReport)
            );
            assert_eq!(cleanup, CleanupEvidence::Unconfirmed);
        }
        let (outcome, cleanup, _) = normalize(
            BackendReport::NotStarted(NotStarted::DeadlineElapsed),
            8,
            false,
            true,
        );
        assert_eq!(outcome.state(), ExecutionState::TimedOut);
        assert_eq!(cleanup, CleanupEvidence::NotApplicable);
        let (outcome, cleanup, _) = normalize(
            BackendReport::Terminated {
                termination: Termination::Cancelled,
                cleanup: Cleanup::Confirmed,
                output: Output::Unavailable,
            },
            8,
            true,
            false,
        );
        assert_eq!(outcome.state(), ExecutionState::Cancelled);
        assert_eq!(cleanup, CleanupEvidence::Confirmed);
    }

    #[test]
    fn ids_are_local_monotonic_and_never_wrap() {
        let mut runtime = runtime(BackendReport::NotStarted(NotStarted::SpawnFailed));
        let token = CancellationToken::default();
        assert_eq!(
            runtime.execute(request(), &token).unwrap().operation_id(),
            1
        );
        runtime.backend.report = Some(BackendReport::NotStarted(NotStarted::SpawnFailed));
        assert_eq!(
            runtime.execute(request(), &token).unwrap().operation_id(),
            2
        );
        runtime.next_id = u64::MAX;
        assert_eq!(
            runtime.execute(request(), &token).unwrap_err(),
            Rejection::OperationIdExhausted
        );
        assert_eq!(runtime.backend.calls, 2);
    }

    #[test]
    fn contradictory_terminated_control_claims_become_indeterminate() {
        let (outcome, cleanup, _) = normalize(
            BackendReport::Terminated {
                termination: Termination::Cancelled,
                cleanup: Cleanup::Confirmed,
                output: Output::Unavailable,
            },
            8,
            false,
            false,
        );
        assert_eq!(
            outcome,
            Outcome::Indeterminate(Uncertainty::ContradictoryControlReport)
        );
        assert_eq!(cleanup, CleanupEvidence::Unconfirmed);
        let (outcome, cleanup, _) = normalize(
            BackendReport::Terminated {
                termination: Termination::TimedOut,
                cleanup: Cleanup::Confirmed,
                output: Output::Unavailable,
            },
            8,
            false,
            false,
        );
        assert_eq!(
            outcome,
            Outcome::Indeterminate(Uncertainty::ContradictoryControlReport)
        );
        assert_eq!(cleanup, CleanupEvidence::Unconfirmed);
    }

    #[test]
    fn excessive_output_is_discarded_even_when_indeterminate_or_unconfirmed() {
        for report in [
            BackendReport::Indeterminate {
                output: captured(b"123456789"),
            },
            exited(0, Cleanup::Unconfirmed, captured(b"123456789")),
        ] {
            let (outcome, cleanup, output) = normalize(report, 8, false, false);
            assert_eq!(
                outcome,
                Outcome::Indeterminate(Uncertainty::OutputBudgetViolated)
            );
            assert_eq!(cleanup, CleanupEvidence::Unconfirmed);
            assert!(matches!(output, Output::Unavailable));
        }
    }

    #[test]
    fn signal_and_other_exit_reasons_are_not_exited_zero_and_reach_exited_state() {
        for reason in [ExitReason::Signal(9), ExitReason::Other] {
            let outcome = Outcome::Terminated(Termination::Exited(reason));
            assert!(!outcome.exited_zero());
            assert_eq!(advance_lifecycle(outcome), ExecutionState::Exited);
            assert!(advance_lifecycle(outcome).is_terminal());
        }
    }

    #[test]
    fn error_types_format_and_preserve_error_sources() {
        let rejection = Rejection::Authorization(AuthorizationError::BackendUnavailable);
        assert!(rejection.to_string().contains("quarantined"));
        assert!(std::error::Error::source(&rejection).is_some());
        assert!(std::error::Error::source(&Rejection::OperationIdExhausted).is_none());
    }

    #[test]
    fn runtime_preserves_structured_resource_and_cleanup_evidence() {
        struct ResourceScripted {
            limits: ConfiguredResourceLimits,
            outcome: Option<BackendOutcome>,
            quarantined: bool,
        }

        impl Backend for ResourceScripted {
            fn identity(&self) -> &'static str {
                "resource-scripted"
            }

            fn requested_resources(&self) -> Option<ConfiguredResourceLimits> {
                Some(self.limits)
            }

            fn capabilities(&self) -> BackendCapabilities {
                capabilities()
            }

            fn authorize(&self, request: &ValidatedRequest) -> Result<(), AuthorizationError> {
                if self.quarantined {
                    return Err(AuthorizationError::BackendUnavailable);
                }
                if request.program() == "fixture" {
                    Ok(())
                } else {
                    Err(AuthorizationError::ProgramNotAllowed)
                }
            }

            fn execute(
                &mut self,
                request: &ValidatedRequest,
                control: &ExecutionControl<'_>,
            ) -> BackendReport {
                self.execute_with_evidence(request, control).report
            }

            fn execute_with_evidence(
                &mut self,
                _request: &ValidatedRequest,
                _control: &ExecutionControl<'_>,
            ) -> BackendOutcome {
                let outcome = self.outcome.take().expect("scripted outcome");
                if matches!(
                    outcome.report,
                    BackendReport::Terminated {
                        cleanup: Cleanup::Unconfirmed,
                        ..
                    } | BackendReport::Indeterminate { .. }
                ) {
                    self.quarantined = true;
                }
                outcome
            }
        }

        let limits = ConfiguredResourceLimits {
            cpu_millis: Some(500),
            cpu_rate_percent: None,
            memory_bytes: Some(64 * 1024 * 1024),
            max_tasks: Some(4),
        };
        let mut rt = Runtime::new(
            ResourceScripted {
                limits,
                outcome: None,
                quarantined: false,
            },
            OperatorPolicy::default(),
        );

        // Pre-cancellation preserves requested limits while marking config NotRequested.
        let cancelled = CancellationToken::default();
        cancelled.cancel();
        let receipt = rt.execute(request(), &cancelled).unwrap();
        assert_eq!(receipt.cleanup(), CleanupEvidence::NotApplicable);
        assert_eq!(receipt.resources().requested, Some(limits));
        assert_eq!(
            receipt.resources().config_status,
            ConfigStatus::NotRequested
        );
        assert_eq!(receipt.resources().configured, None);
        assert_eq!(receipt.resources().observed, MetricObservation::Unavailable);

        // Configuration failure is distinct from configured execution.
        rt.backend.outcome = Some(BackendOutcome {
            report: BackendReport::NotStarted(NotStarted::SpawnFailed),
            resources: ResourceEvidence::configuration_failed(limits),
        });
        let token = CancellationToken::default();
        let receipt = rt.execute(request(), &token).unwrap();
        assert_eq!(
            receipt.outcome(),
            Outcome::NotStarted(NotStarted::SpawnFailed)
        );
        assert_eq!(receipt.cleanup(), CleanupEvidence::NotApplicable);
        assert_eq!(receipt.resources().config_status, ConfigStatus::Failed);
        assert_eq!(receipt.resources().configured, None);
        assert!(!rt.backend().quarantined);

        // Unconfirmed cleanup preserves metrics, marks cleanup Unconfirmed, and quarantines.
        let metrics = ObservedResourceMetrics {
            cpu_usage_us: Some(1200),
            pids_max_events: Some(1),
            ..Default::default()
        };
        rt.backend.outcome = Some(BackendOutcome {
            report: exited(0, Cleanup::Unconfirmed, captured(b"ok")),
            resources: ResourceEvidence::configured(limits, MetricObservation::Partial(metrics)),
        });
        let receipt = rt.execute(request(), &token).unwrap();
        assert_eq!(
            receipt.outcome(),
            Outcome::Indeterminate(Uncertainty::CleanupUnconfirmed)
        );
        assert_eq!(receipt.cleanup(), CleanupEvidence::Unconfirmed);
        assert_eq!(receipt.resources().config_status, ConfigStatus::Configured);
        assert_eq!(
            receipt.resources().observed,
            MetricObservation::Partial(metrics)
        );
        assert_eq!(
            rt.execute(request(), &token).unwrap_err(),
            Rejection::Authorization(AuthorizationError::BackendUnavailable)
        );
    }
}
