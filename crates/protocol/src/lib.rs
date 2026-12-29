//! Experimental, transport-independent execution contracts.
//! Validation and admission do not launch processes or provide isolation.

mod admission;
mod lifecycle;
mod request;

pub use admission::{AdmissionError, BackendCapabilities, OperatorPolicy, admit};
pub use lifecycle::{ExecutionState, TransitionError};
pub use request::{
    Isolation, Limits, MAX_ARGUMENT_BYTES, MAX_ARGUMENTS, MAX_OUTPUT_BYTES, MAX_PROGRAM_BYTES,
    MAX_REQUEST_BYTES, MAX_TIMEOUT_MS, Network, Request, Requirements, ValidatedRequest,
    ValidationError,
};

/// Experimental semantic contract revision, not a wire protocol version.
pub const CONTRACT_REVISION: &str = "0.1-draft";
