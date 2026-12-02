#!/usr/bin/env python3
"""Write the settings app's translations as JSON for the Windows settings page.

The catalogs live in ui/mousetouch-settings (the GTK app). The Windows page
(src/win/ui/index.html) shows many of the same strings, so it reads them from
src/win/ui/i18n.json, generated here. Run after changing a translation:

    python scripts/export-ui-i18n.py
"""
import ast
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
tree = ast.parse((ROOT / "ui" / "mousetouch-settings").read_text(encoding="utf-8"))
catalog, langs = {}, []
for node in tree.body:
    if isinstance(node, ast.Assign) and len(node.targets) == 1:
        target = node.targets[0]
        if isinstance(target, ast.Subscript) and getattr(target.value, "id", "") == "CATALOG":
            catalog[ast.literal_eval(target.slice)] = ast.literal_eval(node.value)
        elif getattr(target, "id", "") == "LANGS":
            langs = [list(entry) for entry in ast.literal_eval(node.value)]
out = ROOT / "src" / "win" / "ui" / "i18n.json"
out.write_text(json.dumps({"langs": langs, "catalog": catalog}, ensure_ascii=False, separators=(",", ":")) + "\n",
               encoding="utf-8", newline="\n")
print(f"{out}: {len(langs)} locales, {len(catalog)} catalogs")
