# TD-Tool Companion Blender Addons

Install either `.py` file directly in Blender via **Edit → Preferences → Add-ons → Install from Disk...** (Blender 4.0+):

1. **`td_tool_collect_assets.py`** — Copies all external images/textures, linked `.blend` libraries, fonts, movie clips, and sounds into the TD-Tool project directories (`Textures/`, `SourceImages/`, `Blender/Libraries/`, `Assets/Fonts/`), converts file paths to relative paths, and writes a `td_collected_assets.json` manifest.
2. **`td_tool_dependency_check.py`** — Exports `<scene>_dependencies.json` listing the Blender version, render engine, and all enabled third-party addons/extensions, and lets you validate any render machine before rendering to catch missing addons.

Both addons appear in the **3D Viewport → N-Panel → TD-Tool** tab (and Asset Collection also appears in **File → External Data**).
