use minijinja::Environment;
use pixi_build_backend::shell_quote::Shell;
use serde::Serialize;

/// The `AR`/`RANLIB` pair the build script exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Archiver {
    /// `zig ar`/`zig ranlib`.
    Zig,
    /// `llvm-ar`/`llvm-ranlib` from `llvm-tools`.
    Llvm,
}

#[derive(Serialize)]
pub struct BuildScriptContext {
    /// The directory containing `build.zig`.
    pub source_dir: String,

    /// Args to pass to `zig build`: the `-D` flags derived by the backend
    /// followed by the user's `extra-args`.
    pub args: Vec<String>,

    /// When set, `CC`/`CXX` (wrappers on bash), `AR`/`RANLIB` (see
    /// `archiver`) and untargeted `CC_FOR_BUILD`/`CXX_FOR_BUILD` are
    /// exported pointing at zig's C toolchain, except variables named in
    /// `user_env`. Holds the clang-style target flags for `zig cc`, e.g.
    /// `" -target x86_64-linux-gnu.2.28 -mcpu=baseline"`; may be empty for a
    /// native build.
    pub cc_flags: Option<String>,

    /// `cc_flags` with the glibc version removed from the triple, used by the
    /// bash `$CC`/`$CXX` wrappers for compiler queries (no input file), on
    /// which zig 0.17 exits 1 for a versioned triple. See
    /// `target::zig_cc_query_flags`.
    pub cc_query_flags: Option<String>,

    /// The archiver exported as `AR`/`RANLIB`, see [`Archiver`]; `None`
    /// exports neither.
    pub archiver: Option<Archiver>,

    /// Unset `ZIG_LIBCXX` (false when the user sets it through `env`).
    /// conda-forge's zig activation sets `ZIG_LIBCXX=shared` inside
    /// rattler-build; its macOS zig then links C++ against
    /// `@rpath/libc++.1.dylib` without an `LC_RPATH`, and the binary aborts
    /// at load (measured on zig 0.17.1, osx-64). `zig build` passes the
    /// variable on to its own compiles, so this matters for `build.zig` C++
    /// too, not only `$CXX`.
    pub unset_zig_libcxx: bool,

    /// True when the build runs under bash (i.e. the build machine is not
    /// Windows).
    pub is_bash: bool,

    /// True when the TARGET platform is Windows: the install prefix then
    /// points at the `Library` subdirectory of the prefix, per conda
    /// convention, regardless of the build machine.
    pub host_is_windows: bool,

    /// Export ZIG_GLOBAL_CACHE_DIR (pixi's scratch directory, see
    /// `shared_global_cache_dir`, or the work directory) and
    /// ZIG_LOCAL_CACHE_DIR (the work directory). False when the user
    /// provides the variable through the backend's `env` config; exported
    /// unconditionally otherwise, because the conda-forge zig activation
    /// pre-sets a HOME-based global cache that would defeat hermetic builds.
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

    /// Exported as `SOURCE_DATE_EPOCH` (None when the user sets it through
    /// `env`). rattler-build sets it to the build's start time, so clang's
    /// `__DATE__`/`__TIME__` (allowed only at -O0 under zig cc), the
    /// `-source-date-epoch` it records in Windows PDBs, and any other tool
    /// that honours it change on every build. A fixed value keeps them
    /// stable.
    pub source_date_epoch: Option<&'static str>,

    /// When set (and `export_global_cache` is true), `ZIG_GLOBAL_CACHE_DIR`
    /// points at this absolute path — pixi's per-workspace scratch
    /// directory — instead of a per-build directory under `$SRC_DIR`, so
    /// the compiled build system and compiler_rt are reused across builds.
    pub shared_global_cache_dir: Option<String>,

    /// Emit a build-time warning when the user keeps `ZIG_LIBCXX=shared`
    /// (set through `env`) on a native macOS build: C++ artifacts then load
    /// `@rpath/libc++.1.dylib`, which needs `libcxx` as a run dependency and
    /// an rpath to it. Bash only.
    pub warn_shared_libcxx: bool,

    /// `zig build` flags that follow the build log level (pixi #7573):
    /// none by default, `--summary all` with `pixi -vv`, plus `--verbose`
    /// (every command zig runs) with `pixi -vvv`.
    pub verbosity_flags: Vec<&'static str>,

    /// Strip what the build installed (the `strip` option): `llvm-strip
    /// --strip-debug` on ELF/Mach-O files and archives for non-Windows
    /// targets, deletion of new `.pdb` files for Windows targets. A stamp
    /// file written before `zig build` identifies the installed files by
    /// change time (zig's install step keeps the cached artifact's mtime,
    /// so mtime cannot), which leaves host dependencies in the prefix
    /// alone: they are reflinks or hardlinks into pixi's package cache.
    pub strip: bool,

    /// Names of the variables set through the backend's `env` config. The
    /// build script runs after rattler-build exports them, so the backend
    /// must not export its own `CC`/`CXX`/`AR`/`RANLIB`/`CC_FOR_BUILD`/
    /// `CXX_FOR_BUILD` over a value the user chose.
    pub user_env: Vec<String>,
    /// Absolute directory for zig's system package mode (`zig build
    /// --system <dir>`, the `system-package-dir` option); passed literally.
    pub system_package_dir: Option<String>,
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
            cc_query_flags: cc_flags
                .as_ref()
                .map(|flags| flags.replace("-linux-gnu.2.28", "-linux-gnu")),
            cc_flags,
            archiver: Some(super::Archiver::Zig),
            unset_zig_libcxx: true,
            is_bash,
            host_is_windows,
            export_global_cache: true,
            export_local_cache: true,
            export_pkg_dir: true,
            source_date_epoch: Some("1700000000"),
            shared_global_cache_dir: None,
            warn_shared_libcxx: false,
            verbosity_flags: vec![],
            strip: false,
            user_env: vec![],
            system_package_dir: None,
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
        export SOURCE_DATE_EPOCH="1700000000"
        unset ZIG_LIBCXX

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
        SET "SOURCE_DATE_EPOCH=1700000000"
        SET "ZIG_LIBCXX="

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
        export SOURCE_DATE_EPOCH="1700000000"
        unset ZIG_LIBCXX
        mkdir -p "$SRC_DIR/.zig-cc"
        cat > "$SRC_DIR/.zig-cc/cc" <<'ZIG_CC_EOF'
        #!/bin/sh
        # pixi-build-zig: zig cc for the build's subprocesses. A call with no
        # input file (-dumpversion, -v, -print-*, ...) drops the glibc version from
        # the triple: zig 0.17 hands it to clang, which rejects a versioned triple
        # (exit 1). Compiles, links and -E keep it.
        for a in "$@"; do
          case "$a" in
            -) exec zig cc -target x86_64-linux-gnu.2.28 -mcpu=baseline -g0 -fno-sanitize=undefined -Wno-error=date-time "$@" ;;
            -*) ;;
            *) exec zig cc -target x86_64-linux-gnu.2.28 -mcpu=baseline -g0 -fno-sanitize=undefined -Wno-error=date-time "$@" ;;
          esac
        done
        exec zig cc -target x86_64-linux-gnu -mcpu=baseline -g0 -fno-sanitize=undefined -Wno-error=date-time "$@"
        ZIG_CC_EOF
        chmod +x "$SRC_DIR/.zig-cc/cc"
        cat > "$SRC_DIR/.zig-cc/c++" <<'ZIG_CC_EOF'
        #!/bin/sh
        # pixi-build-zig: zig c++ for the build's subprocesses. A call with no
        # input file (-dumpversion, -v, -print-*, ...) drops the glibc version from
        # the triple: zig 0.17 hands it to clang, which rejects a versioned triple
        # (exit 1). Compiles, links and -E keep it.
        for a in "$@"; do
          case "$a" in
            -) exec zig c++ -target x86_64-linux-gnu.2.28 -mcpu=baseline -g0 -fno-sanitize=undefined -Wno-error=date-time "$@" ;;
            -*) ;;
            *) exec zig c++ -target x86_64-linux-gnu.2.28 -mcpu=baseline -g0 -fno-sanitize=undefined -Wno-error=date-time "$@" ;;
          esac
        done
        exec zig c++ -target x86_64-linux-gnu -mcpu=baseline -g0 -fno-sanitize=undefined -Wno-error=date-time "$@"
        ZIG_CC_EOF
        chmod +x "$SRC_DIR/.zig-cc/c++"
        export CC="$SRC_DIR/.zig-cc/cc"
        export CXX="$SRC_DIR/.zig-cc/c++"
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
        SET "SOURCE_DATE_EPOCH=1700000000"
        SET "ZIG_LIBCXX="

        SET "CC=zig cc -target x86_64-windows-gnu -mcpu=baseline -g0 -fno-sanitize=undefined -Wno-error=date-time"
        SET "CXX=zig c++ -target x86_64-windows-gnu -mcpu=baseline -g0 -fno-sanitize=undefined -Wno-error=date-time"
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
        export SOURCE_DATE_EPOCH="1700000000"
        unset ZIG_LIBCXX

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
            cc_query_flags: None,
            archiver: Some(super::Archiver::Zig),
            unset_zig_libcxx: false,
            is_bash: true,
            host_is_windows: false,
            export_global_cache: false,
            export_local_cache: true,
            export_pkg_dir: true,
            source_date_epoch: None,
            shared_global_cache_dir: None,
            warn_shared_libcxx: false,
            verbosity_flags: vec![],
            strip: false,
            user_env: vec![],
            system_package_dir: None,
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
            cc_query_flags: None,
            archiver: Some(super::Archiver::Zig),
            unset_zig_libcxx: false,
            is_bash: true,
            host_is_windows: false,
            export_global_cache: true,
            export_local_cache: true,
            export_pkg_dir: true,
            source_date_epoch: None,
            shared_global_cache_dir: None,
            warn_shared_libcxx: false,
            verbosity_flags: vec![],
            strip: false,
            user_env: vec![],
            system_package_dir: None,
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
                cc_query_flags: None,
                archiver: Some(super::Archiver::Zig),
                unset_zig_libcxx: false,
                is_bash,
                host_is_windows: !is_bash,
                export_global_cache: false,
                export_local_cache: false,
                export_pkg_dir: false,
                source_date_epoch: None,
                shared_global_cache_dir: None,
                warn_shared_libcxx: false,
                verbosity_flags: vec![],
                strip: false,
                user_env: vec![],
                system_package_dir: Some(String::from(if is_bash {
                    "/v dir/$HOME"
                } else {
                    r"C:\v dir\%TEMP%"
                })),
            }
            .render()
        };
        let bash = render(true).unwrap();
        // The path is literal: `$HOME` must not expand.
        assert!(bash.contains(r#"--build-file "/src/my dir/\$HOME/build.zig""#));
        // Extra args stay one argument each and keep variable expansion.
        assert!(bash.contains(r#" "-Dname=a b" "-Dprefix=$PREFIX""#));
        // The system package dir is a literal path too, before extra args.
        assert!(
            bash.contains(r#"--search-prefix "$PREFIX" --system "/v dir/\$HOME" "-Dname=a b""#),
            "{bash}"
        );
        let cmd = render(false).unwrap();
        assert!(cmd.contains(r#"--build-file "C:\src\my dir\build.zig""#));
        // cmd doubles `%`, so a batch file passes `%TEMP%` literally.
        assert!(
            cmd.contains(r#"--system "C:\v dir\%%TEMP%%" "-Dname=a b""#),
            "{cmd}"
        );
    }

    #[test]
    fn test_build_script_verbosity_flags() {
        let render = |verbosity_flags: Vec<&'static str>| {
            super::BuildScriptContext {
                source_dir: String::from("src"),
                args: vec!["-Dfoo=bar".to_string()],
                cc_flags: None,
                cc_query_flags: None,
                archiver: Some(super::Archiver::Zig),
                unset_zig_libcxx: false,
                is_bash: true,
                host_is_windows: false,
                export_global_cache: false,
                export_local_cache: false,
                export_pkg_dir: false,
                source_date_epoch: None,
                shared_global_cache_dir: None,
                warn_shared_libcxx: false,
                verbosity_flags,
                strip: false,
                user_env: vec![],
                system_package_dir: None,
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
            cc_query_flags: None,
            archiver: Some(super::Archiver::Zig),
            unset_zig_libcxx: false,
            is_bash: false,
            host_is_windows: true,
            export_global_cache: false,
            export_local_cache: false,
            export_pkg_dir: false,
            source_date_epoch: None,
            shared_global_cache_dir: None,
            warn_shared_libcxx: false,
            verbosity_flags: vec![],
            strip: false,
            user_env: vec![],
            system_package_dir: None,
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
                cc_query_flags: None,
                archiver: Some(super::Archiver::Zig),
                unset_zig_libcxx: false,
                is_bash,
                host_is_windows: !is_bash,
                export_global_cache: true,
                export_local_cache: true,
                export_pkg_dir: true,
                source_date_epoch: None,
                shared_global_cache_dir: None,
                warn_shared_libcxx: true,
                verbosity_flags: vec![],
                strip: false,
                user_env: vec![],
                system_package_dir: None,
            }
            .render()
            .unwrap()
        };
        let bash = render(true);
        assert!(bash.contains(r#"if [ "${ZIG_LIBCXX:-}" = "shared" ]; then"#));
        assert!(bash.contains("WARNING: ZIG_LIBCXX=shared"));
        assert!(bash.contains("@rpath/libc++.1.dylib"));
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
                cc_query_flags: None,
                archiver: Some(super::Archiver::Zig),
                unset_zig_libcxx: false,
                is_bash,
                host_is_windows: !is_bash,
                export_global_cache: true,
                export_local_cache: true,
                export_pkg_dir: true,
                source_date_epoch: None,
                shared_global_cache_dir: Some(if is_bash {
                    "/ws/.pixi/scratch-v0/zig-global-cache".to_string()
                } else {
                    r"C:\ws\.pixi\scratch-v0\zig-global-cache".to_string()
                }),
                warn_shared_libcxx: false,
                verbosity_flags: vec![],
                strip: false,
                user_env: vec![],
                system_package_dir: None,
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

    #[test]
    fn test_build_script_strip() {
        let render = |is_bash: bool, host_is_windows: bool| {
            super::BuildScriptContext {
                source_dir: String::from("src"),
                args: vec![],
                cc_flags: None,
                cc_query_flags: None,
                archiver: Some(super::Archiver::Zig),
                unset_zig_libcxx: false,
                is_bash,
                host_is_windows,
                export_global_cache: false,
                export_local_cache: false,
                export_pkg_dir: false,
                source_date_epoch: None,
                shared_global_cache_dir: None,
                warn_shared_libcxx: false,
                verbosity_flags: vec![],
                strip: true,
                user_env: vec![],
                system_package_dir: None,
            }
            .render()
            .unwrap()
        };
        // linux/macOS target: llvm-strip on what the build installed.
        insta::assert_snapshot!(render(true, false), @r#"
        mkdir -p "$PREFIX"
        : > "$SRC_DIR/.zig-strip-stamp"
        sleep 1
        zig build --build-file "src/build.zig" --prefix "$PREFIX" --search-prefix "$PREFIX"
        find "$PREFIX" -type f -cnewer "$SRC_DIR/.zig-strip-stamp" | while IFS= read -r f; do
          case "$(od -An -tx1 -N8 "$f" | tr -d ' \n')" in
            7f454c46*|cffaedfe*|cefaedfe*|213c6172*|cafebabe0000000[1-9a-f]|cafebabe0000001[0-9a-f])
              echo "llvm-strip --strip-debug $f"
              llvm-strip --strip-debug "$f" || exit 1 ;;
          esac
        done || exit 1
        "#);
        // Windows target from a unix machine: delete the new .pdb files.
        insta::assert_snapshot!(render(true, true), @r#"
        mkdir -p "$PREFIX/Library"
        : > "$SRC_DIR/.zig-strip-stamp"
        sleep 1
        zig build --build-file "src/build.zig" --prefix "$PREFIX/Library" --search-prefix "$PREFIX/Library"
        find "$PREFIX/Library" -type f -iname '*.pdb' -cnewer "$SRC_DIR/.zig-strip-stamp" -print -delete
        "#);
        // Windows target on Windows: compare against the .pdb list from
        // before the build.
        insta::assert_snapshot!(render(false, true), @r#"
        if not exist "%LIBRARY_PREFIX%" mkdir "%LIBRARY_PREFIX%"
        dir /s /b "%LIBRARY_PREFIX%\*.pdb" > "%SRC_DIR%\.zig-pdb-before.txt" 2>nul
        zig build --build-file "src\build.zig" --prefix "%LIBRARY_PREFIX%" --search-prefix "%LIBRARY_PREFIX%"
        if errorlevel 1 exit 1
        for /f "delims=" %%f in ('dir /s /b "%LIBRARY_PREFIX%\*.pdb" 2^>nul') do (
          findstr /x /l /c:"%%f" "%SRC_DIR%\.zig-pdb-before.txt" >nul || del "%%f"
        )
        "#);
    }

    #[test]
    fn test_build_script_archiver() {
        let render = |archiver: Option<super::Archiver>, user_env: Vec<String>| {
            super::BuildScriptContext {
                source_dir: String::from("src"),
                args: vec![],
                cc_flags: Some(String::from(" -target x86_64-linux-gnu.2.28")),
                cc_query_flags: Some(String::from(" -target x86_64-linux-gnu")),
                archiver,
                unset_zig_libcxx: false,
                is_bash: true,
                host_is_windows: false,
                export_global_cache: false,
                export_local_cache: false,
                export_pkg_dir: false,
                source_date_epoch: None,
                shared_global_cache_dir: None,
                warn_shared_libcxx: false,
                verbosity_flags: vec![],
                strip: false,
                user_env,
                system_package_dir: None,
            }
            .render()
            .unwrap()
        };
        let zig = render(Some(super::Archiver::Zig), vec![]);
        assert!(
            zig.contains(r#"export AR="zig ar""#) && zig.contains(r#"export RANLIB="zig ranlib""#)
        );
        let llvm = render(Some(super::Archiver::Llvm), vec![]);
        assert!(llvm.contains(r#"export AR="llvm-ar""#), "{llvm}");
        assert!(llvm.contains(r#"export RANLIB="llvm-ranlib""#), "{llvm}");
        let none = render(None, vec![]);
        assert!(
            !none.contains("AR=") && none.contains("export CC="),
            "{none}"
        );
        let user = render(Some(super::Archiver::Llvm), vec!["AR".to_string()]);
        assert!(!user.contains("export AR=") && user.contains(r#"export RANLIB="llvm-ranlib""#));
    }
}
