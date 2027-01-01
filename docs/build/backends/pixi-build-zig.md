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
- **Zig C toolchain everywhere**: exports `CC`/`CXX` (wrappers around
  `zig cc`/`zig c++` on unix build machines), `AR="zig ar"` and
  `RANLIB="zig ranlib"` (`llvm-ar`/`llvm-ranlib` or the system `ar` on
  macOS build machines) so build steps that
  spawn external tools compile and link with zig for the same target; see
  `export-c-toolchain`
- **Controlled caches**: keeps `ZIG_LOCAL_CACHE_DIR` inside the work
  directory and points `ZIG_GLOBAL_CACHE_DIR` at pixi's per-workspace
  scratch directory so the compiled build system and `compiler_rt` are
  reused across the workspace's builds (zig 0.17 compiles its build system
  into the global cache on first use), overriding the HOME-based default
  the conda-forge zig activation sets; see `shared-global-cache`, or
  provide either variable through the `env` option to take over; fetched
  URL dependencies are unpacked into the work directory
  (`ZIG_LOCAL_PKG_DIR`), never into the source tree
- **Stable build time**: exports `SOURCE_DATE_EPOCH=1700000000` in place
  of rattler-build's value (the build's start time), so tools that honour it
  and the `-source-date-epoch` clang records in Windows PDBs do not change
  from build to build; set `SOURCE_DATE_EPOCH` through `env` to choose
  another value. (`__DATE__`/`__TIME__` are an error in zig cc at `-O1` and
  above, `-Werror=date-time`, so `build.zig` C code cannot use them in
  release modes.) This does not make every package byte-identical across
  builds: macOS debug maps record object-file times, and Windows PDBs of C
  code record zig's random temporary object names
- **`ZIG_LIBCXX` unset**: conda-forge's zig activation sets
  `ZIG_LIBCXX=shared` inside rattler-build, and its macOS zig then links C++
  against `@rpath/libc++.1.dylib` with no `LC_RPATH`, so the binary aborts at
  load (measured with zig 0.17.1 on osx-64). The backend unsets it, so C++
  links zig's bundled static libc++ on every platform; set it through `env`
  to opt back in
- **Platform floors as run requirements**: `__glibc >=<glibc-version>` on
  linux and `__osx >=<macos-deployment-target>` on macOS (see the platform
  table below)
- **Optional stripping**: `strip = true` removes debug information from the
  installed files (see `strip`)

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
supported target, so building for another platform, including another
operating system, needs no extra toolchain packages:

```shell
pixi build --target-platform linux-aarch64   # on a linux-64 machine
pixi build --target-platform osx-arm64       # on a linux-64 machine
pixi build --target-platform win-64          # on a linux-64 machine
```

Cross builds from linux-64 to linux-aarch64, osx-64, osx-arm64 and win-64
are the tested path; their artifacts are executed on real machines of each
platform in the backend's CI.

The conda target platform maps to zig target triples as follows:

| conda platform | zig `-Dtarget` |
|---|---|
| `linux-64` | `x86_64-linux-gnu.<glibc-version>` |
| `linux-aarch64` | `aarch64-linux-gnu.<glibc-version>` |
| `osx-64` | `x86_64-macos.<macos-deployment-target>` |
| `osx-arm64` | `aarch64-macos.<macos-deployment-target>` |
| `win-64` | `x86_64-windows-<windows-abi>` |
| `win-arm64` | `aarch64-windows-<windows-abi>` |
| `wasi-wasm32` | `wasm32-wasi` |

Other linux architectures (ppc64le, s390x, riscv64, loongarch64, armv6/7) map
analogously. For platforms without a known mapping the backend errors and the
`target` option must be set explicitly.

The version in the triple becomes a run requirement of the package:
`__glibc >=<glibc-version>` on linux, `__osx >=<macos-deployment-target>` on
macOS. conda-forge packages get these from the sysroot and macOS SDK
packages' run exports; a zig build uses neither, so the backend adds them
itself. Without them a package installs on an older system and then fails to
start. No requirement is added when `target` is set, when `standard-options`
is `false`, or when the version is set to an empty string.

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

The glibc version appended to `*-linux-gnu` triples, and the floor of the
package's `__glibc` run requirement. The default matches the conda-forge
sysroot. Set to an empty string to omit the suffix (zig's own default applies)
and the requirement.

### `windows-abi`

- **Type**: `String` (one of `gnu`, `msvc`)
- **Default**: `gnu`

The ABI for Windows targets. `gnu` (MinGW-w64/UCRT) works out of the box on
every build machine because zig bundles the MinGW headers and UCRT import
libraries; `msvc` requires MSVC libraries to be available.

### `macos-deployment-target`

- **Type**: `String`
- **Default**: `13.0`

Minimum macOS version appended to `*-macos` triples, e.g. `11.0`, and the
floor of the package's `__osx` run requirement. zig 0.17's own default is
15.0; the backend's `13.0` is the floor other zig-built conda packages target
with the same zig. Set to an empty string to omit the suffix (zig's default
applies, the binaries are stamped `minos 15.0`) and the requirement.

### `standard-options`

- **Type**: `Boolean`
- **Default**: `true`

Set to `false` when the project's `build.zig` does not use
`b.standardTargetOptions`/`b.standardOptimizeOption`; the backend then emits
no `-D` flags at all, so only `extra-args` control the zig build, and no
`__glibc`/`__osx` run requirement is added. The exported `CC`/`CXX` (see
`export-c-toolchain`) still target the platform's triple.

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

On non-mac build machines the backend enables rattler-build's
[builtin ad-hoc codesigning](https://rattler-build.prefix.dev/dev/compilers/#builtin-codesigning-for-macos-cross-compilation)
(`RATTLER_BUILD_BUILTIN_CODESIGN`, unless the caller sets it), so when
relocation is forced on for a macOS cross build, binaries modified by
relinking are re-signed without Apple's `codesign`.
In-place rewrites (e.g. absolute prefix paths to host dylibs) then work;
edits that must grow the binary, like adding an rpath, still require a mac
build machine.

### `export-c-toolchain`

- **Type**: `Boolean`
- **Default**: `true`

Exports `CC`, `CXX`, `AR` and `RANLIB` pointing at zig's C toolchain
(targeting the platform's triple), plus untargeted
`CC_FOR_BUILD`/`CXX_FOR_BUILD` for tools that must run on the build machine
during cross builds. This routes configure/make steps and dependency build
scripts through zig. Note that C/C++ sources compiled inside `build.zig`
always use zig's bundled clang regardless of this setting.

On unix build machines `CC` and `CXX` are small generated wrappers
(`$SRC_DIR/.zig-cc/cc` and `c++`) rather than `zig cc -target ...`:

- a call without an input file (`-dumpversion`, `-dumpmachine`, `-v`,
  `-print-*`, ...) uses the triple without its glibc version, because zig
  0.17 hands such calls to clang, which rejects `x86_64-linux-gnu.2.28` and
  exits 1, so configure scripts would declare the compiler broken; compiles,
  links and `-E` keep the version;
- the wrappers (and the Windows exports) put `-g0 -fno-sanitize=undefined
  -Wno-error=date-time` first, restoring the defaults of a plain `cc`: zig cc
  otherwise emits DWARF at `-O1`+ without `-g`, inserts UBSan traps when no
  `-O` is given, and turns `__DATE__`/`__TIME__` into errors at `-O1`+.
  Flags the build passes come later and win.

On macOS build machines `AR`/`RANLIB` are not `zig ar`: conda-forge's
macOS zig cannot create an archive (`zig ar rcs` fails with "unable to open
'<archive>': No such file or directory"; the official ziglang.org build
works; zig 0.17.1 build 1). What is exported instead depends on the target:

- macOS targets: nothing; the system's (Apple's) `ar` and `ranlib` handle
  Mach-O objects;
- linux and Windows targets: `AR=llvm-ar` and `RANLIB=llvm-ranlib`, and
  `llvm-tools` joins the build requirements (unless `env` sets both).
  Apple's `ranlib` indexes only Mach-O members, so the linker would not
  find any symbol in an archive of ELF or COFF objects.

If a `build.zig` runs such tools itself (`addSystemCommand`), pass
`$CC`/`$AR` and the target as arguments rather than reading them inside
the command: zig caches a command's output by its arguments, not by its
environment, so a build for another target could reuse the wrong archive.
Reading stdin without `-x` (`echo | $CC -E -dM -`) fails in zig 0.17.1 with
or without a glibc version (`unsupported option '-mcpu='`); pass `-x c`.
Any of these variables set through `env` keeps the user's value.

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
package build. Without a pixi scratch directory (an older pixi) the backend
falls back to the per-build directory. The *local* cache is always per
build. An explicit `ZIG_GLOBAL_CACHE_DIR` in `env` overrides both.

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

The spec may be channel-qualified (tested with pixi 0.87.0), e.g. to build
with conda-forge's pre-release zig from its `zig_dev` label:

```toml
[workspace]
channels = ["conda-forge/label/zig_dev", "conda-forge"]

[package.build.config]
toolchain-package = "conda-forge/label/zig_dev::zig>=0.17"
```

The channel must also be listed in the workspace `channels`; a dependency
cannot reach a channel the workspace does not use. Drop any `zig` entry from
`[package.build-dependencies]`, which would otherwise constrain the same
package.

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

Environment variables set during the build. A variable set here replaces
the value the backend would export: `ZIG_GLOBAL_CACHE_DIR`,
`ZIG_LOCAL_CACHE_DIR`, `ZIG_LOCAL_PKG_DIR`, `SOURCE_DATE_EPOCH`, the C
toolchain variables (`CC`, `CXX`, `AR`, `RANLIB`, `CC_FOR_BUILD`,
`CXX_FOR_BUILD`), and `ZIG_LIBCXX`, which the backend otherwise unsets.

```toml
[package.build.config]
env = { ZIG_VERBOSE = "1" }
```

### `extra-input-globs`

- **Type**: `Array<String>`
- **Default**: `[]`
- **Target Merge Behavior**: `Overwrite` — platform-specific globs completely replace base globs

Extra input globs considered for rebuild detection, in addition to the
defaults (`**/*.zig`, `build.zig`, `**/build.zig.zon`, and the exclusion
`!**/zig-pkg/**`).

### `strip`

- **Type**: `Boolean`
- **Default**: `false`

Remove debug information from the files the build installs. zig keeps DWARF
in release builds (and writes a `.pdb` next to every Windows binary, even at
`-g0`), which often makes up most of a package.

- linux and macOS targets: every ELF and Mach-O file and static archive the
  build installed goes through `llvm-strip --strip-debug`; symbol tables
  stay, so backtraces keep function names. `llvm-tools` joins the build
  requirements, because `zig objcopy` cannot strip (zig 0.17.1). `llvm-strip`
  re-signs ad-hoc-signed Mach-O files, which arm64 macOS requires.
- Windows targets: the `.pdb` files the build created are deleted.
- Other targets (wasm) are left as built.

The build script marks the start of the build and strips only files
changed after it, so files from host dependencies in the prefix are left
alone. (A host file whose change time moves during the build, e.g. by
another hardlink to the same package cache file, may be stripped too; that
is harmless, because `llvm-strip` writes a new file instead of changing the
cached one, and only files the build added are packaged.) Stripping a linux
or macOS target on a Windows build machine is an error.
Stripping does not make macOS binaries byte-identical between builds: zig's
`LC_UUID` is computed before stripping, over debug data that records
object-file times.

```toml
[package.build.config]
strip = true
```

### `system-package-dir`

- **Type**: `String` (a directory, relative to the manifest)
- **Default**: unset

Build in zig's system package mode, `zig build --system <dir>`: zig never
fetches, and every URL dependency of `build.zig.zon` (transitively) must be
present as `<dir>/<hash>/`. URL dependencies then build offline and
reproducibly. To fill the directory, let zig fetch once and copy what it
unpacked:

```shell
zig build --fetch                      # unpacks into ./zig-pkg/<hash>/
mkdir -p zig-vendor && cp -r zig-pkg/* zig-vendor/
```

zig uses these directories as they are and does not re-hash them, so commit
them and review changes like any vendored code. The directory is added to
the input globs. A missing directory is an error. The backend then does not
export `ZIG_LOCAL_PKG_DIR` (zig 0.17.1 looks for packages there even in
system mode, ignoring `--system`; setting it through `env` therefore
overrides this option).

```toml
[package.build.config]
system-package-dir = "zig-vendor"
```

### `debug-dir`

Deprecated: accepted for compatibility with older manifests and has no
effect.

### Full example

Every option declared once. Most carry a non-default value;
`binary-relocation`, `export-c-toolchain` and `toolchain-package` keep their
defaults, spelled out so the keys stay parsed. This is the manifest of the
backend testbed's `options-zig` drift test, which builds it on linux-64 and
asserts each option's effect; it is kept byte-identical there and checked
on every update cycle.

Per-target sections (`[package.build.target.<platform>.config]`) merge into
the base config when building for that platform: `extra-args` and
`extra-input-globs` are **replaced wholesale** by the target's list when it
is non-empty, `env` **merges** with the target's entries winning on
conflicts, and every scalar option is **target-wins** when set. `target =
"native"` and `standard-options = false` are omitted here because they
suppress the `-D` flags the other options produce.

```toml
# Full-surface drift test for the pixi-build-zig backend: every
# `[package.build.config]` option declared once, with a non-default value
# where one still builds natively on linux-64 (`binary-relocation`,
# `export-c-toolchain` and `toolchain-package` keep their defaults, spelled
# out so the keys stay parsed; `target` and `standard-options` stay unset
# so the -D flags are emitted; `debug-dir` is deprecated and has no effect). The backend docs ("Full example") carry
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

# glibc-version = "2.31" below gives the package a `__glibc >=2.31` run
# requirement; pixi assumes glibc 2.28 unless the workspace declares more.
[system-requirements]
libc = "2.31"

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
# llvm-strip --strip-debug on what the build installed; adds llvm-tools to
# the build environment.
strip = true
# zig build --system zig-vendor: the URL dependency in build.zig.zon does
# not resolve, so it must come from zig-vendor/<hash>/ (no fetching).
system-package-dir = "zig-vendor"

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
depends on the URL being reachable. For offline, reproducible builds either
vendor the dependency as a path dependency, or keep the URL dependency and
vendor zig's unpacked copy by hash with `system-package-dir`.

## Limitations

- **conda-forge zig patches.** The conda-forge `zig` package is built from
  source with patches that change what the compiler emits. The one that
  matters for packages: on macOS, with `ZIG_LIBCXX=shared` (the conda
  activation sets it inside rattler-build), `zig c++` links C++ against
  `@rpath/libc++.1.dylib` instead of its bundled static libc++, adds no
  `LC_RPATH`, and the binary aborts at load. Before zig 0.17.1 build 1 a
  similar probe applied to `libc++.so*` on linux, and every dynamically
  linked linux binary gained extra glibc `NEEDED` entries (`libm`,
  `libresolv`, `libdl`, `librt`, `libutil`); both are gone. The backend
  unsets `ZIG_LIBCXX` (see the overview); if you set it through `env`, it
  warns on native macOS builds when the value is `shared`, and the package
  then needs `libcxx` as a run dependency and an rpath to it. To build with the unpatched upstream
  compiler, see `toolchain-package`.
- **Known zig 0.17 behaviours that reach packages** (measured while
  building other conda packages with zig):
  `-mtune=X` in a package's own flags is taken as the CPU (it overrides
  `-mcpu=baseline`; `-mtune=generic` is an error); conda-forge's Windows C++
  libraries are MSVC ABI and cannot be linked from zig's libc++ (C APIs
  work); zig writes a `.pdb` for Windows binaries even at `-g0`, which is
  shipped (unless `strip` is set) and differs on every link; zig's Mach-O
  linker can bind the wrong slot for `&weak_symbol + k` in C/C++.
- **zig 0.17 build system.** `zig build` now compiles its maker and
  configurer from `lib/zig/compiler` into the global cache on first use, so
  a `toolchain-package` substitute must ship `lib/zig` whole, and a cold
  global cache costs about 100 s (see `shared-global-cache`).

- Cross-compiling to macOS system frameworks requires an SDK; plain
  executables and libraries work without one.
- When cross-compiling for macOS from a non-mac machine, binary relocation
  is skipped (see `binary-relocation` above), so nothing adds an rpath for
  dylibs from conda host dependencies (their install names are
  `@rpath/...`). Add it in `build.zig`, which zig honours:
  `mod.addRPathSpecial("@loader_path/../lib")` for executables in `bin/`.
  Self-contained binaries, the common case for zig, need nothing.
- On Windows the build installs into `%LIBRARY_PREFIX%` (the `Library\`
  subdirectory of the prefix), following the conda convention.
