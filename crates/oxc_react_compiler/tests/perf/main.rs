//! Deterministic allocation-count regression tests for `oxc_react_compiler`.
//!
//! Counts are recorded per thread, so tests can run in parallel and no wall-clock timers are needed.

mod allocator;

mod aliasing_ranges;
mod bailout_gate;
mod codegen_transform;
mod lowering_env;
mod pipeline_collapse;
mod scopes_deps_promote;
mod scratch_arena;
mod ssa_rename;
mod types_validators;
