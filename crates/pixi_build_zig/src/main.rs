// This crate is an edge of the error handling, where errors become `miette::Report`s.
#![allow(clippy::disallowed_types, clippy::disallowed_macros)]

mod build_script;
mod config;
mod metadata;
mod target;

use build_script::BuildScriptContext;
use config::ZigBackendConfig;
use metadata::ZonMetadataProvider;
use miette::{Context, IntoDiagnostic};
use pixi_build_backend::{
    generated_recipe::{GenerateRecipe, GeneratedRecipe, PythonParams},
    intermediate_backend::IntermediateBackendInstantiator,
    tools::BackendIdentifier,
    variants::NormalizedKey,
};
use rattler_build_recipe::stage0::{
    BinaryRelocation, Item, Script, SerializableMatchSpec, SingleOutputRecipe, Value,
};
use rattler_conda_types::{ChannelUrl, Subdir};
use std::collections::HashSet;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// The subdir of the machine running the build. `Subdir::current()` is
/// `None` on platforms rattler does not know; `NoArch` then makes every
/// `is_*` probe false, which is the conservative answer for all our uses
/// (bash vs cmd.exe, mac-ness, native-build detection).
fn build_subdir() -> Subdir {
    Subdir::current().unwrap_or(Subdir::NoArch)
}

/// Maps the backend's `-v`-style build tool flag (pixi #7573) to `zig
/// build` flags: `-v` (`pixi -vv`) prints the step tree, `-vv` (`pixi
/// -vvv`) also prints every command zig runs.
fn zig_verbosity_flags(flag: Option<&str>) -> Vec<&'static str> {
    match flag {
        None => vec![],
        Some("-v") => vec!["--summary", "all"],
        Some(_) => vec!["--summary", "all", "--verbose"],
    }
}

/// Whether the build script probes for a shared libc++ that conda-forge's
/// zig would link instead of its bundled static one. Since zig 0.17.1
/// build 1 the feedstock's probe is darwin-only, opt-in via
/// `ZIG_LIBCXX=shared` (its activation sets it under `CONDA_BUILD`), and
/// only accepts a dylib of the target's arch. The dylib sits in the build
/// prefix, so only native macOS builds can hit it.
fn warns_shared_libcxx(host_platform: Subdir, build_platform: Subdir) -> bool {
    host_platform == build_platform && host_platform.is_osx()
}

#[derive(Default, Clone)]
pub struct ZigGenerator {}

#[async_trait::async_trait]
impl GenerateRecipe for ZigGenerator {
    type Config = ZigBackendConfig;
    type Recipe = SingleOutputRecipe;

    async fn generate_recipe(
        &self,
        model: &pixi_build_types::ProjectModel,
        config: &Self::Config,
        manifest_path: PathBuf,
        host_platform: Subdir,
        _python_params: Option<PythonParams>,
        _variants: &HashSet<NormalizedKey>,
        _channels: Vec<ChannelUrl>,
        _cache_dir: Option<PathBuf>,
        workspace_scratch_directory: Option<PathBuf>,
        _workspace_directory: Option<PathBuf>,
        _checkout_root: Option<PathBuf>,
    ) -> miette::Result<GeneratedRecipe> {
        // Determine the manifest root, because `manifest_path` can be
        // either a direct file path or a directory path.
        let manifest_root = if manifest_path.is_file() {
            manifest_path
                .parent()
                .ok_or_else(|| {
                    miette::Error::msg(format!(
                        "Manifest path {} is a file but has no parent directory.",
                        manifest_path.display()
                    ))
                })?
                .to_path_buf()
        } else {
            manifest_path.clone()
        };

        // Fill in name/version (and anything else the model omits) from
        // build.zig.zon when present, mirroring the Rust backend's
        // Cargo.toml handling.
        let mut zon_metadata =
            ZonMetadataProvider::new(&manifest_root, config.ignore_zon_manifest.unwrap_or(false));

        let mut generated_recipe =
            GeneratedRecipe::from_model(model.clone(), &mut zon_metadata).into_diagnostic()?;

        generated_recipe
            .metadata_input_globs
            .extend(zon_metadata.input_globs());

        let requirements = &mut generated_recipe.recipe.requirements;

        // The zig compiler runs on the build machine, so it belongs in the
        // build requirements. A user-pinned `zig` build dependency coexists
        // with this spec; the solver intersects them. `toolchain-package`
        // substitutes another provider of the `zig` executable (e.g. a
        // repackaged upstream binary without conda-forge's patches).
        let toolchain_spec = config.toolchain_package.as_deref().unwrap_or("zig");
        let toolchain_spec: SerializableMatchSpec =
            toolchain_spec.parse().into_diagnostic().wrap_err_with(|| {
                format!("invalid `toolchain-package` match spec: {toolchain_spec:?}")
            })?;
        requirements
            .build
            .push(Item::Value(Value::new_concrete(toolchain_spec, None)));

        // Derive the `-Dtarget`/`-Dcpu`/`-Doptimize` flags from the host
        // platform (= the platform the package is built FOR). Emitting an
        // explicit target makes native builds and cross builds take the
        // exact same path.
        let mut args = target::zig_build_args(host_platform, config)?;
        args.extend(config.extra_args.iter().cloned());

        // Export the zig-based C toolchain for everything the build spawns,
        // unless the user opted out.
        let cc_flags = if config.export_c_toolchain.unwrap_or(true) {
            Some(target::zig_cc_flags(host_platform, config)?)
        } else {
            None
        };

        let build_script = BuildScriptContext {
            source_dir: manifest_root.display().to_string(),
            args,
            cc_flags,
            is_bash: !build_subdir().is_windows(),
            host_is_windows: host_platform.is_windows(),
            // An explicit value in the config's `env` wins; otherwise export
            // unconditionally — the conda-forge zig activation pre-sets a
            // HOME-based global cache that would defeat hermetic builds.
            export_global_cache: !config.env.contains_key("ZIG_GLOBAL_CACHE_DIR"),
            export_local_cache: !config.env.contains_key("ZIG_LOCAL_CACHE_DIR"),
            export_pkg_dir: !config.env.contains_key("ZIG_LOCAL_PKG_DIR"),
            // Share the global cache across the workspace's builds through
            // pixi's scratch directory (zig 0.17 compiles its build system
            // into the global cache on first use, ~100 s cold). Falls back
            // to a per-build directory when pixi provides no scratch dir or
            // the user opts out.
            shared_global_cache_dir: if config.shared_global_cache.unwrap_or(true) {
                workspace_scratch_directory
                    .as_ref()
                    .map(|dir| dir.join("zig-global-cache").display().to_string())
            } else {
                None
            },
            warn_shared_libcxx: warns_shared_libcxx(host_platform, build_subdir()),
            verbosity_flags: zig_verbosity_flags(
                pixi_build_backend::cli::build_tool_verbosity_flag(),
            ),
        }
        .render()
        .into_diagnostic()
        .wrap_err("failed to render the zig build script")?;

        // Cross-compiling FOR macOS FROM a non-mac machine: rattler-build's
        // Mach-O post-processing shells out to install_name_tool/codesign,
        // which only exist on macOS (its builtin relinker cannot add the
        // default `lib/` rpath). Zig links and ad-hoc-signs its artifacts
        // itself, so default to skipping binary relocation there instead of
        // failing the build. `binary-relocation` in the config overrides
        // this in either direction.
        let cross_to_macos = host_platform.is_osx() && !build_subdir().is_osx();
        if !config.binary_relocation.unwrap_or(!cross_to_macos) {
            generated_recipe
                .recipe
                .build
                .dynamic_linking
                .binary_relocation = BinaryRelocation::Boolean(Value::new_concrete(false, None));
        }

        *generated_recipe
            .recipe
            .build
            .plan
            .script_mut()
            .expect("generated recipes use script mode") = Script::from_content(build_script)
            .with_env(
                config
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::new_concrete(v.clone(), None)))
                    .collect(),
            )
            .with_secrets(model.secrets.iter().cloned().collect());

        Ok(generated_recipe)
    }

    /// Returns the build input globs used by the backend.
    fn extract_input_globs_from_build(
        &self,
        config: &Self::Config,
        _workdir: impl AsRef<Path>,
        _editable: bool,
    ) -> miette::Result<Vec<String>> {
        Ok([
            // Zig sources (this also covers build.zig files everywhere)
            "**/*.zig",
            "build.zig",
            // Zon manifests, including those of vendored path dependencies
            "**/build.zig.zon",
            // ...but not packages zig fetched into `zig-pkg/` (a manual
            // `zig build` in the source tree creates it; backend builds
            // redirect it with ZIG_LOCAL_PKG_DIR).
            "!**/zig-pkg/**",
        ]
        .iter()
        .map(|s| s.to_string())
        .chain(config.extra_input_globs.clone())
        .collect())
    }
}

pub fn main() {
    // Non-mac build machines have no system `codesign`, but rattler-build
    // (embedded in this process) can ad-hoc sign Mach-O binaries itself; it
    // gates that behind this environment variable. Default it on so that
    // relocation-enabled cross builds for macOS re-sign after relinking. An
    // explicit value from the caller wins.
    // SAFETY: no other threads exist yet; the tokio runtime starts below.
    if !build_subdir().is_osx() && std::env::var_os("RATTLER_BUILD_BUILTIN_CODESIGN").is_none() {
        unsafe { std::env::set_var("RATTLER_BUILD_BUILTIN_CODESIGN", "1") };
    }
    async_main();
}

#[tokio::main]
async fn async_main() {
    if let Err(err) = pixi_build_backend::cli::main(|log| {
        IntermediateBackendInstantiator::<ZigGenerator>::new(
            BackendIdentifier::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
            log,
            Arc::default(),
        )
    })
    .await
    {
        eprintln!("{err:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use indexmap::IndexMap;

    use super::*;

    macro_rules! project_fixture {
        ($($json:tt)+) => {
            serde_json::from_value::<pixi_build_types::ProjectModel>(
                serde_json::json!($($json)+)
            ).expect("Failed to create ProjectModel from JSON fixture.")
        };
    }

    fn script_content(recipe: &GeneratedRecipe) -> String {
        recipe
            .recipe
            .build
            .plan
            .script()
            .expect("generated recipes use script mode")
            .content
            .as_ref()
            .expect("script content should be set")
            .iter()
            .filter_map(|item| item.as_value().and_then(|v| v.as_concrete()))
            .cloned()
            .collect::<Vec<String>>()
            .join("\n")
    }

    #[tokio::test]
    async fn test_zig_is_in_build_requirements() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
            "targets": {
                "defaultTarget": {
                    "runDependencies": {
                        "boltons": {
                            "binary": {
                                "version": "*"
                            }
                        }
                    }
                },
            }
        });

        let generated_recipe = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig::default(),
                PathBuf::from("."),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");

        insta::assert_yaml_snapshot!(generated_recipe.recipe, {
        ".source[0].path" => "[ ... path ... ]",
        ".build.script" => "[ ... script ... ]",
        });
    }

    #[tokio::test]
    async fn test_zig_is_added_even_if_already_present() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
            "targets": {
                "defaultTarget": {
                    "buildDependencies": {
                        "zig": {
                            "binary": {
                                "version": "0.17.*"
                            }
                        }
                    }
                },
            }
        });

        let generated_recipe = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig::default(),
                PathBuf::from("."),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");

        // The user spec and the backend-added spec both land in the recipe
        // and intersect in the solver.
        let zig_count = generated_recipe
            .recipe
            .requirements
            .build
            .iter()
            .filter(|item| {
                item.as_value()
                    .and_then(|v| v.as_concrete())
                    .and_then(|spec| spec.0.name.as_exact())
                    .is_some_and(|name| name.as_normalized() == "zig")
            })
            .count();
        assert_eq!(
            zig_count, 2,
            "expected user and backend zig in build requirements"
        );
    }

    #[tokio::test]
    async fn test_toolchain_package_replaces_zig_requirement() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
        });

        let generated_recipe = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig {
                    toolchain_package: Some("zig-upstream ==0.17.0".to_string()),
                    ..Default::default()
                },
                PathBuf::from("."),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");

        let build_specs: Vec<String> = generated_recipe
            .recipe
            .requirements
            .build
            .iter()
            .filter_map(|item| item.as_value().and_then(|v| v.as_concrete()))
            .map(|spec| spec.0.to_string())
            .collect();
        assert_eq!(build_specs, vec!["zig-upstream ==0.17.0".to_string()]);
    }

    #[tokio::test]
    async fn test_invalid_toolchain_package_is_an_error() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
        });

        let result = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig {
                    toolchain_package: Some("not a valid ==spec==".to_string()),
                    ..Default::default()
                },
                PathBuf::from("."),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await;
        let err = match result {
            Err(err) => err,
            Ok(_) => panic!("invalid spec must be rejected"),
        };
        assert!(format!("{err:?}").contains("toolchain-package"));
    }

    #[test]
    fn test_zig_verbosity_flags() {
        assert!(zig_verbosity_flags(None).is_empty());
        assert_eq!(zig_verbosity_flags(Some("-v")), vec!["--summary", "all"]);
        assert_eq!(
            zig_verbosity_flags(Some("-vv")),
            vec!["--summary", "all", "--verbose"]
        );
    }

    #[test]
    fn test_shared_libcxx_warning_only_on_native_macos() {
        for (host, build, expected) in [
            (Subdir::OsxArm64, Subdir::OsxArm64, true),
            (Subdir::Osx64, Subdir::Osx64, true),
            (Subdir::Osx64, Subdir::OsxArm64, false),
            (Subdir::OsxArm64, Subdir::Linux64, false),
            (Subdir::Linux64, Subdir::Linux64, false),
            (Subdir::Win64, Subdir::Win64, false),
        ] {
            assert_eq!(
                warns_shared_libcxx(host, build),
                expected,
                "host {host}, build {build}"
            );
        }
    }

    #[tokio::test]
    async fn test_shared_libcxx_warning_follows_build_machine() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
        });

        let generated_recipe = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig::default(),
                PathBuf::from("."),
                build_subdir(),
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");
        assert_eq!(
            script_content(&generated_recipe).contains("shared libc++"),
            build_subdir().is_osx(),
            "native build on {}: libc++ warning presence",
            build_subdir()
        );
    }

    #[tokio::test]
    async fn test_global_cache_shared_through_workspace_scratch_dir() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
        });
        let scratch = PathBuf::from("/ws/.pixi/scratch-v0");

        for (config, scratch_dir, expect_shared) in [
            (ZigBackendConfig::default(), Some(scratch.clone()), true),
            (ZigBackendConfig::default(), None, false),
            (
                ZigBackendConfig {
                    shared_global_cache: Some(false),
                    ..Default::default()
                },
                Some(scratch.clone()),
                false,
            ),
        ] {
            let generated_recipe = ZigGenerator::default()
                .generate_recipe(
                    &project_model,
                    &config,
                    PathBuf::from("."),
                    Subdir::Linux64,
                    None,
                    &HashSet::new(),
                    vec![],
                    None,
                    scratch_dir,
                    None,
                    None,
                )
                .await
                .expect("Failed to generate recipe");
            let content = script_content(&generated_recipe);
            let shared =
                content.contains("ZIG_GLOBAL_CACHE_DIR=\"/ws/.pixi/scratch-v0/zig-global-cache\"");
            let per_build = content.contains("ZIG_GLOBAL_CACHE_DIR=\"$SRC_DIR/.zig-global-cache\"");
            assert_eq!(shared, expect_shared, "shared cache export");
            assert_eq!(per_build, !expect_shared, "per-build cache export");
            assert!(content.contains("ZIG_LOCAL_CACHE_DIR=\"$SRC_DIR/.zig-local-cache\""));
        }
    }

    #[tokio::test]
    async fn test_target_args_are_rendered() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
        });

        let generated_recipe = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig::default(),
                PathBuf::from("."),
                Subdir::WinArm64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");

        let content = script_content(&generated_recipe);
        assert!(content.contains("-Dtarget=aarch64-windows-gnu"));
        assert!(content.contains("-Dcpu=baseline"));
        assert!(content.contains("-Doptimize=ReleaseFast"));
    }

    #[tokio::test]
    async fn test_extra_args_come_after_derived_args() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
        });

        let generated_recipe = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig {
                    extra_args: vec!["-Dfoo=bar".to_string()],
                    ..Default::default()
                },
                PathBuf::from("."),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");

        let content = script_content(&generated_recipe);
        let derived = content
            .find("-Dtarget=")
            .expect("derived target arg present");
        let extra = content.find("-Dfoo=bar").expect("extra arg present");
        assert!(derived < extra, "extra args must come last");
    }

    #[tokio::test]
    async fn test_c_toolchain_exported_by_default() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
        });

        let generated_recipe = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig::default(),
                PathBuf::from("."),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");

        let content = script_content(&generated_recipe);
        assert!(content.contains(r#"CC="zig cc -target x86_64-linux-gnu.2.28 -mcpu=baseline""#));
        assert!(content.contains(r#"RANLIB="zig ranlib""#));
        assert!(content.contains(r#"CC_FOR_BUILD="zig cc""#));
    }

    #[tokio::test]
    async fn test_c_toolchain_export_can_be_disabled() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
        });

        let generated_recipe = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig {
                    export_c_toolchain: Some(false),
                    ..Default::default()
                },
                PathBuf::from("."),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");

        let content = script_content(&generated_recipe);
        assert!(!content.contains("CC="));
        assert!(!content.contains("AR="));
    }

    #[tokio::test]
    async fn test_standard_options_disabled_omits_d_flags() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
        });

        let generated_recipe = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig {
                    standard_options: Some(false),
                    ..Default::default()
                },
                PathBuf::from("."),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");

        let content = script_content(&generated_recipe);
        assert!(!content.contains("-Dtarget="));
        assert!(!content.contains("-Dcpu="));
        assert!(!content.contains("-Doptimize="));
    }

    #[tokio::test]
    async fn test_env_vars_are_set() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
        });

        let env = IndexMap::from([("foo".to_string(), "bar".to_string())]);

        let generated_recipe = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig {
                    env: env.clone(),
                    ..Default::default()
                },
                PathBuf::from("."),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");

        insta::assert_yaml_snapshot!(
        generated_recipe
            .recipe
            .build
            .plan
            .script()
            .expect("generated recipes use script mode"),
        {
            ".content" => "[ ... script ... ]",
        });
    }

    #[tokio::test]
    async fn test_cross_to_macos_disables_binary_relocation() {
        // These tests run on linux/windows CI machines; guard the one
        // platform where the cross-to-macos default does not apply.
        if build_subdir().is_osx() {
            return;
        }

        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
        });

        let generator = ZigGenerator::default();

        // Cross to macOS: relocation disabled by default.
        let recipe = generator
            .generate_recipe(
                &project_model,
                &ZigBackendConfig::default(),
                PathBuf::from("."),
                Subdir::OsxArm64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");
        assert_eq!(
            recipe.recipe.build.dynamic_linking.binary_relocation,
            BinaryRelocation::Boolean(Value::new_concrete(false, None)),
        );

        // Same target with an explicit override: relocation stays enabled.
        let recipe = generator
            .generate_recipe(
                &project_model,
                &ZigBackendConfig {
                    binary_relocation: Some(true),
                    ..Default::default()
                },
                PathBuf::from("."),
                Subdir::OsxArm64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");
        assert_eq!(
            recipe.recipe.build.dynamic_linking.binary_relocation,
            BinaryRelocation::default(),
        );

        // Non-mac target: relocation untouched.
        let recipe = generator
            .generate_recipe(
                &project_model,
                &ZigBackendConfig::default(),
                PathBuf::from("."),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");
        assert_eq!(
            recipe.recipe.build.dynamic_linking.binary_relocation,
            BinaryRelocation::default(),
        );
    }

    #[tokio::test]
    async fn test_name_and_version_fall_back_to_zon_manifest() {
        let dir = tempfile::tempdir().unwrap();
        fs_err::write(
            dir.path().join("build.zig.zon"),
            r#".{ .name = .zon_named, .version = "4.5.6" }"#,
        )
        .unwrap();

        // No name/version in the project model at all.
        let project_model = project_fixture!({});

        let generated_recipe = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig::default(),
                dir.path().to_path_buf(),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");

        assert_eq!(
            generated_recipe.recipe.package.name.to_string(),
            "zon_named"
        );
        assert_eq!(generated_recipe.recipe.package.version.to_string(), "4.5.6");
        assert!(
            generated_recipe
                .metadata_input_globs
                .contains(&"build.zig.zon".to_string()),
            "zon manifest must be part of the metadata fingerprint"
        );

        // With ignore-zon-manifest the same model has no name and fails.
        let result = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig {
                    ignore_zon_manifest: Some(true),
                    ..Default::default()
                },
                dir.path().to_path_buf(),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_user_cache_env_suppresses_cache_export() {
        let project_model = project_fixture!({
            "name": "foobar",
            "version": "0.1.0",
        });

        let env = IndexMap::from([
            (
                "ZIG_GLOBAL_CACHE_DIR".to_string(),
                "/shared/zig-cache".to_string(),
            ),
            (
                "ZIG_LOCAL_PKG_DIR".to_string(),
                "/shared/zig-pkg".to_string(),
            ),
        ]);

        let generated_recipe = ZigGenerator::default()
            .generate_recipe(
                &project_model,
                &ZigBackendConfig {
                    env,
                    ..Default::default()
                },
                PathBuf::from("."),
                Subdir::Linux64,
                None,
                &HashSet::new(),
                vec![],
                None,
                None,
                None,
                None,
            )
            .await
            .expect("Failed to generate recipe");

        let content = script_content(&generated_recipe);
        assert!(
            !content.contains("export ZIG_GLOBAL_CACHE_DIR"),
            "user-provided cache dir must suppress the script export"
        );
        assert!(
            !content.contains("export ZIG_LOCAL_PKG_DIR"),
            "user-provided package dir must suppress the script export"
        );
        assert!(content.contains("export ZIG_LOCAL_CACHE_DIR"));
    }

    #[test]
    fn test_input_globs_includes_extra_globs() {
        let config = ZigBackendConfig {
            extra_input_globs: vec!["custom/*.txt".to_string(), "extra/**/*.zig".to_string()],
            ..Default::default()
        };

        let generator = ZigGenerator::default();

        let result = generator
            .extract_input_globs_from_build(&config, PathBuf::new(), false)
            .unwrap();

        let contains = |needle: &str| result.iter().any(|g| g == needle);

        for extra_glob in &config.extra_input_globs {
            assert!(
                contains(extra_glob),
                "Result should contain extra glob: {extra_glob}"
            );
        }

        assert!(contains("**/*.zig"));
        assert!(contains("build.zig"));
        assert!(contains("**/build.zig.zon"));
        assert!(contains("!**/zig-pkg/**"));
    }
}
