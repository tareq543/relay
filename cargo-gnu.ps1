$toolchain="stable-x86_64-pc-windows-gnu"
$env:Path="$PSScriptRoot\target\llvm-mingw-20261215-ucrt-x86_64\bin;$(rustup run $toolchain rustc --print sysroot)\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained;$env:Path"
$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="x86_64-w64-mingw32-clang.exe"
$env:RUSTFLAGS="-Clink-self-contained=no"
rustup run $toolchain cargo @args
exit $LASTEXITCODE
