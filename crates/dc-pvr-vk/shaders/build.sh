#!/usr/bin/env bash
# Compiles GLSL 450 shaders to Vulkan 1.1 SPIR-V and validates each with spirv-val.
# Building dc-pvr-vk requires none of these tools: compiled spv/*.spv are embedded directly.
set -euo pipefail
export LC_ALL=C
cd "$(dirname "$0")"
out=${1:-spv}
mkdir -p "$out"

compile() {
  local name=$1
  local ext=$2
  local out_name=$3
  glslc --target-env=vulkan1.1 -O -o "$out/$out_name.spv" "$name.$ext"
  if command -v spirv-val >/dev/null 2>&1; then
    spirv-val --target-env vulkan1.1 "$out/$out_name.spv"
  fi
}

compile pvr vert pvr_vert
compile pvr frag pvr_frag
compile oit_capture frag oit_capture_frag
compile oit_resolve comp oit_resolve_comp
compile modvol vert modvol_vert
compile modvol frag modvol_frag
compile fullscreen vert fullscreen_vert
compile shadow_apply frag shadow_apply_frag
compile fxaa comp fxaa_comp
compile present comp present_comp
