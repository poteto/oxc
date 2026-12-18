//! Bounded, explicitly documented known `HEAD` bugs in `oxc_react_compiler`.
//!
//! Each rule below corresponds to a confirmed root-cause bug documented in the
//! fuzz/PBT suite so CI smoke tests remain 100% green on `HEAD` while still
//! surfacing any new/unexpected panic, re-parse error, semantic error, or
//! unresolved reference. Remove entries as the underlying compiler bugs are fixed.

use crate::oracle::{FailureSignature, OracleKind};
use crate::profiles::FuzzProfile;

/// Match a [`FailureSignature`] against the bounded list of known `HEAD` bugs.
///
/// Returns `Some(bug_id)` if the signature matches a documented known issue, or
/// `None` if it is a new/unexpected failure.
pub fn match_known_issue(sig: &FailureSignature) -> Option<&'static str> {
    match (sig.profile, sig.oracle_kind) {
        // === Known HEAD IR invariant violations (cataloged in `tests/snapshot.rs`    ===
        // === plus two additional HEAD bugs surfaced by PBT / experimental sweeps)    ===
        //
        // Every entry is matched strictly on `(profile, pass:invariant (scope))` so any
        // unexpected pass, scope, or invariant fails immediately, and `--strict` fails on all.

        // `merge_consecutive_blocks` leaves non-monotonic evaluation orders (`A8c`), and
        // `build_reactive_function` then emits a labeled break to a non-enclosing label
        // (`E1a`), which `assert_well_formed_break_targets` rejects with an `Invariant`.
        (_, OracleKind::IrVerification)
            if matches!(
                sig.message.as_str(),
                "05_merge_consecutive_blocks:A8c (outer)"
                    | "34_build_reactive_function:E1a (outer)"
            ) =>
        {
            Some("KNOWN-IR-undefined-break-label")
        }

        // Pre-existing SSA lowering/elim-phi Invariant fixtures leaving an undefined
        // local (`B4a`) or captured context (`B4d`) reference.
        (_, OracleKind::IrVerification)
            if matches!(
                sig.message.as_str(),
                "07_eliminate_redundant_phi:B4a (outer)" | "07_eliminate_redundant_phi:B4d (outer)"
            ) =>
        {
            Some("KNOWN-IR-SSA-undef-local-or-context-ref")
        }

        // `infer_mutation_aliasing_ranges` propagates `mutable_range.end` onto aliased
        // identifiers without initializing `mutable_range.start` when the identifier is not
        // later visited as an operand of an instruction with `effects.is_some()` (or is a
        // phi at eval order 1), leaving a half-unset `[0:N]` range (`C2c`).
        (_, OracleKind::IrVerification)
            if sig.message == "16_infer_mutation_aliasing_ranges:C2c (outer)" =>
        {
            Some("KNOWN-IR-infer-aliasing-ranges-half-unset-start")
        }

        // Experimental `enable_forest` leaves a referenced non-empty scope without a
        // `Scope`/`PrunedScope` terminal on non-final switch defaults (`D4d`).
        (FuzzProfile::Experimental, OracleKind::IrVerification)
            if sig.message == "30_build_reactive_scope_terminals_hir:D4d (outer)" =>
        {
            Some("KNOWN-IR-experimental-forest-missing-scope-terminal")
        }

        _ => None,
    }
}

/// Fixtures skipped by default in fast smoke/mutation sweeps because they are
/// intentionally oversized stress fixtures for fast debug runs.
pub const KNOWN_PATHOLOGICAL_FIXTURES: [&str; 2] =
    ["cfg-many-sequential-blocks.js", "error.todo-member-expression-chain-too-long.js"];

pub fn is_known_pathological_fixture(path: &str) -> bool {
    KNOWN_PATHOLOGICAL_FIXTURES.iter().any(|name| path.ends_with(name))
}
