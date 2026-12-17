#!/usr/bin/env bash
# usage: scripts/build-dxc.sh <work-dir> <out-dir>
set -euo pipefail

tag=v1.9.2609
commit=01b62ad47db7dee3dd33f90e7339cf9e860b3f93
src="$1/src"
build="$1/build"
out=$2
licenses="$(dirname "$0")/../licenses/dxc"

# GetCommitInfo.py embeds the revision count in IDxcVersionInfo2.
git clone --quiet --single-branch --branch "$tag" https://github.com/microsoft/DirectXShaderCompiler.git "$src"
if [ "$(git -C "$src" rev-parse HEAD)" != "$commit" ]; then
  echo "DirectXShaderCompiler $tag must resolve to $commit" >&2
  exit 1
fi
git -C "$src" submodule update --init --recursive --depth 1

# DXC copies this header into both the Windows resources and llvm.ident in DXIL.
version="$src/utils/version/version.inc"
grep -Fq "#define RC_FILE_VERSION \"${tag#v}.0\"" "$version"
printf '%s\n' \
  '#undef RC_COMPANY_NAME' '#define RC_COMPANY_NAME "Argon Chat"' \
  '#undef RC_PRODUCT_NAME' '#define RC_PRODUCT_NAME "redslang DXC"' \
  '#undef RC_FILE_DESCRIPTION' '#define RC_FILE_DESCRIPTION "DirectX Shader Compiler for redslang"' \
  '#undef RC_PRODUCT_VERSION' "#define RC_PRODUCT_VERSION \"${tag#v}.0 (${commit:0:9})\"" \
  '#undef HLSL_TOOL_NAME' '#define HLSL_TOOL_NAME "redslang-dxc"' >> "$version"

case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*)
    library=bin/dxcompiler.dll
    flags=(-DLLVM_USE_CRT_RELEASE=MT -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded)
    ;;
  Darwin)
    library=lib/libdxcompiler.dylib
    flags=(-DCMAKE_OSX_DEPLOYMENT_TARGET=11.0 -DCMAKE_SHARED_LINKER_FLAGS=-Wl,-x)
    ;;
  Linux)
    library=lib/libdxcompiler.so
    flags=(-DCMAKE_SHARED_LINKER_FLAGS=-Wl,-s)
    ;;
esac

cmake -S "$src" -B "$build" -G Ninja -C "$src/cmake/caches/PredefinedParams.cmake" \
  -DCMAKE_BUILD_TYPE=Release -DHLSL_ENABLE_FIXED_VER=ON -DCMAKE_POLICY_VERSION_MINIMUM=3.5 \
  -DHLSL_INCLUDE_TESTS=OFF -DLLVM_INCLUDE_TESTS=OFF -DSPIRV_BUILD_TESTS=OFF \
  -DSPIRV_WERROR=OFF -DLLVM_PARALLEL_LINK_JOBS=1 "${flags[@]}"
cmake --build "$build" --target dxcompiler --parallel 4

cmp "$version" "$build/utils/version/dxcversion.inc"
mkdir -p "$out/licenses"
cp -L "$build/$library" "$out/"
cp "$licenses"/* "$out/licenses/"
echo "$tag $commit" > "$out/VERSION"
