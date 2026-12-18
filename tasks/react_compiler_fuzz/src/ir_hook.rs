//! Extension hook for plugging a per-pass IR verifier into the fuzz oracle pipeline.
//!
//! `oxc_react_compiler` provides per-pass HIR, `ReactiveFunction`, and
//! post-codegen invariant verification under its `verify_ir` Cargo feature. When
//! `oxc_react_compiler_fuzz` is built with `--features verify_ir`,
//! [`default_ir_verifier`] returns [`OxcIrVerifier`], which drives
//! [`oxc_react_compiler::compile_and_verify`] and
//! [`oxc_react_compiler::lint_and_verify`]. Without the feature, verification is
//! completely compiled out (`None`, zero overhead).

use std::fmt;

use oxc_allocator::Allocator;
use oxc_ast::ast::Program;
use oxc_react_compiler::PluginOptions;
#[cfg(feature = "verify_ir")]
use oxc_react_compiler::{
    CompilerOutputMode, IrViolation, VerifyOptions, compile_and_verify, lint_and_verify,
};
use oxc_semantic::Semantic;

/// Single IR invariant failure returned by an [`IrVerifierHook`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IrVerificationFailure {
    /// Pipeline pass after which the invariant failed (e.g. `"13_optimize_for_ssr"`).
    pub pass_name: String,
    /// Function scope where the violation occurred (`"outer"`, `"inner"`, or `"outlined"`).
    pub scope: String,
    /// Stable catalog ID for the violated invariant (e.g. `"B4d"`, `"A8a"`).
    pub invariant_id: String,
    /// Human-readable description of the violation.
    pub message: String,
}

#[cfg(feature = "verify_ir")]
impl From<IrViolation> for IrVerificationFailure {
    fn from(violation: IrViolation) -> Self {
        Self {
            pass_name: violation.pass.to_owned(),
            scope: violation.scope.to_string(),
            invariant_id: violation.invariant.to_owned(),
            message: violation.message,
        }
    }
}

impl fmt::Display for IrVerificationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}:{}:{}] {}", self.pass_name, self.scope, self.invariant_id, self.message)
    }
}

/// Extension point for per-pass IR verification during fuzzing.
///
/// Invoked inside `OracleRunner`'s `catch_unwind` boundary on valid parsed inputs,
/// so both structured [`IrVerificationFailure`] results and panicking verifier
/// assertions are caught and bucketed cleanly.
pub trait IrVerifierHook: Send + Sync {
    /// Short identifier for this verifier implementation (used in diagnostics/logs).
    fn name(&self) -> &'static str;

    /// Verify IR invariants while compiling `program` with `options`.
    ///
    /// # Errors
    /// Returns one or more [`IrVerificationFailure`] entries when a pass violates
    /// a structural or semantic IR invariant.
    fn verify_ir<'a>(
        &self,
        program: &Program<'a>,
        semantic: &Semantic<'_>,
        allocator: &'a Allocator,
        options: &PluginOptions,
    ) -> Result<(), Vec<IrVerificationFailure>>;
}

/// Zero-cost no-op IR verifier available when `verify_ir` is disabled or for tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopIrVerifier;

impl IrVerifierHook for NoopIrVerifier {
    fn name(&self) -> &'static str {
        "noop"
    }

    fn verify_ir<'a>(
        &self,
        _program: &Program<'a>,
        _semantic: &Semantic<'_>,
        _allocator: &'a Allocator,
        _options: &PluginOptions,
    ) -> Result<(), Vec<IrVerificationFailure>> {
        Ok(())
    }
}

/// Per-pass HIR, `ReactiveFunction`, and post-codegen IR verifier backed by
/// `oxc_react_compiler`'s `verify_ir` feature.
#[cfg(feature = "verify_ir")]
#[derive(Debug, Default, Clone, Copy)]
pub struct OxcIrVerifier {
    verify_options: VerifyOptions,
}

#[cfg(feature = "verify_ir")]
impl OxcIrVerifier {
    /// Construct a verifier with explicit [`VerifyOptions`].
    pub const fn new(verify_options: VerifyOptions) -> Self {
        Self { verify_options }
    }

    /// Construct a verifier using [`VerifyOptions::selective()`].
    pub const fn selective() -> Self {
        Self { verify_options: VerifyOptions::selective() }
    }

    /// Construct a verifier using [`VerifyOptions::full()`].
    pub const fn full() -> Self {
        Self { verify_options: VerifyOptions::full() }
    }
}

#[cfg(feature = "verify_ir")]
impl IrVerifierHook for OxcIrVerifier {
    fn name(&self) -> &'static str {
        "oxc_react_compiler::verify_ir"
    }

    fn verify_ir<'a>(
        &self,
        program: &Program<'a>,
        semantic: &Semantic<'_>,
        allocator: &'a Allocator,
        options: &PluginOptions,
    ) -> Result<(), Vec<IrVerificationFailure>> {
        let violations = if CompilerOutputMode::from_opts(options) == CompilerOutputMode::Lint {
            let (_result, violations) =
                lint_and_verify(program, semantic, allocator, options.clone(), self.verify_options);
            violations
        } else {
            let (_result, violations) = compile_and_verify(
                program,
                semantic,
                allocator,
                options.clone(),
                self.verify_options,
            );
            violations
        };

        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations.into_iter().map(IrVerificationFailure::from).collect())
        }
    }
}

/// Return the default IR verifier hook for the current build configuration.
///
/// With `--features verify_ir`, returns [`OxcIrVerifier::selective()`].
/// Without the feature, returns `None` so default builds incur zero overhead.
#[cfg_attr(feature = "verify_ir", expect(clippy::unnecessary_wraps))]
pub fn default_ir_verifier() -> Option<Box<dyn IrVerifierHook>> {
    #[cfg(feature = "verify_ir")]
    {
        Some(Box::new(OxcIrVerifier::selective()))
    }
    #[cfg(not(feature = "verify_ir"))]
    {
        None
    }
}
