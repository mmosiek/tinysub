#!/bin/bash
# Builds Piper into the folder "piper". The official downloads for macOS lack libraries and are for Intel only.
set -euo pipefail

version=2023.11.14-2
work="$(mktemp -d)"
# Newer versions of CMake refuse the old build files without this.
export CMAKE_POLICY_VERSION_MINIMUM=3.5 MACOSX_DEPLOYMENT_TARGET=15.0

curl -fsSL --retry 3 "https://github.com/rhasspy/piper/archive/refs/tags/$version.tar.gz" | tar -xz -C "$work"
cmake -S "$work/piper-$version" -B "$work/build" -DCMAKE_BUILD_TYPE=Release
cmake --build "$work/build" --target piper

rm -rf piper
mkdir piper
cp "$work/build/piper" piper
for name in libespeak-ng.1.dylib libpiper_phonemize.1.dylib libonnxruntime.1.14.1.dylib; do
  cp -L "$work/build/pi/lib/$name" piper
done
cp -R "$work/build/pi/share/espeak-ng-data" "$work/build/pi/share/libtashkeel_model.ort" piper
install_name_tool -add_rpath @executable_path piper/piper
codesign --force --sign - piper/*.dylib piper/piper
