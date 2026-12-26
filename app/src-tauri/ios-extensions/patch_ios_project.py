"""Patch Tauri-generated iOS XcodeGen project.yml to embed OKayLyricLiveActivityExtension."""

import json
import shutil
import sys
from pathlib import Path

import yaml


def read_tauri_version(gen_apple: Path) -> str:
    conf = gen_apple.parents[1] / "tauri.conf.json"
    if conf.is_file():
        try:
            ver = json.loads(conf.read_text(encoding="utf-8")).get("version")
            if isinstance(ver, str) and ver.strip():
                return ver.strip()
        except Exception:
            pass
    return "0.4.1"


def main() -> None:
    if len(sys.argv) < 3:
        print("Usage: patch_ios_project.py <gen_apple_dir> <extensions_src_dir>", file=sys.stderr)
        sys.exit(2)

    gen_apple = Path(sys.argv[1]).resolve()
    ext_src = Path(sys.argv[2]).resolve() / "OKayLyricLiveActivity"
    project_yml = gen_apple / "project.yml"
    if not project_yml.is_file():
        print(f"Missing project.yml at {project_yml}", file=sys.stderr)
        sys.exit(1)

    ext_dst = gen_apple / "OKayLyricLiveActivity"
    if ext_dst.exists():
        shutil.rmtree(ext_dst)
    shutil.copytree(ext_src, ext_dst)

    data = yaml.safe_load(project_yml.read_text(encoding="utf-8"))
    targets = data.setdefault("targets", {})
    packages = data.setdefault("packages", {})

    # Use standalone zero-dependency SwiftPM package shared by main app and widget extension
    pkg_key = "OKayLyricLiveAttributes"
    packages[pkg_key] = {"path": "../../../../plugins/tauri-plugin-mobile-bridge/ios-live-attributes"}

    app_target_name = None
    for name, cfg in targets.items():
        if isinstance(cfg, dict) and cfg.get("type") == "application":
            app_target_name = name
            break
    if app_target_name is None:
        print(f"No application target found in {project_yml}: {list(targets.keys())}", file=sys.stderr)
        sys.exit(1)

    app_cfg = targets[app_target_name]
    app_settings = app_cfg.get("settings", {}).get("base", {})
    bundle_id = app_settings.get("PRODUCT_BUNDLE_IDENTIFIER", "com.okayjh.okaylyric")
    marketing_ver = app_settings.get("MARKETING_VERSION") or read_tauri_version(gen_apple)
    build_ver = app_settings.get("CURRENT_PROJECT_VERSION", "1")

    # Preserve privacy & Live Activity keys inside XcodeGen's app info properties so xcodegen never drops them
    if isinstance(app_cfg.get("info"), dict):
        props = app_cfg["info"].setdefault("properties", {})
        props.setdefault(
            "NSMicrophoneUsageDescription",
            "用于识别周围环境与扬声器播放的音乐，以便实时同步歌词",
        )
        props.setdefault(
            "NSAppleMusicUsageDescription",
            "用于读取本机音乐当前播放曲目与进度，辅助实时同步歌词",
        )
        props.setdefault(
            "NSLocalNetworkUsageDescription",
            "用于在局域网内发现并与电脑或其他手机互相共享实时歌词",
        )
        props["NSSupportsLiveActivities"] = True
        props["NSSupportsLiveActivitiesFrequentUpdates"] = True
        bg_modes = props.get("UIBackgroundModes")
        if not isinstance(bg_modes, list):
            bg_modes = []
        if "audio" not in bg_modes:
            bg_modes.append("audio")
        props["UIBackgroundModes"] = bg_modes

    ext_target = "OKayLyricLiveActivityExtension"
    targets[ext_target] = {
        "type": "app-extension",
        "platform": "iOS",
        "deploymentTarget": "16.2",
        "sources": [
            {
                "path": "OKayLyricLiveActivity",
                "excludes": ["Info.plist"],
            }
        ],
        "settings": {
            "base": {
                "PRODUCT_BUNDLE_IDENTIFIER": f"{bundle_id}.LiveActivity",
                "PRODUCT_NAME": ext_target,
                "PRODUCT_MODULE_NAME": ext_target,
                "INFOPLIST_FILE": "OKayLyricLiveActivity/Info.plist",
                "MARKETING_VERSION": str(marketing_ver),
                "CURRENT_PROJECT_VERSION": str(build_ver),
                "SWIFT_VERSION": "5.0",
                "TARGETED_DEVICE_FAMILY": "1,2",
                "SKIP_INSTALL": "YES",
                "CODE_SIGN_STYLE": "Manual",
                "CODE_SIGNING_ALLOWED": "NO",
                "CODE_SIGNING_REQUIRED": "NO",
                "GENERATE_INFOPLIST_FILE": "NO",
                "APPLICATION_EXTENSION_API_ONLY": "YES",
            }
        },
        "dependencies": [
            {"package": pkg_key, "product": "OKayLyricLiveAttributes"},
            {"sdk": "WidgetKit.framework"},
            {"sdk": "SwiftUI.framework"},
            {"sdk": "ActivityKit.framework"},
        ],
    }

    deps = app_cfg.setdefault("dependencies", [])
    if not any(isinstance(d, dict) and d.get("target") == ext_target for d in deps):
        deps.append(
            {
                "target": ext_target,
                "embed": True,
                "codeSign": False,
            }
        )

    project_yml.write_text(
        yaml.safe_dump(data, sort_keys=False, allow_unicode=True),
        encoding="utf-8",
        newline="\n",
    )
    print(f"Patched {project_yml}: embedded {ext_target} into {app_target_name} using package {pkg_key}")


if __name__ == "__main__":
    main()
