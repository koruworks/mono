# `rquickjs` in Koru

`rquickjs` 0.15.0 wraps QuickJS-NG 0.18.0, a small JavaScript interpreter
written in C. It runs the script of a Frond. `koru-frond-runtime` is the only
crate that names it, and no `rquickjs` type crosses that crate's public API.

The version is pinned exactly. The C engine comes with the crate, so a version
bump is an engine change: rerun both phone gates below when moving it.

## Features that must stay off

| Feature | Why |
| --- | --- |
| `rust-alloc`, `allocator` | QuickJS then allocates through Rust, and the runtime's memory limit no longer bounds it |
| `bindgen` on a desktop target | upstream ships those bindings; turning it on makes libclang a requirement for building Koru |

`loader` is on, for the module entry point of a Frond.

## The phones generate their own bindings

`rquickjs-sys` ships generated bindings for Windows, macOS and Linux and none
for Android or iOS. Without `bindgen` the build script only **warns**, and the
crate then fails to compile with errors that do not mention bindings. The
`bindgen` feature is therefore turned on for those two targets alone, in
`crates/koru-frond-runtime/Cargo.toml`. Cargo's resolver keeps it out of a
desktop build.

bindgen loads libclang into a build script, and that has two traps:

- **It cannot find the compiler's own headers.** libclang looks for them beside
  the program that loaded it. The error is `'stdbool.h' file not found`; the
  answer is an explicit `-resource-dir`.
- **It does not know the phone's system headers.** It needs the target and the
  sysroot, passed in `BINDGEN_EXTRA_CLANG_ARGS_<target>`.

Both runners set these:

| Command | On | Result |
| --- | --- | --- |
| `apps\android\koru.bat check-frond` | Windows, macOS or Linux with the NDK | passes on Windows with NDK 30.0.15729638 (2026-12-29) |
| `./apps/ios/koru.sh check-frond` | a Mac with Xcode | **not run yet** |

They prove that the C compiles and the bindings generate for each target. They
do not link: only the desktop app, `koru`, uses the crate. `android-check` and
`macos-check` in `ci.yml` repeat them on `main`.

## Windows

A desktop build needs only the C compiler that Rust's MSVC target already
needs. Upstream calls its MSVC support experimental, and the build passes
`/experimental:c11atomics`.
