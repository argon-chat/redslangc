#!/usr/bin/env bash
# Builds Slang as static libraries and packages them in the layout redslang's build.rs links:
#   include/  lib/  link.txt  licenses/
#
# usage: scripts/build-slang.sh <slang-tag> <work-dir> <out-dir> [mt|md]
#   mt|md picks the MSVC runtime (static or DLL CRT); ignored elsewhere.
# On Windows run it from a shell with the MSVC environment (vcvars64 / Launch-VsDevShell).
# Needs git, cmake, ninja and a C++17 compiler.
#
# patches/slang/*.patch are applied to the checkout in order; each says what it changes. VERSION
# says `<release>+redslang.<hash of the patches>`.
set -euo pipefail

tag=$1
work=$2
out=$3
crt=${4:-mt}

src="$work/slang"
build="$work/build-$crt"
patches="$(cd "$(dirname "$0")/.." && pwd)/patches/slang"

if [ ! -d "$src/.git" ]; then
  git clone --quiet --depth 1 --branch "$tag" https://github.com/shader-slang/slang "$src"
fi
wanted=$(git -C "$src" rev-parse -q --verify "refs/tags/$tag^{commit}" || true)
if [ -z "$wanted" ] || [ "$wanted" != "$(git -C "$src" rev-parse HEAD)" ]; then
  echo "build-slang: $src is $(git -C "$src" describe --tags --always), not $tag;" \
    "delete it or use another work directory" >&2
  exit 1
fi
# Only what the compiler library needs. Fetched one at a time: a parallel recursive clone pulls
# slang-rhi and friends, which is slow and runs hosted runners out of memory.
for sub in unordered_dense miniz lz4 cmark vulkan metal-cpp fast_float spirv-headers lua; do
  git -C "$src" submodule update --init --depth 1 "external/$sub"
done

for patch in "$patches"/*.patch; do
  # A work directory reused from an earlier run already has it.
  if git -C "$src" apply --reverse --check "$patch" 2>/dev/null; then continue; fi
  if ! git -C "$src" apply "$patch"; then
    echo "build-slang: $(basename "$patch") does not apply to $src, which has other changes;" \
      "reset it with git -C \"$src\" checkout -- . or use another work directory" >&2
    exit 1
  fi
done
version=${tag#v}+redslang.$(cat "$patches"/*.patch | git hash-object --stdin | cut -c1-8)

case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) os=windows ;;
  Darwin) os=macos ;;
  *) os=linux ;;
esac

runtime=MultiThreaded
if [ "$crt" = md ]; then runtime=MultiThreadedDLL; fi

cmake -S "$src" -B "$build" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_MSVC_RUNTIME_LIBRARY="$runtime" \
  -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
  -DCMAKE_OSX_DEPLOYMENT_TARGET=11.0 \
  -DSLANG_LIB_TYPE=STATIC \
  -DSLANG_EMBED_CORE_MODULE=ON \
  -DSLANG_EMBED_CORE_MODULE_SOURCE=OFF \
  -DSLANG_ENABLE_GFX=OFF \
  -DSLANG_ENABLE_SLANGD=OFF \
  -DSLANG_ENABLE_SLANGC=OFF \
  -DSLANG_ENABLE_SLANGI=OFF \
  -DSLANG_ENABLE_SLANGRT=OFF \
  -DSLANG_ENABLE_SLANG_GLSLANG=OFF \
  -DSLANG_ENABLE_SLANG_PROXY=OFF \
  -DSLANG_ENABLE_TESTS=OFF \
  -DSLANG_ENABLE_EXAMPLES=OFF \
  -DSLANG_ENABLE_REPLAYER=OFF \
  -DSLANG_ENABLE_SLANG_RHI=OFF \
  -DSLANG_ENABLE_DXIL=OFF \
  -DSLANG_SLANG_LLVM_FLAVOR=DISABLE \
  -DSLANG_EXCLUDE_DAWN=ON \
  -DSLANG_EXCLUDE_TINT=ON \
  -DSLANG_ENABLE_CUDA=OFF \
  -DSLANG_ENABLE_OPTIX=OFF \
  -DSLANG_ENABLE_NVAPI=OFF \
  -DSLANG_ENABLE_AFTERMATH=OFF \
  -DSLANG_ENABLE_RELEASE_DEBUG_INFO=OFF \
  -DSLANG_STANDARD_MODULE_DEVELOP_BUILD=OFF
cmake --build "$build" --config Release

rm -rf "$out"
mkdir -p "$out/include" "$out/lib" "$out/licenses"
cp "$src"/include/*.h "$out/include/"
rm -f "$out/include/slang-gfx.h"
tag_header=$(find "$build" -name slang-tag-version.h | head -n 1)
if [ -n "$tag_header" ]; then cp "$tag_header" "$out/include/"; fi

# Link order matters for the Unix linkers: dependents before their dependencies.
libs="slang-compiler compiler-core core miniz lz4 cmark-gfm"
for name in $libs; do
  if [ "$os" = windows ]; then file="$name.lib"; else file="lib$name.a"; fi
  found=$(find "$build" -name "$file" -not -path '*/generators/*' | head -n 1)
  if [ -z "$found" ]; then
    echo "build-slang: $file not found under $build" >&2
    exit 1
  fi
  cp "$found" "$out/lib/$file"
done

case "$os" in
  windows) system="advapi32 shell32 ole32 uuid" ;;
  macos) system="" ;;
  *) system="pthread dl m" ;;
esac
{
  for name in $libs; do echo "static $name"; done
  for name in $system; do echo "system $name"; done
} >"$out/link.txt"

cp "$src/LICENSE" "$out/licenses/slang.txt"
cp "$src/external/miniz/LICENSE" "$out/licenses/miniz.txt"
cp "$src/external/lz4/lib/LICENSE" "$out/licenses/lz4.txt"
cp "$src/external/cmark/COPYING" "$out/licenses/cmark.txt"
cp "$src/external/unordered_dense/LICENSE" "$out/licenses/unordered_dense.txt"
cp "$src/external/fast_float/LICENSE-MIT" "$out/licenses/fast_float.txt"
cp "$src/external/spirv-headers/LICENSE" "$out/licenses/spirv-headers.txt"
cp "$src/external/vulkan/LICENSE.md" "$out/licenses/vulkan-headers.txt"
cp "$src/external/metal-cpp/LICENSE.txt" "$out/licenses/metal-cpp.txt"
mkdir -p "$out/licenses/slang-patches"
cp "$patches"/*.patch "$out/licenses/slang-patches/"
echo "$version" >"$out/VERSION"
