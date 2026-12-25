#!/usr/bin/env python3
"""Adds fake types to a .probe folder, at the scale of a large pack.

This is NOT ProbeJS output: only the number of classes and identifiers is
realistic, to stress the language server.
Usage: synthetic-types.py <existing .probe folder> [classes] [items]
"""
import sys
from pathlib import Path

if len(sys.argv) < 2 or not Path(sys.argv[1]).is_dir():
    sys.exit(__doc__)
probe = Path(sys.argv[1])
classes = int(sys.argv[2]) if len(sys.argv) > 2 else 12000
items = int(sys.argv[3]) if len(sys.argv) > 3 else 25000

package = probe / "@package" / "synthetic"
package.mkdir(parents=True, exist_ok=True)
for i in range(classes):
    others = [(i * 7 + k) % classes for k in range(1, 4)]
    imports = "".join(f'import {{ $C{o} }} from "@package/synthetic/C{o}"\n' for o in others)
    methods = "".join(
        f"  method{m}(a: $C{others[m % 3]}, b: string): $C{others[(m + 1) % 3]}\n" for m in range(20)
    )
    (package / f"C{i}.d.ts").write_text(f"{imports}export class $C{i} {{\n{methods}  field: number\n}}\n")

ids = "\n".join(f'  | "mod{i % 400}:item_{i}"' for i in range(items))
(probe / "@special" / "synthetic.d.ts").write_text(
    f"type SyntheticItem =\n{ids}\ndeclare function syntheticItem(id: SyntheticItem): void\n"
)
