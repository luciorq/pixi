use minijinja::Environment;
use pixi_build_backend::shell_quote::Shell;
use serde::Serialize;

#[derive(Serialize)]
pub struct BuildScriptContext {
    /// The directory containing `build.zig`.
    pub source_dir: String,

    /// Args to pass to `zig build`: the `-D` flags derived by the backend
    /// followed by the user's `extra-args`.
    pub args: Vec<String>,

    /// When set, `CC`/`CXX`/`AR`/`RANLIB` (and untargeted `CC_FOR_BUILD` /
    /// `CXX_FOR_BUILD`) are exported pointing at zig's C toolchain. Holds the
    /// clang-style target flags appended to `zig cc` / `zig c++`, e.g.
    /// `" -target x86_64-linux-gnu.2.28 -mcpu=baseline"`; may be empty for a
    /// native build.
    pub cc_flags: Option<String>,

    /// True when the build runs under bash (i.e. the build machine is not
    /// Windows).
    pub is_bash: bool,

    /// True when the TARGET platform is Windows: the install prefix then
    /// points at the `Library` subdirectory of the prefix, per conda
    /// convention, regardless of the build machine.
    pub host_is_windows: bool,

    /// Export ZIG_GLOBAL_CACHE_DIR / ZIG_LOCAL_CACHE_DIR pointing into the
    /// work directory. False when the user provides the variable through
    /// the backend's `env` config; exported unconditionally otherwise,
    /// because the conda-forge zig activation pre-sets a HOME-based global
    /// cache that would defeat hermetic builds.
    pub export_global_cache: bool,
    pub export_local_cache: bool,

    /// Export `ZIG_LOCAL_PKG_DIR` pointing into the work directory (false
    /// when the user sets it through `env`). zig 0.17+ unpacks fetched
    /// (URL) dependencies into `<build root>/zig-pkg`, i.e. into the
    /// package's source tree, which would modify the user's checkout and
    /// re-trigger the `**/build.zig.zon` input glob. The compressed
    /// packages stay in the (shared) global cache, so a per-build directory
    /// re-extracts without network access.
    pub export_pkg_dir: bool,

    /// When set (and `export_global_cache` is true), `ZIG_GLOBAL_CACHE_DIR`
    /// points at this absolute path — pixi's per-workspace scratch
    /// directory — instead of a per-build directory under `$SRC_DIR`, so
    /// the compiled build system and compiler_rt are reused across builds.
    pub shared_global_cache_dir: Option<String>,

    /// Emit a build-time warning when a shared libc++ dylib sits in
    /// `$BUILD_PREFIX/lib` and `ZIG_LIBCXX=shared`: conda-forge's zig then
    /// links it instead of the bundled static libc++, which silently gives
    /// C++ artifacts an undeclared runtime dependency. The zig probe is
    /// darwin-only and arch-checked, so this is set for native macOS builds
    /// only. Bash only.
    pub warn_shared_libcxx: bool,

    /// `zig build` flags that follow the build log level (pixi #7573):
    /// none by default, `--summary all` with `pixi -vv`, plus `--verbose`
    /// (every command zig runs) with `pixi -vvv`.
    pub verbosity_flags: Vec<&'static str>,
}

impl BuildScriptContext {
    /// Renders the script, failing when an argument cannot be quoted for
    /// the script's shell (a line break in a cmd.exe argument).
    pub fn render(&self) -> Result<String, minijinja::Error> {
        let mut env = Environment::new();
        if self.is_bash {
            Shell::Bash
        } else {
            Shell::CmdExe
        }
        .add_filters(&mut env);
        let template = env.template_from_str(include_str!("build_script.j2"))?;
        Ok(template
            .render(minijinja::value::Serde(self))?
            .trim()
            .to_string())
    }
}

#[cfg(test)]
mod test {
    fn render(is_bash: bool, host_is_windows: bool, cc_flags: Option<String>) -> String {
        super::BuildScriptContext {
            source_dir: String::from("my-source-dir"),
            args: vec![
                "-Dtarget=x86_64-linux-gnu.2.28".to_string(),
                "-Dcpu=baseline".to_string(),
                "-Doptimize=ReleaseFast".to_string(),
            ],
            cc_flags,
            is_bash,
            host_is_windows,
            export_global_cache: true,
            export_local_cache: true,
            export_pkg_dir: true,
            shared_global_cache_dir: None,
            warn_shared_libcxx: false,
            verbosity_flags: vec![],
        }
        .render()
        .unwrap()
    }

    #[test]
    fn test_build_script_bash() {
        insta::assert_snapshot!(render(true, false, None), @r#"
        export ZIG_GLOBAL_CACHE_DIR="$SRC_DIR/.zig-global-cache"
        export ZIG_LOCAL_CACHE_DIR="$SRC_DIR/.zig-local-cache"
        export ZIG_LOCAL_PKG_DIR="$SRC_DIR/.zig-pkg"

        mkdir -p "$PREFIX"
        zig build --build-file "my-source-dir/build.zig" --prefix "$PREFIX" --search-prefix "$PREFIX" "-Dtarget=x86_64-linux-gnu.2.28" "-Dcpu=baseline" "-Doptimize=ReleaseFast"
        "#);
    }

    #[test]
    fn test_build_script_cmdexe() {
        insta::assert_snapshot!(render(false, true, None), @r#"
        SET "ZIG_GLOBAL_CACHE_DIR=%SRC_DIR%\.zig-global-cache"
        SET "ZIG_LOCAL_CACHE_DIR=%SRC_DIR%\.zig-local-cache"
        SET "ZIG_LOCAL_PKG_DIR=%SRC_DIR%\.zig-pkg"

        if not exist "%LIBRARY_PREFIX%" mkdir "%LIBRARY_PREFIX%"
        zig build --build-file "my-source-dir\build.zig" --prefix "%LIBRARY_PREFIX%" --search-prefix "%LIBRARY_PREFIX%" "-Dtarget=x86_64-linux-gnu.2.28" "-Dcpu=baseline" "-Doptimize=ReleaseFast"
        if errorlevel 1 exit 1
        "#);
    }

    #[test]
    fn test_build_script_c_toolchain_bash() {
        let flags = String::from(" -target x86_64-linux-gnu.2.28 -mcpu=baseline");
        insta::assert_snapshot!(render(true, false, Some(flags)), @r#"
        export ZIG_GLOBAL_CACHE_DIR="$SRC_DIR/.zig-global-cache"
        export ZIG_LOCAL_CACHE_DIR="$SRC_DIR/.zig-local-cache"
        export ZIG_LOCAL_PKG_DIR="$SRC_DIR/.zig-pkg"

        export CC="zig cc -target x86_64-linux-gnu.2.28 -mcpu=baseline"
        export CXX="zig c++ -target x86_64-linux-gnu.2.28 -mcpu=baseline"
        export AR="zig ar"
        export RANLIB="zig ranlib"
        export CC_FOR_BUILD="zig cc"
        export CXX_FOR_BUILD="zig c++"

        mkdir -p "$PREFIX"
        zig build --build-file "my-source-dir/build.zig" --prefix "$PREFIX" --search-prefix "$PREFIX" "-Dtarget=x86_64-linux-gnu.2.28" "-Dcpu=baseline" "-Doptimize=ReleaseFast"
        "#);
    }

    #[test]
    fn test_build_script_c_toolchain_cmdexe() {
        let flags = String::from(" -target x86_64-windows-gnu -mcpu=baseline");
        insta::assert_snapshot!(render(false, true, Some(flags)), @r#"
        SET "ZIG_GLOBAL_CACHE_DIR=%SRC_DIR%\.zig-global-cache"
        SET "ZIG_LOCAL_CACHE_DIR=%SRC_DIR%\.zig-local-cache"
        SET "ZIG_LOCAL_PKG_DIR=%SRC_DIR%\.zig-pkg"

        SET "CC=zig cc -target x86_64-windows-gnu -mcpu=baseline"
        SET "CXX=zig c++ -target x86_64-windows-gnu -mcpu=baseline"
        SET "AR=zig ar"
        SET "RANLIB=zig ranlib"
        SET "CC_FOR_BUILD=zig cc"
        SET "CXX_FOR_BUILD=zig c++"

        if not exist "%LIBRARY_PREFIX%" mkdir "%LIBRARY_PREFIX%"
        zig build --build-file "my-source-dir\build.zig" --prefix "%LIBRARY_PREFIX%" --search-prefix "%LIBRARY_PREFIX%" "-Dtarget=x86_64-linux-gnu.2.28" "-Dcpu=baseline" "-Doptimize=ReleaseFast"
        if errorlevel 1 exit 1
        "#);
    }

    #[test]
    fn test_build_script_cross_to_windows_from_bash() {
        // Cross-compiling FOR Windows FROM a unix machine: bash syntax, but
        // the install prefix must still follow the conda Library\ convention
        // of the target platform.
        insta::assert_snapshot!(render(true, true, None), @r#"
        export ZIG_GLOBAL_CACHE_DIR="$SRC_DIR/.zig-global-cache"
        export ZIG_LOCAL_CACHE_DIR="$SRC_DIR/.zig-local-cache"
        export ZIG_LOCAL_PKG_DIR="$SRC_DIR/.zig-pkg"

        mkdir -p "$PREFIX/Library"
        zig build --build-file "my-source-dir/build.zig" --prefix "$PREFIX/Library" --search-prefix "$PREFIX/Library" "-Dtarget=x86_64-linux-gnu.2.28" "-Dcpu=baseline" "-Doptimize=ReleaseFast"
        "#);
    }

    #[test]
    fn test_build_script_user_cache_env_suppresses_exports() {
        let script = super::BuildScriptContext {
            source_dir: String::from("my-source-dir"),
            args: vec![],
            cc_flags: None,
            is_bash: true,
            host_is_windows: false,
            export_global_cache: false,
            export_local_cache: true,
            export_pkg_dir: true,
            shared_global_cache_dir: None,
            warn_shared_libcxx: false,
            verbosity_flags: vec![],
        }
        .render()
        .unwrap();
        assert!(!script.contains("ZIG_GLOBAL_CACHE_DIR"));
        assert!(script.contains(r#"export ZIG_LOCAL_CACHE_DIR="$SRC_DIR/.zig-local-cache""#));
        // Fetched packages go to the work directory, not the source tree.
        assert!(script.contains(r#"export ZIG_LOCAL_PKG_DIR="$SRC_DIR/.zig-pkg""#));
    }

    #[test]
    fn test_build_script_no_args() {
        let script = super::BuildScriptContext {
            source_dir: String::from("my-source-dir"),
            args: vec![],
            cc_flags: None,
            is_bash: true,
            host_is_windows: false,
            export_global_cache: true,
            export_local_cache: true,
            export_pkg_dir: true,
            shared_global_cache_dir: None,
            warn_shared_libcxx: false,
            verbosity_flags: vec![],
        }
        .render()
        .unwrap();
        insta::assert_snapshot!(script, @r#"
        export ZIG_GLOBAL_CACHE_DIR="$SRC_DIR/.zig-global-cache"
        export ZIG_LOCAL_CACHE_DIR="$SRC_DIR/.zig-local-cache"
        export ZIG_LOCAL_PKG_DIR="$SRC_DIR/.zig-pkg"

        mkdir -p "$PREFIX"
        zig build --build-file "my-source-dir/build.zig" --prefix "$PREFIX" --search-prefix "$PREFIX"
        "#);
    }

    #[test]
    fn test_build_script_quotes_paths_and_args() {
        let render = |is_bash: bool| {
            super::BuildScriptContext {
                source_dir: String::from(if is_bash {
                    "/src/my dir/$HOME"
                } else {
                    r"C:\src\my dir"
                }),
                args: vec!["-Dname=a b".to_string(), "-Dprefix=$PREFIX".to_string()],
                cc_flags: None,
                is_bash,
                host_is_windows: !is_bash,
                export_global_cache: false,
                export_local_cache: false,
                export_pkg_dir: false,
                shared_global_cache_dir: None,
                warn_shared_libcxx: false,
                verbosity_flags: vec![],
            }
            .render()
        };
        let bash = render(true).unwrap();
        // The path is literal: `$HOME` must not expand.
        assert!(bash.contains(r#"--build-file "/src/my dir/\$HOME/build.zig""#));
        // Extra args stay one argument each and keep variable expansion.
        assert!(bash.contains(r#" "-Dname=a b" "-Dprefix=$PREFIX""#));
        let cmd = render(false).unwrap();
        assert!(cmd.contains(r#"--build-file "C:\src\my dir\build.zig""#));
    }

    #[test]
    fn test_build_script_verbosity_flags() {
        let render = |verbosity_flags: Vec<&'static str>| {
            super::BuildScriptContext {
                source_dir: String::from("src"),
                args: vec!["-Dfoo=bar".to_string()],
                cc_flags: None,
                is_bash: true,
                host_is_windows: false,
                export_global_cache: false,
                export_local_cache: false,
                export_pkg_dir: false,
                shared_global_cache_dir: None,
                warn_shared_libcxx: false,
                verbosity_flags,
            }
            .render()
            .unwrap()
        };
        assert!(!render(vec![]).contains("--summary"));
        assert!(
            render(vec!["--summary", "all", "--verbose"])
                .contains(r#"--search-prefix "$PREFIX" --summary all --verbose "-Dfoo=bar""#)
        );
    }

    #[test]
    fn test_build_script_rejects_line_break_in_cmdexe_arg() {
        let context = super::BuildScriptContext {
            source_dir: String::from("src"),
            args: vec!["-Dx=a\nb".to_string()],
            cc_flags: None,
            is_bash: false,
            host_is_windows: true,
            export_global_cache: false,
            export_local_cache: false,
            export_pkg_dir: false,
            shared_global_cache_dir: None,
            warn_shared_libcxx: false,
            verbosity_flags: vec![],
        };
        assert!(context.render().is_err());
    }

    #[test]
    fn test_build_script_shared_libcxx_warning() {
        let render = |is_bash: bool| {
            super::BuildScriptContext {
                source_dir: String::from("my-source-dir"),
                args: vec![],
                cc_flags: None,
                is_bash,
                host_is_windows: !is_bash,
                export_global_cache: true,
                export_local_cache: true,
                export_pkg_dir: true,
                shared_global_cache_dir: None,
                warn_shared_libcxx: true,
                verbosity_flags: vec![],
            }
            .render()
            .unwrap()
        };
        let bash = render(true);
        assert!(bash.contains(r#"if [ "${ZIG_LIBCXX:-}" = "shared" ]; then"#));
        assert!(bash.contains(
            r#"for f in "$BUILD_PREFIX"/lib/libc++.1.dylib "$BUILD_PREFIX"/lib/libc++.dylib; do"#
        ));
        assert!(!bash.contains("libc++.so"));
        assert!(bash.contains("WARNING: shared libc++ found"));
        // The warning precedes the build so it is visible even when the
        // build fails.
        assert!(bash.find("WARNING").unwrap() < bash.find("zig build").unwrap());
        // cmd.exe scripts carry no probe.
        assert!(!render(false).contains("libc++"));
    }

    #[test]
    fn test_build_script_shared_global_cache_dir() {
        let render = |is_bash: bool| {
            super::BuildScriptContext {
                source_dir: String::from("my-source-dir"),
                args: vec![],
                cc_flags: None,
                is_bash,
                host_is_windows: !is_bash,
                export_global_cache: true,
                export_local_cache: true,
                export_pkg_dir: true,
                shared_global_cache_dir: Some(if is_bash {
                    "/ws/.pixi/scratch-v0/zig-global-cache".to_string()
                } else {
                    r"C:\ws\.pixi\scratch-v0\zig-global-cache".to_string()
                }),
                warn_shared_libcxx: false,
                verbosity_flags: vec![],
            }
            .render()
            .unwrap()
        };
        let bash = render(true);
        assert!(
            bash.contains(r#"export ZIG_GLOBAL_CACHE_DIR="/ws/.pixi/scratch-v0/zig-global-cache""#)
        );
        // The local cache stays per build.
        assert!(bash.contains(r#"export ZIG_LOCAL_CACHE_DIR="$SRC_DIR/.zig-local-cache""#));
        let cmd = render(false);
        assert!(
            cmd.contains(r#"SET "ZIG_GLOBAL_CACHE_DIR=C:\ws\.pixi\scratch-v0\zig-global-cache""#)
        );
    }
}
