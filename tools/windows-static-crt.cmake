# CMake toolchain file for the SDL3 build on Windows (MSVC): use the static C runtime.
#
# .cargo/config.toml links the executables with `+crt-static`, so that they start on a Windows without the
# Visual C++ Redistributable (VCRUNTIME140.dll). SDL3 is built by CMake (sdl3-sys, `bundled-sdl`) and would use
# the dynamic runtime (/MD) by default, which does not link with the static one (unresolved `__imp_*`).
# Used through CMAKE_TOOLCHAIN_FILE in .github/workflows/release.yml; `cargo xwin` sets the same itself.
set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded")
