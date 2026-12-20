bl_info = {
    "name": "TD-Tool: Addon Dependency Checker",
    "author": "W. Scott Meador (renderwalk)",
    "version": (0, 5, 0),
    "blender": (4, 0, 0),
    "location": "3D View > N-Panel > TD-Tool",
    "description": "Export required third-party Blender addons for a scene and validate render nodes before rendering.",
    "category": "Pipeline",
}

import json
import os
import sys
import addon_utils
import bpy


def _manifest_path() -> str:
    if not bpy.data.filepath:
        return ""
    stem, _ = os.path.splitext(bpy.data.filepath)
    return f"{stem}_dependencies.json"


def _gather_enabled_addons() -> list[dict]:
    builtin_root = os.path.abspath(bpy.utils.resource_path("LOCAL"))
    results = []
    for mod in addon_utils.modules():
        module_name = mod.__name__
        enabled, _loaded = addon_utils.check(module_name)
        if not enabled:
            continue
        mod_file = os.path.abspath(getattr(mod, "__file__", "") or "")
        is_builtin = mod_file.startswith(builtin_root) if mod_file else False
        info = addon_utils.module_bl_info(mod)
        version = info.get("version", ())
        results.append({
            "module": module_name,
            "name": info.get("name", module_name),
            "version": ".".join(str(v) for v in version) if version else "unknown",
            "category": info.get("category", ""),
            "is_builtin": is_builtin,
        })
    results.sort(key=lambda item: (item["is_builtin"], item["name"].lower()))
    return results


class TDTOOL_OT_export_dependencies(bpy.types.Operator):
    bl_idname = "tdtool.export_dependencies"
    bl_label = "Export Scene Dependencies"
    bl_description = "Save Blender version, render engine, and enabled third-party addons to a sidecar JSON manifest"

    def execute(self, context):
        manifest_path = _manifest_path()
        if not manifest_path:
            self.report({"ERROR"}, "Save the .blend file before exporting dependencies.")
            return {"CANCELLED"}

        addons = _gather_enabled_addons()
        third_party = [a for a in addons if not a["is_builtin"]]

        payload = {
            "blend_file": os.path.basename(bpy.data.filepath),
            "blender_version": bpy.app.version_string,
            "python_version": sys.version.split()[0],
            "render_engine": context.scene.render.engine,
            "third_party_addons": third_party,
            "builtin_addons": [a for a in addons if a["is_builtin"]],
        }

        with open(manifest_path, "w", encoding="utf-8") as f:
            json.dump(payload, f, indent=2)

        self.report(
            {"INFO"},
            f"Exported {len(third_party)} third-party addon dependency(s) to {os.path.basename(manifest_path)}",
        )
        return {"FINISHED"}


class TDTOOL_OT_verify_dependencies(bpy.types.Operator):
    bl_idname = "tdtool.verify_dependencies"
    bl_label = "Verify Machine Dependencies"
    bl_description = "Compare this machine's installed Blender addons against the scene's sidecar dependency manifest"

    def execute(self, context):
        manifest_path = _manifest_path()
        if not manifest_path or not os.path.isfile(manifest_path):
            self.report({"ERROR"}, "No dependency manifest found next to this .blend file. Export one first.")
            return {"CANCELLED"}

        with open(manifest_path, "r", encoding="utf-8") as f:
            data = json.load(f)

        required = data.get("third_party_addons", [])
        enabled_modules = {a["module"] for a in _gather_enabled_addons()}
        missing = [a for a in required if a["module"] not in enabled_modules]

        if missing:
            names = ", ".join(f"{a['name']} ({a['module']})" for a in missing)
            self.report({"WARNING"}, f"Missing {len(missing)} required addon(s): {names}")
        else:
            self.report(
                {"INFO"},
                f"All {len(required)} required third-party addon(s) are enabled on this computer.",
            )
        return {"FINISHED"}


class TDTOOL_PT_deps_panel(bpy.types.Panel):
    bl_label = "TD-Tool Dependencies"
    bl_idname = "TDTOOL_PT_deps_panel"
    bl_space_type = "VIEW_3D"
    bl_region_type = "UI"
    bl_category = "TD-Tool"

    def draw(self, context):
        layout = self.layout
        layout.operator(TDTOOL_OT_export_dependencies.bl_idname, icon="EXPORT")
        layout.operator(TDTOOL_OT_verify_dependencies.bl_idname, icon="CHECKMARK")


def register():
    bpy.utils.register_class(TDTOOL_OT_export_dependencies)
    bpy.utils.register_class(TDTOOL_OT_verify_dependencies)
    bpy.utils.register_class(TDTOOL_PT_deps_panel)


def unregister():
    bpy.utils.unregister_class(TDTOOL_PT_deps_panel)
    bpy.utils.unregister_class(TDTOOL_OT_verify_dependencies)
    bpy.utils.unregister_class(TDTOOL_OT_export_dependencies)


if __name__ == "__main__":
    register()
