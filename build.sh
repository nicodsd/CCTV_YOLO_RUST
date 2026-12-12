#!/usr/bin/env bash
# Entorno de compilación en Git Bash: el `link` de Git Bash no es el de Visual Studio.
set -e
export PATH="$HOME/.cargo/bin:$PATH"
MSVC="/c/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools/VC/Tools/MSVC/14.44.35207"
SDK="/c/Program Files (x86)/Windows Kits/10"
SDKVER="10.0.26100.0"
export PATH="$MSVC/bin/Hostx64/x64:$PATH"
export LIB="$MSVC/lib/x64;$SDK/Lib/$SDKVER/ucrt/x64;$SDK/Lib/$SDKVER/um/x64"
export INCLUDE="$MSVC/include;$SDK/Include/$SDKVER/ucrt;$SDK/Include/$SDKVER/um;$SDK/Include/$SDKVER/shared"
exec "$@"
