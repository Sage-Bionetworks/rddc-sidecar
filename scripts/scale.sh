#!/usr/bin/env bash
# Scale check (spec section 9): build an N-file C-CDA batch, then time
# generate and validate (no checksums, then checksums) and report peak RSS.
#
# Usage: scripts/scale.sh [N] [WORKDIR]   (default 120000, a temp directory)
set -euo pipefail
n=${1:-120000}
work=${2:-$(mktemp -d)}
bin=${RDDC_SIDECAR:-target/release/rddc-sidecar}
batch="$work/batch"
mkdir -p "$batch"
python3 -I - "$batch" "$n" <<'PY'
import os, sys
root, n = sys.argv[1], int(sys.argv[2])
doc = """<?xml version="1.0"?>
<ClinicalDocument xmlns="urn:hl7-org:v3">
  <templateId root="2.16.840.1.113883.10.20.22.1.1" extension="2015-08-01"/>
  <templateId root="2.16.840.1.113883.10.20.22.1.2" extension="2015-08-01"/>
  <recordTarget><patientRole><id root="2.16.840.1.113883.19.5" extension="P{:07d}"/></patientRole></recordTarget>
  <component><structuredBody/></component>
</ClinicalDocument>
"""
for i in range(n):
    d = os.path.join(root, "ccda", f"{i // 1000:04d}")
    if i % 1000 == 0:
        os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, f"doc_{i:07d}.xml"), "w") as f:
        f.write(doc.format(i % (n // 2 or 1)))
PY
common=(--contributor-id ta2-site-a --contributor-contact data@site-a.example --source-id src-1 --bucket rddc-deposit --prefix '{sourceId}/{batchId}/'
        --batch-id scale --attest-direct-identifiers-removed --quiet --output "$work/sidecar.json" --force)
measure() { /usr/bin/time -f "  %e s, %M KiB peak RSS" "$@" > /dev/null || true; }
echo "generate ($n files)"; measure "$bin" generate "$batch" "${common[@]}"
ls -l "$work/sidecar.json" | awk '{print "  sidecar " $5 " bytes"}'
echo "validate --no-checksums"; measure "$bin" validate "$work/sidecar.json" --data-dir "$batch" --no-checksums --quiet
echo "validate --no-data"; measure "$bin" validate "$work/sidecar.json" --no-data --quiet
echo "validate (checksums)"; measure "$bin" validate "$work/sidecar.json" --data-dir "$batch" --quiet
echo "workdir: $work"
