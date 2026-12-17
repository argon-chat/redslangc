"""Compile the codegen fixtures twice with the packaged CLI and save raw DXIL for comparison."""

import base64
import json
from pathlib import Path
import re
import subprocess
import sys


def group(*entries):
    return {"entries": entries}


def binding(index, visibility, **kind):
    return {"binding": index, "visibility": visibility, **kind}


def compute_buffer(index, kind, dynamic=False):
    return binding(index, 4, buffer={"type": kind, "hasDynamicOffset": dynamic})


cases = {
    "compute": {
        "layout": {"bindGroupLayouts": [
            group(compute_buffer(0, "read-only-storage"), compute_buffer(1, "storage"),
                  compute_buffer(2, "uniform", True)),
            group(compute_buffer(0, "storage"), compute_buffer(4, "read-only-storage", True)),
        ]},
    },
    "scene": {
        "layout": {"bindGroupLayouts": [
            group(binding(0, 3, buffer={})),
            group(binding(0, 2, texture={}), binding(3, 2, sampler={}), binding(7, 2, buffer={})),
            group(binding(1, 2, texture={}), binding(2, 2, sampler={}),
                  binding(5, 2, texture={}), binding(6, 2, sampler={})),
        ]},
    },
    "depth": {"capabilities": ["EARLY_DEPTH_TEST"]},
    "features": {
        "capabilities": ["IMMEDIATES", "TEXTURE_AND_SAMPLER_BINDING_ARRAY"],
        "layout": {
            "immediateSize": 16,
            "bindGroupLayouts": [
                group(binding(0, 4, texture={}, count=3), compute_buffer(2, "storage")),
            ],
        },
    },
    "transcendentals": {
        "capabilities": ["FLOAT64"],
        "layout": {"bindGroupLayouts": [group(compute_buffer(0, "storage"))]},
        "text": True,
    },
    "storage": {
        "layout": {"bindGroupLayouts": [
            group(binding(0, 4, storageTexture={"access": "write-only"}),
                  binding(1, 4, storageTexture={"access": "read-only"})),
            None,
            group(compute_buffer(3, "read-only-storage")),
        ]},
    },
}


def compile_dxil(exe, name, options):
    wgsl = Path(f"crates/redslang/tests/fixtures/codegen/{name}.wgsl").read_text()
    request = {"codegen": {"wgsl": wgsl, "backends": ["dxil"], **options}}
    result = subprocess.run([exe, "--request", "-"], input=json.dumps(request),
                            stdout=subprocess.PIPE, text=True)
    if result.returncode:
        raise SystemExit(f"{name}: exit {result.returncode}: {result.stdout}")
    output = json.loads(result.stdout)["codegen"]
    if output["unavailable"] or not output["entry-points"]:
        raise SystemExit(f"{name}: {output}")
    blobs = {}
    for entry in output["entry-points"]:
        if entry["no-blob"] or not entry["dxil"]:
            raise SystemExit(f"{name}: {entry}")
        for i, blob in enumerate(entry["dxil"]):
            key = f"{name}-{entry['name']}-{i}.dxil"
            code = base64.b64decode(blob["code"], validate=True)
            if name == "transcendentals":
                for op in ("sin", "cos", "tan", "asin", "acos", "exp2", "log2"):
                    if len(re.findall(rf"\b{op}\(", blob["hlsl"])) != 2:
                        raise SystemExit(f"{key}: {op} must reach DXC in both expressions")
            if len(code) < 20 or code[:4] != b"DXBC" or code[4:20] in (bytes(16), b"\x02" * 16):
                raise SystemExit(f"{key}: missing signed DXIL container")
            blobs[key] = code
    print(name, output["targets"]["dxil"]["dxc"], *blobs)
    return blobs


exe, directory = sys.argv[1:]
out = Path(directory)
out.mkdir()
for name, options in cases.items():
    first = compile_dxil(exe, name, options)
    second = compile_dxil(exe, name, options)
    if first != second:
        raise SystemExit(f"{name}: different DXIL on repeated runs")
    for key, code in first.items():
        (out / key).write_bytes(code)
