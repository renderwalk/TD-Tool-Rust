bl_info = {
    "name": "TD-Tool: Collect Project Assets",
    "author": "W. Scott Meador (renderwalk)",
    "version": (0, 5, 0),
    "blender": (4, 0, 0),
    "location": "File > External Data > TD-Tool Collect Assets, and 3D View > N-Panel > TD-Tool",
    "description": "Collect external textures, linked libraries, fonts, and media into the TD-Tool project folder and convert paths to relative.",
    "category": "Pipeline",
}

import json
import os
import shutil
import bpy


def _detect_project_root(blend_path: str) -> str:
    blend_dir = os.path.dirname(os.path.abspath(blend_path))
    parent = os.path.dirname(blend_dir)
    if os.path.basename(blend_dir).lower() in ("blender", "03_scenes", "scenes", "projects"):
        return parent
    return blend_dir


def _ensure_subdir(root: str, preferred: tuple[str, ...]) -> str:
    for name in preferred:
        candidate = os.path.join(root, name)
        if os.path.isdir(candidate):
            return candidate
    target = os.path.join(root, preferred[0])
    os.makedirs(target, exist_ok=True)
    return target


def _safe_copy(src: str, dest_dir: str) -> tuple[str, bool]:
    """Copy src into dest_dir if not already inside dest_dir. Returns (dest_path, copied)."""
    src_abs = os.path.abspath(src)
    dest_abs_dir = os.path.abspath(dest_dir)
    if os.path.commonpath([src_abs, dest_abs_dir]) == dest_abs_dir:
        return src_abs, False
    dest = os.path.join(dest_abs_dir, os.path.basename(src_abs))
    if not os.path.exists(dest) or os.path.getsize(dest) != os.path.getsize(src_abs):
        shutil.copy2(src_abs, dest)
        return dest, True
    return dest, False


class TDTOOL_OT_collect_assets(bpy.types.Operator):
    bl_idname = "tdtool.collect_assets"
    bl_label = "Collect Assets into Project"
    bl_description = "Copy external textures, libraries, fonts, and media into this TD-Tool project folder and make paths relative"

    def execute(self, context):
        if not bpy.data.filepath:
            self.report({"ERROR"}, "Save the .blend file inside your project folder first.")
            return {"CANCELLED"}

        project_root = _detect_project_root(bpy.data.filepath)
        textures_dir = _ensure_subdir(project_root, ("Textures", "02_Assets/Textures", "SourceImages"))
        media_dir = _ensure_subdir(project_root, ("SourceImages", "Assets/Footage", "Assets"))
        libs_dir = _ensure_subdir(project_root, ("Blender/Libraries", "02_Assets/Models", "Assets"))
        fonts_dir = _ensure_subdir(project_root, ("Assets/Fonts", "Reference"))

        collected = []
        missing = []

        def process_datablocks(collection, dest_dir, kind):
            for item in collection:
                raw_path = getattr(item, "filepath", "")
                if not raw_path or getattr(item, "packed_file", None) is not None:
                    continue
                abs_path = bpy.path.abspath(raw_path)
                if not os.path.isfile(abs_path):
                    missing.append({"kind": kind, "name": item.name, "path": abs_path})
                    continue
                dest, copied = _safe_copy(abs_path, dest_dir)
                item.filepath = bpy.path.relpath(dest)
                collected.append({
                    "kind": kind,
                    "name": item.name,
                    "source": abs_path,
                    "destination": dest,
                    "copied": copied,
                })

        process_datablocks(bpy.data.images, textures_dir, "image")
        process_datablocks(bpy.data.libraries, libs_dir, "library")
        process_datablocks(bpy.data.fonts, fonts_dir, "font")
        process_datablocks(bpy.data.movieclips, media_dir, "movieclip")
        process_datablocks(bpy.data.sounds, media_dir, "sound")

        manifest_path = os.path.join(project_root, "td_collected_assets.json")
        with open(manifest_path, "w", encoding="utf-8") as f:
            json.dump(
                {
                    "blend_file": bpy.data.filepath,
                    "project_root": project_root,
                    "collected_count": len(collected),
                    "missing_count": len(missing),
                    "collected": collected,
                    "missing": missing,
                },
                f,
                indent=2,
            )

        copied_n = sum(1 for c in collected if c["copied"])
        msg = f"TD-Tool: Collected {copied_n} new file(s), remapped {len(collected)} path(s), {len(missing)} missing."
        self.report({"WARNING" if missing else "INFO"}, msg)
        return {"FINISHED"}


class TDTOOL_PT_collect_panel(bpy.types.Panel):
    bl_label = "TD-Tool Assets"
    bl_idname = "TDTOOL_PT_collect_panel"
    bl_space_type = "VIEW_3D"
    bl_region_type = "UI"
    bl_category = "TD-Tool"

    def draw(self, context):
        layout = self.layout
        layout.operator(TDTOOL_OT_collect_assets.bl_idname, icon="PACKAGE")


def _menu_func(self, context):
    self.layout.separator()
    self.layout.operator(TDTOOL_OT_collect_assets.bl_idname, icon="PACKAGE")


def register():
    bpy.utils.register_class(TDTOOL_OT_collect_assets)
    bpy.utils.register_class(TDTOOL_PT_collect_panel)
    bpy.types.TOPBAR_MT_file_external_data.append(_menu_func)


def unregister():
    bpy.types.TOPBAR_MT_file_external_data.remove(_menu_func)
    bpy.utils.unregister_class(TDTOOL_PT_collect_panel)
    bpy.utils.unregister_class(TDTOOL_OT_collect_assets)


if __name__ == "__main__":
    register()
