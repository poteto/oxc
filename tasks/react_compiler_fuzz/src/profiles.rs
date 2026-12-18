//! Orthogonal `oxc_react_compiler` configuration profiles.
//!
//! Optional compiler modes (`ssr`, `gating`, `hook_guards`, `outlining`,
//! `experimental`) are kept strictly isolated into separate profiles so a panic
//! or bailout in one mode never masks bugs in another.

use std::fmt;
use std::str::FromStr;

use cow_utils::CowUtils as _;
use oxc_react_compiler::{
    CompilationMode, CompilerOutputMode, DynamicGatingConfig, EnvironmentConfig,
    ExhaustiveEffectDepsMode, ExternalFunctionConfig, GatingConfig, InstrumentationConfig,
    PluginOptions,
};

/// Orthogonal compiler profiles exercised by the fuzzer, mutator, and corpus runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FuzzProfile {
    /// Production defaults (`CompilationMode::Infer`, `Client`, `PanicThreshold::None`).
    Default,
    /// `CompilationMode::All` in client mode (mirrors snapshot harness baseline).
    AllClient,
    /// Oxlint-aligned read-only lint mode (runs both with and without
    /// `lint_skip_reactive_scope_passes`).
    Lint,
    /// Server-side rendering optimization mode (`CompilerOutputMode::Ssr`).
    Ssr,
    /// Feature-flag gating + directive-driven dynamic gating.
    Gating,
    /// Hook dispatcher guards + instrumentation emission.
    HookGuards,
    /// Function + JSX outlining, anonymous function naming, and mutable-range assertions.
    Outlining,
    /// Experimental environment flags (`enable_forest`, keyed state, derived-in-effects, etc.).
    Experimental,
}

impl FuzzProfile {
    /// Core 6 orthogonal compile profiles.
    pub const ORTHOGONAL: [Self; 6] = [
        Self::Default,
        Self::Ssr,
        Self::Gating,
        Self::HookGuards,
        Self::Outlining,
        Self::Experimental,
    ];

    /// All 8 supported profiles, including `all_client` and `lint`.
    pub const ALL: [Self; 8] = [
        Self::Default,
        Self::AllClient,
        Self::Lint,
        Self::Ssr,
        Self::Gating,
        Self::HookGuards,
        Self::Outlining,
        Self::Experimental,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AllClient => "all_client",
            Self::Lint => "lint",
            Self::Ssr => "ssr",
            Self::Gating => "gating",
            Self::HookGuards => "hook_guards",
            Self::Outlining => "outlining",
            Self::Experimental => "experimental",
        }
    }

    /// Parse a profile specification: `"orthogonal"`, `"all"`, a single name, or
    /// a comma-separated list of profile names.
    ///
    /// # Errors
    /// Returns an error message if any token is not a recognized profile name.
    pub fn parse_list(spec: &str) -> Result<Vec<Self>, String> {
        let trimmed = spec.trim();
        if trimmed.eq_ignore_ascii_case("orthogonal") {
            return Ok(Self::ORTHOGONAL.to_vec());
        }
        if trimmed.eq_ignore_ascii_case("all") {
            return Ok(Self::ALL.to_vec());
        }

        let mut profiles = Vec::new();
        for part in trimmed.split(',') {
            let token = part.trim();
            if token.is_empty() {
                continue;
            }
            let profile = Self::from_str(token)?;
            if !profiles.contains(&profile) {
                profiles.push(profile);
            }
        }
        if profiles.is_empty() {
            return Err("empty --profile specification".to_owned());
        }
        Ok(profiles)
    }

    /// Construct [`PluginOptions`] for this profile.
    ///
    /// Multi-function programs default to [`CompilationMode::Infer`] to match
    /// production defaults; pass `compilation_mode_override` when sweeping
    /// single-function fixtures that rely on `CompilationMode::All`.
    pub fn build_options(
        self,
        compilation_mode_override: Option<CompilationMode>,
    ) -> PluginOptions {
        let mode = compilation_mode_override.unwrap_or(CompilationMode::Infer);
        match self {
            Self::Default => PluginOptions { compilation_mode: mode, ..PluginOptions::default() },
            Self::AllClient => PluginOptions {
                compilation_mode: compilation_mode_override.unwrap_or(CompilationMode::All),
                environment: EnvironmentConfig {
                    validate_preserve_existing_memoization_guarantees: false,
                    ..EnvironmentConfig::default()
                },
                ..PluginOptions::default()
            },
            Self::Lint => PluginOptions {
                compilation_mode: mode,
                output_mode: Some(CompilerOutputMode::Lint),
                flow_suppressions: false,
                environment: EnvironmentConfig {
                    validate_ref_access_during_render: true,
                    validate_no_set_state_in_render: true,
                    validate_no_set_state_in_effects: true,
                    validate_no_jsx_in_try_statements: true,
                    validate_no_impure_functions_in_render: true,
                    validate_static_components: true,
                    validate_no_freezing_known_mutable_functions: true,
                    validate_no_void_use_memo: true,
                    validate_no_capitalized_calls: Some(Vec::new()),
                    validate_hooks_usage: true,
                    validate_no_derived_computations_in_effects: true,
                    validate_exhaustive_memoization_dependencies: true,
                    validate_exhaustive_effect_dependencies: ExhaustiveEffectDepsMode::All,
                    report_upstream_syntax_todos: true,
                    enable_custom_type_definition_for_reanimated: true,
                    ..EnvironmentConfig::default()
                },
                ..PluginOptions::default()
            },
            Self::Ssr => PluginOptions {
                compilation_mode: mode,
                output_mode: Some(CompilerOutputMode::Ssr),
                ..PluginOptions::default()
            },
            Self::Gating => PluginOptions {
                compilation_mode: mode,
                gating: Some(GatingConfig {
                    source: "ReactForgetFeatureFlag".to_owned(),
                    import_specifier_name: "isForgetEnabled".to_owned(),
                }),
                dynamic_gating: Some(DynamicGatingConfig {
                    source: "ReactForgetDynamicFlag".to_owned(),
                }),
                ..PluginOptions::default()
            },
            Self::HookGuards => PluginOptions {
                compilation_mode: mode,
                environment: EnvironmentConfig {
                    enable_emit_hook_guards: Some(ExternalFunctionConfig {
                        source: "react-compiler-runtime".to_owned(),
                        import_specifier_name: "$dispatcherGuard".to_owned(),
                    }),
                    enable_emit_instrument_forget: Some(InstrumentationConfig {
                        fn_: ExternalFunctionConfig {
                            source: "react-compiler-runtime".to_owned(),
                            import_specifier_name: "$instrumentForget".to_owned(),
                        },
                        gating: None,
                        global_gating: Some("__DEV__".to_owned()),
                    }),
                    ..EnvironmentConfig::default()
                },
                ..PluginOptions::default()
            },
            Self::Outlining => PluginOptions {
                compilation_mode: mode,
                environment: EnvironmentConfig {
                    enable_jsx_outlining: true,
                    enable_function_outlining: true,
                    enable_name_anonymous_functions: true,
                    assert_valid_mutable_ranges: true,
                    ..EnvironmentConfig::default()
                },
                ..PluginOptions::default()
            },
            Self::Experimental => PluginOptions {
                compilation_mode: mode,
                ignore_use_no_forget: true,
                environment: EnvironmentConfig {
                    enable_forest: true,
                    enable_use_keyed_state: true,
                    enable_reset_cache_on_source_file_changes: Some(true),
                    enable_treat_set_identifiers_as_state_setters: true,
                    enable_optional_dependencies: false,
                    validate_no_derived_computations_in_effects_exp: true,
                    ..EnvironmentConfig::default()
                },
                ..PluginOptions::default()
            },
        }
    }
}

impl fmt::Display for FuzzProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FuzzProfile {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().cow_to_ascii_lowercase().as_ref() {
            "default" => Ok(Self::Default),
            "all_client" | "all-client" => Ok(Self::AllClient),
            "lint" => Ok(Self::Lint),
            "ssr" => Ok(Self::Ssr),
            "gating" => Ok(Self::Gating),
            "hook_guards" | "hook-guards" => Ok(Self::HookGuards),
            "outlining" => Ok(Self::Outlining),
            "experimental" => Ok(Self::Experimental),
            other => Err(format!(
                "unknown profile `{other}` (expected one of: default, all_client, lint, ssr, gating, hook_guards, outlining, experimental, orthogonal, all)"
            )),
        }
    }
}
