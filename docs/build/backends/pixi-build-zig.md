# pixi-build-zig

The `pixi-build-zig` backend builds projects that use the
[Zig build system](https://ziglang.org/learn/build-system/) (`build.zig`).
Because zig is a native cross-compiler that ships its own libc headers,
MinGW-w64/UCRT import libraries and macOS link stubs, this backend treats
cross-compilation as the normal case: it always passes an explicit target
derived from the platform the package is built for, so `pixi build
--target-platform` works the same way a native build does.

!!! warning
    `pixi-build` is a preview feature, and will change until it is stabilized.
    This is why we require users to opt in to that feature by adding "pixi-build" to `workspace.preview`.

    ```toml
    [workspace]
    preview = ["pixi-build"]
    ```

## Overview

The backend automatically generates conda packages from Zig projects by:

- **Using Zig Build**: runs `zig build --prefix $PREFIX`, so artifacts marked
  with `b.installArtifact()` land in the right place in the conda prefix
- **Explicit targets**: derives `-Dtarget`/`-Dcpu` from the conda target
  platform (`-Dcpu=baseline` by default, so packages run on any machine of
  the target architecture, not just ones with the build machine's CPU
  features)
- **Pinned glibc**: linux targets default to `*-linux-gnu.2.28`, matching the
  conda-forge sysroot
- **Release builds by default**: `-Doptimize=ReleaseFast` unless configured
  otherwise
- **Conda host dependencies**: passes `--search-prefix` so headers and
  libraries from host dependencies resolve
- **Build log verbosity**: no extra flags by default; `pixi -vv` adds
  `--summary all` (the step tree) and `pixi -vvv` also adds `--verbose`
  (every command zig runs)
- **Zig C toolchain everywhere**: exports `CC="zig cc ..."`,
  `CXX="zig c++ ..."`, `AR="zig ar"` and `RANLIB="zig ranlib"` so build steps
  that spawn external tools compile and link with zig for the same target
- **Controlled caches**: keeps `ZIG_LOCAL_CACHE_DIR` inside the work
  directory and points `ZIG_GLOBAL_CACHE_DIR` at pixi's per-workspace
  scratch directory so the compiled build system and `compiler_rt` are
  reused across the workspace's builds (zig 0.17 compiles its build system
  into the global cache on first use), overriding the HOME-based default
  the conda-forge zig activation sets; see `shared-global-cache`, or
  provide either variable through the `env` option to take over; fetched
  URL dependencies are unpacked into the work directory
  (`ZIG_LOCAL_PKG_DIR`), never into the source tree

## Basic Usage

To use the Zig backend in your `pixi.toml`, add it to your package's build configuration:

```toml
[package]
name = "zig_package"
version = "0.1.0"

[package.build]
backend = { name = "pixi-build-zig", version = "*" }
```

### Metadata from build.zig.zon

When `[package]` omits `name` or `version`, the backend reads them from
`build.zig.zon` (`.name` / `.version`) next to the manifest — both the
zig ≥ 0.14 enum-literal form (`.name = .my_package`) and the older string
form are understood. A project with a zon manifest can therefore keep its
`[package]` table empty:

```toml
[package]

[package.build]
backend = { name = "pixi-build-zig", version = "*" }
```

Note that zon names are zig identifiers, so they cannot contain hyphens.
Set `ignore-zon-manifest = true` in the config to opt out.

### build.zig Requirements

The backend assumes the ecosystem convention that `build.zig` calls
`b.standardTargetOptions` and `b.standardOptimizeOption`, which register the
`-Dtarget`, `-Dcpu` and `-Doptimize` options. Projects that do not follow the
convention can set `standard-options = false` (see below).

Artifacts must be marked for installation with `b.installArtifact()`:

- **Executables** → `$PREFIX/bin/`
- **Libraries** → `$PREFIX/lib/`
- **Headers** → `$PREFIX/include/`

Example `build.zig`:

```zig
pub fn build(b: *std.Build) void {
    const target = b.standardTargetOptions(.{});
    const optimize = b.standardOptimizeOption(.{});

    const exe = b.addExecutable(.{
        .name = "my-tool",
        .root_module = b.createModule(.{
            .root_source_file = b.path("src/main.zig"),
            .target = target,
            .optimize = optimize,
        }),
    });

    // This marks the executable for installation
    b.installArtifact(exe);
}
```

### Required Dependencies

The backend automatically adds `zig` to your build dependencies. You can add
it explicitly if you need a specific version:

```toml
[package.build-dependencies]
zig = ">=0.17.0,<0.18"
```

## Cross-compilation

The zig compiler that runs on the build machine can produce binaries for any
supported target, so building for another platform of the same OS family
works without any extra toolchain packages:

```shell
pixi build --target-platform linux-aarch64   # on a linux-64 machine
pixi build --target-platform win-arm64       # on a win-64 machine
```

The conda target platform maps to zig target triples as follows:

| conda platform | zig `-Dtarget` |
|---|---|
| `linux-64` | `x86_64-linux-gnu.<glibc-version>` |
| `linux-aarch64` | `aarch64-linux-gnu.<glibc-version>` |
| `osx-64` | `x86_64-macos[.<macos-deployment-target>]` |
| `osx-arm64` | `aarch64-macos[.<macos-deployment-target>]` |
| `win-64` | `x86_64-windows-<windows-abi>` |
| `win-arm64` | `aarch64-windows-<windows-abi>` |
| `wasi-wasm32` | `wasm32-wasi` |

Other linux architectures (ppc64le, s390x, riscv64, loongarch64, armv6/7) map
analogously. For platforms without a known mapping the backend errors and the
`target` option must be set explicitly.

## Configuration Options

You can customize the backend behavior using the `[package.build.config]`
section in your `pixi.toml`.

### `target`

- **Type**: `String`
- **Default**: derived from the target platform

Override the zig target triple passed as `-Dtarget`. The special value
`"native"` suppresses `-Dtarget`/`-Dcpu` entirely, producing a host-native
build (not recommended for redistributable packages).

```toml
[package.build.config]
target = "x86_64-linux-musl"
```

### `cpu`

- **Type**: `String`
- **Default**: `baseline`

The CPU feature set passed as `-Dcpu`. The default `baseline` produces
binaries that run on any machine of the target architecture. Raise it for
specialized builds, e.g. `x86_64_v3`.

### `optimize`

- **Type**: `String` (one of `Debug`, `ReleaseSafe`, `ReleaseFast`, `ReleaseSmall`)
- **Default**: `ReleaseFast`

The optimization mode passed as `-Doptimize`.

### `glibc-version`

- **Type**: `String`
- **Default**: `2.28`

The glibc version appended to `*-linux-gnu` triples. The default matches the
conda-forge sysroot. Set to an empty string to omit the suffix.

### `windows-abi`

- **Type**: `String` (one of `gnu`, `msvc`)
- **Default**: `gnu`

The ABI for Windows targets. `gnu` (MinGW-w64/UCRT) works out of the box on
every build machine because zig bundles the MinGW headers and UCRT import
libraries; `msvc` requires MSVC libraries to be available.

### `macos-deployment-target`

- **Type**: `String`
- **Default**: unset

Minimum macOS version appended to `*-macos` triples, e.g. `11.0`.

### `standard-options`

- **Type**: `Boolean`
- **Default**: `true`

Set to `false` when the project's `build.zig` does not use
`b.standardTargetOptions`/`b.standardOptimizeOption`; the backend then emits
no `-D` flags at all and only `extra-args` control the build.

### `ignore-zon-manifest`

- **Type**: `Boolean`
- **Default**: `false`

Ignore `build.zig.zon` and rely only on the `pixi.toml` project model for
package metadata (see "Metadata from build.zig.zon" above).

### `binary-relocation`

- **Type**: `Boolean`
- **Default**: `true`, except when cross-compiling for macOS from a non-mac
  machine

Whether rattler-build relocates binaries (rpath/install-name rewriting)
after the build. When cross-compiling for macOS from linux or Windows the
backend disables relocation automatically: adding the default `lib/` rpath
requires `install_name_tool`, which only exists on macOS (rattler-build's
builtin Mach-O relinker can only rewrite paths in place), and zig links and
ad-hoc-signs its artifacts itself. Set this option to force either
behavior.

When relocation is forced on for a macOS cross build, the backend enables
rattler-build's
[builtin ad-hoc codesigning](https://rattler-build.prefix.dev/dev/compilers/#builtin-codesigning-for-macos-cross-compilation)
(`RATTLER_BUILD_BUILTIN_CODESIGN`) automatically on non-mac build machines,
so binaries modified by relinking are re-signed without Apple's `codesign`.
In-place rewrites (e.g. absolute prefix paths to host dylibs) then work;
edits that must grow the binary, like adding an rpath, still require a mac
build machine.

### `export-c-toolchain`

- **Type**: `Boolean`
- **Default**: `true`

Exports `CC`, `CXX`, `AR` and `RANLIB` pointing at zig's C toolchain
(targeting the same triple as the zig build), plus untargeted
`CC_FOR_BUILD`/`CXX_FOR_BUILD` for tools that must run on the build machine
during cross builds. This routes configure/make steps and dependency build
scripts through zig. Note that C/C++ sources compiled inside `build.zig`
always use zig's bundled clang regardless of this setting.

### `shared-global-cache`

- **Type**: `Boolean`
- **Default**: `true`

Where zig's *global* cache lives. The global cache holds content-addressed
artifacts that do not depend on the package being built: the compiled
build-system maker and configurer (zig ≥ 0.17 compiles them on first use,
roughly 100 s and 1 GB of RAM cold), `compiler_rt`, and libc stubs per
target. By default the backend places it in pixi's per-workspace scratch
directory (`.pixi/scratch-v0/zig-global-cache`) so every build of the
workspace — native and cross — reuses it. Set to `false` to keep it under
the build's work directory instead, paying the first-use compile on every
package build. The *local* cache is always per build. An explicit
`ZIG_GLOBAL_CACHE_DIR` in `env` overrides both.

```toml
[package.build.config]
shared-global-cache = false
```

### `toolchain-package`

- **Type**: `String` (a conda match spec)
- **Default**: `zig`

The package the backend adds to the build requirements to provide the zig
toolchain. It must put a `zig` executable on `PATH`. Use it to build with a
toolchain other than conda-forge's `zig`, for example a package that
repackages the official ziglang.org binaries without conda-forge's patches
(see "conda-forge zig patches" under Limitations). A version constraint is
allowed:

```toml
[package.build.config]
toolchain-package = "zig-upstream ==0.17.0"
```

Note that a user-declared `zig` entry in `[package.build-dependencies]`
still pulls conda-forge `zig` alongside the substitute; drop it when
switching toolchains.

The spec may be channel-qualified, e.g. to build with conda-forge's
pre-release zig from its `zig_dev` label:

```toml
[workspace]
channels = ["conda-forge/label/zig_dev", "conda-forge"]

[package.build.config]
toolchain-package = "conda-forge/label/zig_dev::zig>=0.17"
```

The channel must also be listed in the workspace `channels`; a dependency
cannot reach a channel the workspace does not use. Declaring the same
thing as a regular build dependency,
`zig = { version = ">=0.17", channel = "conda-forge/label/zig_dev" }`,
is equivalent.

### `extra-args`

- **Type**: `Array<String>`
- **Default**: `[]`
- **Target Merge Behavior**: `Overwrite` — platform-specific arguments completely replace base arguments

Additional command-line arguments appended to the `zig build` command after
the arguments the backend derives itself. Each entry reaches `zig build` as
exactly one argument, quoted for the build script's shell: spaces and shell
syntax stay literal, while environment variable references (`$PREFIX` in
bash, `%PREFIX%` in cmd.exe) still expand. A line break in an entry is an
error on Windows.

```toml
[package.build.config]
extra-args = ["-Dfeature=on"]
```

### `env`

- **Type**: `Map<String, String>`
- **Default**: `{}`
- **Target Merge Behavior**: `Merge` — platform variables override base variables with the same name, others are merged

Environment variables set during the build.

```toml
[package.build.config]
env = { ZIG_VERBOSE = "1" }
```

### `extra-input-globs`

- **Type**: `Array<String>`
- **Default**: `[]`
- **Target Merge Behavior**: `Overwrite` — platform-specific globs completely replace base globs

Extra input globs considered for rebuild detection, in addition to the
defaults (`**/*.zig`, `build.zig`, `build.zig.zon`).

### Full example

Every option declared once, with non-default values that stay mutually
compatible. This is the manifest of the backend testbed's `options-zig`
drift test, kept byte-identical there and checked on every update cycle.

Per-target sections (`[package.build.target.<platform>.config]`) merge into
the base config when building for that platform: `extra-args` and
`extra-input-globs` are **replaced wholesale** by the target's list when it
is non-empty, `env` **merges** with the target's entries winning on
conflicts, and every scalar option is **target-wins** when set. `target =
"native"` and `standard-options = false` are omitted here because they
suppress the `-D` flags the other options produce.

```toml
# Full-surface drift test for the pixi-build-zig backend: every
# `[package.build.config]` option declared once with a non-default value,
# built natively on linux-64 only. The backend docs ("Full example") carry
# this file verbatim; the update-and-rebase skill diffs the two.

[workspace]
authors = ["luciorq <luciorqueiroz@gmail.com>"]
channels = ["conda-forge"]
name = "options-zig"
platforms = ["linux-64"]
version = "0.1.0"
preview = ["pixi-build"]

[dependencies]
options_zig = { path = "." }

[tasks]
options = "options-zig"

# ignore-zon-manifest = true below, so name and version must come from here
# (the build.zig.zon deliberately carries different values).
[package]
name = "options_zig"
version = "0.3.0"

[package.build]
backend = { name = "pixi-build-zig", version = "*" }

[package.build-dependencies]
zig = "0.17.*"

[package.build.config]
# `target` stays at its default (derived from the conda platform) so the
# -Dtarget/-Dcpu/-Doptimize flags below are emitted.
cpu = "x86_64_v2"
optimize = "ReleaseSafe"
glibc-version = "2.31"
# Project option consumed by build.zig: b.option([]const u8, "greeting", ...).
extra-args = ["-Dgreeting=drift"]
# Harmless variable; build.zig echoes it so it shows up in the build log.
env = { OPTIONS_ZIG_DEMO = "drift-test" }
# assets/banner.txt is embedded by build.zig, so edits must trigger rebuilds.
extra-input-globs = ["assets/**"]
ignore-zon-manifest = true
# Per-build global cache: the work directory gains .zig-global-cache.
shared-global-cache = false
binary-relocation = true
export-c-toolchain = true
# The default provider, spelled out so the key stays parsed.
toolchain-package = "zig"

# Per-target overrides merge into the base config: `extra-args` and
# `extra-input-globs` are replaced wholesale, `env` merges with the target's
# entries winning, scalars are target-wins. These two platforms are not
# built; the sections exercise the parse and merge path.
[package.build.target.win-64.config]
windows-abi = "msvc"

[package.build.target.osx-arm64.config]
macos-deployment-target = "12.0"
```

## build.zig.zon dependencies

Path dependencies (`.my_dep = .{ .path = "vendor/my_dep" }`) are fully
supported and hermetic — vendoring dependencies this way is the
recommended approach for conda packages. The backend watches every
`build.zig.zon` in the source tree, so edits to vendored manifests trigger
rebuilds.

URL dependencies also work: the build environment is not
network-sandboxed, so zig fetches them during the build, and the zon `hash`
field still pins the content. zig (0.17 and later) would unpack them into a
`zig-pkg/` directory inside the package's source tree; the backend points
`ZIG_LOCAL_PKG_DIR` at the work directory instead, so a build never writes
into your checkout, and the compressed packages stay in the global cache
(see `shared-global-cache`), so later builds re-extract them without
network access. `zig-pkg/` directories, such as one left by a manual
`zig build`, are excluded from the input globs. Set `ZIG_LOCAL_PKG_DIR`
through the `env` option to take over. Note the trade-off: a first build
depends on the URL being reachable, so prefer vendoring for
reproducibility.

## Limitations

- **conda-forge zig patches.** The conda-forge `zig` package is built from
  source with patches that change what the compiler emits. The one that
  matters for packages: on macOS, `zig c++` prefers a *shared* libc++ over
  its bundled static one when a `libc++*.dylib` sits next to zig's lib
  directory and `ZIG_LIBCXX=shared` is set (the conda activation sets it
  inside rattler-build). Before zig 0.17.1 build 1 this also applied to
  `libc++.so*` on linux, and every dynamically linked linux binary gained
  extra glibc `NEEDED` entries (`libm`, `libresolv`, `libdl`, `librt`,
  `libutil`); both are gone. A shared libc++ silently gives C++ artifacts a runtime
  dependency on `libcxx` that the package does not declare. On native
  macOS builds the backend prints a warning at build time when
  `ZIG_LIBCXX=shared` and a libc++ dylib is in the build prefix; declare
  `libcxx` as a host dependency (its run-exports cover the runtime), keep
  it out of build dependencies, or set `env = { ZIG_LIBCXX = "static" }`. To build with the unpatched
  upstream compiler, see `toolchain-package`.
- **zig 0.17 build system.** `zig build` now compiles its maker and
  configurer from `lib/zig/compiler` into the global cache on first use, so
  a `toolchain-package` substitute must ship `lib/zig` whole, and a cold
  global cache costs about 100 s (see `shared-global-cache`).

- Cross-compiling to macOS system frameworks requires an SDK; plain
  executables and libraries work without one.
- When cross-compiling for macOS from a non-mac machine, binary relocation
  is skipped (see `binary-relocation` above). Packages whose binaries link
  dylibs from conda host dependencies should be built on a mac in that
  case; self-contained binaries — the common case for zig — are unaffected.
- On Windows the build installs into `%LIBRARY_PREFIX%` (the `Library\`
  subdirectory of the prefix), following the conda convention.
