#!/usr/bin/env bash
# The two searches of docs/code-review/README.md. They print code for a
# reviewer to read; a hit is a prompt, not a verdict, so this always exits 0.
set -uo pipefail

echo "== unsafe (UNSAFE-1: only allowed in the platform crate)"
rg -n 'unsafe' crates/ || echo "no hits"
echo "== patterns to check against ERR-5, ERR-7, ASYNC-5, SEC-1, LOG-1"
rg -n 'unwrap\(\)|unbounded_channel|\.lines\(\)|eprintln!|println!|let _ =|\.ok\(\)' crates/ --glob '!**/tests/**' || echo "no hits"
