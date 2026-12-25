//! Mapping from conda platforms to zig target triples.
//!
//! The backend always emits an explicit `-Dtarget` (and `-Dcpu`) instead of
//! relying on zig's native default. This makes a native build just the
//! special case of a cross build where the target happens to equal the build
//! machine, and it keeps packages redistributable: without `-Dcpu=baseline`
//! zig compiles for the build machine's CPU features, producing binaries
//! that can crash with illegal instructions on older machines.

use miette::miette;
use rattler_conda_types::Subdir;

use crate::config::ZigBackendConfig;

/// The default glibc version appended to `*-linux-gnu` triples. Matches the
/// glibc of the conda-forge `sysroot_linux-64` in current use.
const DEFAULT_GLIBC_VERSION: &str = "2.28";

/// The default minimum macOS version appended to `*-macos` triples. zig
/// 0.17's own default is 15.0 (its `Target.zig` version range); 13.0 is the
/// floor the zig-built conda ecosystem (libs-zig-pixi, r-zig) targets with the
/// same zig, so packages from this backend run wherever those do.
const DEFAULT_MACOS_DEPLOYMENT_TARGET: &str = "13.0";

/// The glibc version the backend appends to `*-linux-gnu` triples, if any.
fn glibc_version(config: &ZigBackendConfig) -> Option<&str> {
    match config.glibc_version.as_deref() {
        Some("") => None,
        Some(version) => Some(version),
        None => Some(DEFAULT_GLIBC_VERSION),
    }
}

/// The minimum macOS version the backend appends to `*-macos` triples, if any.
fn macos_deployment_target(config: &ZigBackendConfig) -> Option<&str> {
    match config.macos_deployment_target.as_deref() {
        Some("") => None,
        Some(version) => Some(version),
        None => Some(DEFAULT_MACOS_DEPLOYMENT_TARGET),
    }
}

/// Derive the zig target triple for a conda platform.
///
/// Returns an error for platforms zig has no obvious triple for; users can
/// always take over with the `target` config option.
pub fn zig_triple(host_platform: Subdir, config: &ZigBackendConfig) -> miette::Result<String> {
    let glibc = glibc_version(config)
        .map(|version| format!(".{version}"))
        .unwrap_or_default();
    let windows_abi = config.windows_abi.unwrap_or_default();
    let macos = macos_deployment_target(config)
        .map(|version| format!(".{version}"))
        .unwrap_or_default();

    let triple = match host_platform {
        Subdir::Linux64 => format!("x86_64-linux-gnu{glibc}"),
        Subdir::LinuxAarch64 => format!("aarch64-linux-gnu{glibc}"),
        Subdir::Linux32 => format!("x86-linux-gnu{glibc}"),
        Subdir::LinuxArmV6l | Subdir::LinuxArmV7l => {
            format!("arm-linux-gnueabihf{glibc}")
        }
        Subdir::LinuxPpc64le => format!("powerpc64le-linux-gnu{glibc}"),
        Subdir::LinuxPpc64 => format!("powerpc64-linux-gnu{glibc}"),
        Subdir::LinuxS390X => format!("s390x-linux-gnu{glibc}"),
        Subdir::LinuxRiscv64 => format!("riscv64-linux-gnu{glibc}"),
        Subdir::LinuxLoongArch64 => format!("loongarch64-linux-gnu{glibc}"),
        Subdir::Osx64 => format!("x86_64-macos{macos}"),
        Subdir::OsxArm64 => format!("aarch64-macos{macos}"),
        Subdir::Win64 => format!("x86_64-windows-{}", windows_abi.as_str()),
        Subdir::WinArm64 => format!("aarch64-windows-{}", windows_abi.as_str()),
        Subdir::Win32 => format!("x86-windows-{}", windows_abi.as_str()),
        Subdir::EmscriptenWasm32 => "wasm32-emscripten".to_string(),
        Subdir::WasiWasm32 => "wasm32-wasi".to_string(),
        Subdir::FreeBsd64 => "x86_64-freebsd".to_string(),
        Subdir::FreeBsdArm64 => "aarch64-freebsd".to_string(),
        other => {
            return Err(miette!(
                "pixi-build-zig does not know a zig target triple for platform `{other}`; \
                 set `target` in [package.build.config] to provide one explicitly"
            ));
        }
    };
    Ok(triple)
}

/// The target flags appended to `zig cc` / `zig c++` when exporting the C
/// toolchain environment (`CC`, `CXX`, ...). Empty when the user opted into a
/// native build via `target = "native"`.
///
/// These are clang-style flags (`-target`, `-mcpu`), not `zig build` `-D`
/// options, because they are consumed by subprocesses the build spawns
/// (configure/make scripts probing `$CC`), not by `build.zig`.
pub fn zig_cc_flags(host_platform: Subdir, config: &ZigBackendConfig) -> miette::Result<String> {
    let triple = match config.target.as_deref() {
        Some("native") => return Ok(String::new()),
        Some(triple) => triple.to_string(),
        None => zig_triple(host_platform, config)?,
    };
    let cpu = config.cpu.as_deref().unwrap_or("baseline");
    Ok(format!(" -target {triple} -mcpu={cpu}"))
}

/// The run requirement on the C library or OS version the backend's own
/// target triple implies: `__glibc >=V` for `*-linux-gnu.V`, `__osx >=V` for
/// `*-macos.V`. conda-forge packages get these from the sysroot and SDK
/// packages' run exports; a zig build uses neither, so without them a package
/// linked against glibc 2.28 or stamped with a macOS minimum installs on an
/// older system and fails to start there.
///
/// `None` when the backend does not choose the triple (`target` set, or
/// `standard-options = false`) or the triple carries no version.
pub fn virtual_package_requirement(
    host_platform: Subdir,
    config: &ZigBackendConfig,
) -> Option<String> {
    if config.target.is_some() || !config.standard_options.unwrap_or(true) {
        return None;
    }
    if host_platform.is_linux() {
        glibc_version(config).map(|version| format!("__glibc >={version}"))
    } else if host_platform.is_osx() {
        macos_deployment_target(config).map(|version| format!("__osx >={version}"))
    } else {
        None
    }
}

/// Like [`zig_cc_flags`], with the glibc version removed from a `*-linux-gnu*`
/// triple. zig 0.17 exits 1 on a compiler query (`-dumpversion`,
/// `-dumpmachine`, `-v`, `-print-*`, ... with no input file) for a triple
/// that carries a glibc version, although it prints the answer, and
/// configure scripts then reject the compiler. Real compiles and links keep
/// the version. Equal to [`zig_cc_flags`] when there is nothing to strip.
pub fn zig_cc_query_flags(
    host_platform: Subdir,
    config: &ZigBackendConfig,
) -> miette::Result<String> {
    let flags = zig_cc_flags(host_platform, config)?;
    Ok(flags
        .split(' ')
        .map(strip_glibc_version)
        .collect::<Vec<_>>()
        .join(" "))
}

/// `x86_64-linux-gnu.2.28` -> `x86_64-linux-gnu`; anything that is not a
/// triple with a versioned `gnu*` ABI is returned unchanged.
fn strip_glibc_version(word: &str) -> String {
    match word.rsplit_once('-') {
        Some((head, abi)) if abi.starts_with("gnu") && abi.contains('.') => {
            let abi = abi.split('.').next().unwrap_or(abi);
            format!("{head}-{abi}")
        }
        _ => word.to_string(),
    }
}

/// The `-D` args the backend derives from the platform and configuration.
///
/// Empty when `standard-options = false`, because the flags only exist for
/// projects whose `build.zig` calls `b.standardTargetOptions` and
/// `b.standardOptimizeOption`.
pub fn zig_build_args(
    host_platform: Subdir,
    config: &ZigBackendConfig,
) -> miette::Result<Vec<String>> {
    if !config.standard_options.unwrap_or(true) {
        return Ok(Vec::new());
    }

    let mut args = Vec::new();
    match config.target.as_deref() {
        // `native` opts out of explicit target selection entirely.
        Some("native") => {}
        Some(triple) => {
            args.push(format!("-Dtarget={triple}"));
            args.push(format!(
                "-Dcpu={}",
                config.cpu.as_deref().unwrap_or("baseline")
            ));
        }
        None => {
            args.push(format!("-Dtarget={}", zig_triple(host_platform, config)?));
            args.push(format!(
                "-Dcpu={}",
                config.cpu.as_deref().unwrap_or("baseline")
            ));
        }
    }
    args.push(format!(
        "-Doptimize={}",
        config.optimize.unwrap_or_default().as_str()
    ));
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{WindowsAbi, ZigOptimize};

    fn config() -> ZigBackendConfig {
        ZigBackendConfig::default()
    }

    #[test]
    fn test_linux_triples_pin_glibc() {
        assert_eq!(
            zig_triple(Subdir::Linux64, &config()).unwrap(),
            "x86_64-linux-gnu.2.28"
        );
        assert_eq!(
            zig_triple(Subdir::LinuxAarch64, &config()).unwrap(),
            "aarch64-linux-gnu.2.28"
        );
        assert_eq!(
            zig_triple(Subdir::LinuxPpc64le, &config()).unwrap(),
            "powerpc64le-linux-gnu.2.28"
        );
    }

    #[test]
    fn test_glibc_version_override_and_removal() {
        let cfg = ZigBackendConfig {
            glibc_version: Some("2.34".to_string()),
            ..config()
        };
        assert_eq!(
            zig_triple(Subdir::Linux64, &cfg).unwrap(),
            "x86_64-linux-gnu.2.34"
        );

        let cfg = ZigBackendConfig {
            glibc_version: Some(String::new()),
            ..config()
        };
        assert_eq!(
            zig_triple(Subdir::Linux64, &cfg).unwrap(),
            "x86_64-linux-gnu"
        );
    }

    #[test]
    fn test_windows_defaults_to_gnu_abi() {
        assert_eq!(
            zig_triple(Subdir::Win64, &config()).unwrap(),
            "x86_64-windows-gnu"
        );
        assert_eq!(
            zig_triple(Subdir::WinArm64, &config()).unwrap(),
            "aarch64-windows-gnu"
        );

        let cfg = ZigBackendConfig {
            windows_abi: Some(WindowsAbi::Msvc),
            ..config()
        };
        assert_eq!(
            zig_triple(Subdir::Win64, &cfg).unwrap(),
            "x86_64-windows-msvc"
        );
    }

    #[test]
    fn test_macos_deployment_target_suffix() {
        assert_eq!(
            zig_triple(Subdir::OsxArm64, &config()).unwrap(),
            "aarch64-macos.13.0"
        );
        let cfg = ZigBackendConfig {
            macos_deployment_target: Some(String::new()),
            ..config()
        };
        assert_eq!(zig_triple(Subdir::Osx64, &cfg).unwrap(), "x86_64-macos");
        let cfg = ZigBackendConfig {
            macos_deployment_target: Some("11.0".to_string()),
            ..config()
        };
        assert_eq!(
            zig_triple(Subdir::OsxArm64, &cfg).unwrap(),
            "aarch64-macos.11.0"
        );
    }

    #[test]
    fn test_virtual_package_requirement_follows_triple() {
        let req = |subdir, cfg: &ZigBackendConfig| virtual_package_requirement(subdir, cfg);
        assert_eq!(
            req(Subdir::Linux64, &config()).as_deref(),
            Some("__glibc >=2.28")
        );
        assert_eq!(
            req(Subdir::LinuxAarch64, &config()).as_deref(),
            Some("__glibc >=2.28")
        );
        assert_eq!(
            req(Subdir::OsxArm64, &config()).as_deref(),
            Some("__osx >=13.0")
        );
        assert_eq!(
            req(Subdir::Osx64, &config()).as_deref(),
            Some("__osx >=13.0")
        );
        assert_eq!(req(Subdir::Win64, &config()), None);
        assert_eq!(req(Subdir::WasiWasm32, &config()), None);

        let cfg = ZigBackendConfig {
            glibc_version: Some("2.17".to_string()),
            macos_deployment_target: Some("11.0".to_string()),
            ..config()
        };
        assert_eq!(
            req(Subdir::Linux64, &cfg).as_deref(),
            Some("__glibc >=2.17")
        );
        assert_eq!(req(Subdir::OsxArm64, &cfg).as_deref(), Some("__osx >=11.0"));

        // No version in the triple, or a triple the backend did not choose:
        // nothing to derive.
        let cfg = ZigBackendConfig {
            glibc_version: Some(String::new()),
            macos_deployment_target: Some(String::new()),
            ..config()
        };
        assert_eq!(req(Subdir::Linux64, &cfg), None);
        assert_eq!(req(Subdir::OsxArm64, &cfg), None);
        for cfg in [
            ZigBackendConfig {
                target: Some("native".to_string()),
                ..config()
            },
            ZigBackendConfig {
                target: Some("x86_64-linux-musl".to_string()),
                ..config()
            },
            ZigBackendConfig {
                standard_options: Some(false),
                ..config()
            },
        ] {
            assert_eq!(req(Subdir::Linux64, &cfg), None);
        }
    }

    #[test]
    fn test_cc_query_flags_drop_the_glibc_version() {
        assert_eq!(
            zig_cc_query_flags(Subdir::Linux64, &config()).unwrap(),
            " -target x86_64-linux-gnu -mcpu=baseline"
        );
        assert_eq!(
            zig_cc_query_flags(Subdir::LinuxArmV7l, &config()).unwrap(),
            " -target arm-linux-gnueabihf -mcpu=baseline"
        );
        // Nothing to strip: identical to the regular flags.
        for subdir in [Subdir::OsxArm64, Subdir::Win64] {
            assert_eq!(
                zig_cc_query_flags(subdir, &config()).unwrap(),
                zig_cc_flags(subdir, &config()).unwrap()
            );
        }
        let cfg = ZigBackendConfig {
            target: Some("native".to_string()),
            ..config()
        };
        assert_eq!(zig_cc_query_flags(Subdir::Linux64, &cfg).unwrap(), "");
    }

    #[test]
    fn test_unknown_platform_is_an_error() {
        let err = zig_triple(Subdir::ZosZ, &config()).unwrap_err();
        assert!(err.to_string().contains("zos-z"), "got: {err}");
    }

    #[test]
    fn test_build_args_defaults() {
        let args = zig_build_args(Subdir::Linux64, &config()).unwrap();
        assert_eq!(
            args,
            vec![
                "-Dtarget=x86_64-linux-gnu.2.28",
                "-Dcpu=baseline",
                "-Doptimize=ReleaseFast",
            ]
        );
    }

    #[test]
    fn test_build_args_native_target_keeps_optimize() {
        let cfg = ZigBackendConfig {
            target: Some("native".to_string()),
            optimize: Some(ZigOptimize::ReleaseSafe),
            ..config()
        };
        let args = zig_build_args(Subdir::Linux64, &cfg).unwrap();
        assert_eq!(args, vec!["-Doptimize=ReleaseSafe"]);
    }

    #[test]
    fn test_build_args_explicit_target_override() {
        let cfg = ZigBackendConfig {
            target: Some("x86_64-linux-musl".to_string()),
            cpu: Some("x86_64_v2".to_string()),
            ..config()
        };
        let args = zig_build_args(Subdir::Linux64, &cfg).unwrap();
        assert_eq!(
            args,
            vec![
                "-Dtarget=x86_64-linux-musl",
                "-Dcpu=x86_64_v2",
                "-Doptimize=ReleaseFast",
            ]
        );
    }

    #[test]
    fn test_cc_flags_follow_target() {
        assert_eq!(
            zig_cc_flags(Subdir::Linux64, &config()).unwrap(),
            " -target x86_64-linux-gnu.2.28 -mcpu=baseline"
        );
        let cfg = ZigBackendConfig {
            target: Some("native".to_string()),
            ..config()
        };
        assert_eq!(zig_cc_flags(Subdir::Linux64, &cfg).unwrap(), "");
    }

    #[test]
    fn test_build_args_standard_options_disabled() {
        let cfg = ZigBackendConfig {
            standard_options: Some(false),
            ..config()
        };
        let args = zig_build_args(Subdir::Linux64, &cfg).unwrap();
        assert!(args.is_empty());
    }
}
