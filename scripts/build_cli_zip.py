#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Ramaria 独立 CLI 发行包构建脚本（Windows x64）。

职责:
- 解析 `ramaria-cli` 版本号（`cargo metadata` 优先，`Cargo.toml` 回退）；
- 构建 release 版 `ramaria.exe`；
- 打包 `Ramaria_<版本>_cli_x64.zip`（含 exe 与中文说明 `README-CLI.txt`）；
- 打印 zip 绝对路径、字节数与 SHA-256，供发行说明回填。

用法:
- python scripts/build_cli_zip.py
- python scripts/build_cli_zip.py --root f:/Ramaria-s/main --out-dir f:/tmp/cli-dist

退出码: 0 成功；1 构建失败；2 用法 / 环境错误。
"""

import argparse
import hashlib
import json
import locale
import re
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

CLI_PACKAGE = "ramaria-cli"
EXE_NAME = "ramaria.exe"


class SetupError(Exception):
    """用法或环境错误，统一触发退出码 2。"""


class BuildError(Exception):
    """构建或产物错误，统一触发退出码 1。"""


def reconfigure_streams() -> None:
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is None:
            continue
        encoding = (getattr(stream, "encoding", None) or "").lower()
        if "utf-8" in encoding:
            continue
        try:
            reconfigure(encoding="utf-8", errors="replace")
        except (ValueError, OSError):
            pass


def decode_console(data: bytes) -> str:
    for encoding in ("utf-8", locale.getpreferredencoding(False), "mbcs"):
        try:
            return data.decode(encoding)
        except (UnicodeDecodeError, LookupError):
            continue
    return data.decode("utf-8", errors="replace")


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="构建 Ramaria 独立 CLI 发行包（Windows x64 zip）。",
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument(
        "--root",
        default=str(Path(__file__).resolve().parent.parent),
        help="仓库根目录（默认取脚本所在目录的上一级）",
    )
    parser.add_argument(
        "--out-dir",
        default=None,
        help="zip 输出目录（默认 <root>/target/cli-dist）",
    )
    args = parser.parse_args()
    if args.out_dir is None:
        args.out_dir = str(Path(args.root) / "target" / "cli-dist")
    return args


def workspace_version(manifest: Path) -> str:
    if not manifest.is_file():
        raise SetupError("找不到 %s" % manifest)
    in_section = False
    for raw in manifest.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if line.startswith("[") and line.endswith("]"):
            in_section = line == "[workspace.package]"
            continue
        if not in_section or not line or line.startswith("#"):
            continue
        match = re.match(r'version\s*=\s*"([^"]+)"', line)
        if match:
            return match.group(1)
    raise SetupError("无法从 %s 的 [workspace.package] 解析版本号" % manifest)


def resolve_version(root: Path) -> str:
    """优先用 cargo metadata 取 ramaria-cli 的版本，失败回退 workspace 版本。"""
    cargo = shutil.which("cargo")
    if cargo is not None:
        proc = None
        try:
            proc = subprocess.run(
                [cargo, "metadata", "--no-deps", "--format-version", "1"],
                cwd=str(root),
                capture_output=True,
                timeout=300,
            )
        except (OSError, subprocess.SubprocessError):
            proc = None
        if proc is not None and proc.returncode == 0:
            try:
                data = json.loads(decode_console(proc.stdout))
            except ValueError:
                data = {}
            for package in data.get("packages") or []:
                if package.get("name") == CLI_PACKAGE:
                    version = str(package.get("version") or "").strip()
                    if version:
                        return version
    return workspace_version(root / "Cargo.toml")


def run_build(root: Path) -> Path:
    cargo = shutil.which("cargo")
    if cargo is None:
        raise SetupError("未找到 cargo；请先安装 Rust 工具链")
    command = [cargo, "build", "--release", "-p", CLI_PACKAGE]
    print("[build] 命令 %s（cwd=%s）" % (" ".join(command), root))
    result = subprocess.run(command, cwd=str(root))
    if result.returncode != 0:
        raise BuildError("cargo build 失败（退出码 %d）" % result.returncode)
    exe = root / "target" / "release" / EXE_NAME
    if not exe.is_file():
        raise BuildError("未找到预期产物: %s" % exe)
    return exe


def readme_text(version: str) -> str:
    return """Ramaria CLI {version}（Windows x64 独立发行包）

文件
- ramaria.exe  CLI 可执行文件，单文件运行，无需安装。

数据目录解析链（按顺序取第一个可用来源）
1. --db <路径>
2. RAMARIA_DB_PATH 环境变量
3. RAMARIA_DATA_DIR 环境变量指向目录下的 ramaria.db
4. %APPDATA%\\Ramaria\\data\\ramaria.db

说明
- 不再默认读取当前工作目录的 data/ramaria.db。
- 相对路径按当前工作目录解析；数据库父目录不存在时首次运行自动创建。
- 需要与桌面端共用记忆时，把 --db 指向桌面端数据库（默认 %APPDATA%\\Ramaria\\data\\ramaria.db）。
- 查看版本: ramaria.exe --version

常用命令
- ramaria.exe status
- ramaria.exe ask "你好"
- ramaria.exe chat
- ramaria.exe memory l1 --limit 10
- ramaria.exe --db D:\\Ramaria\\data\\ramaria.db status

MCP 接入示例（路径替换为解压后的绝对路径）
{{
  "mcpServers": {{
    "ramaria": {{
      "command": "C:\\\\path\\\\to\\\\ramaria.exe",
      "args": ["mcp", "serve", "--db", "C:\\\\path\\\\to\\\\ramaria.db"]
    }}
  }}
}}

隐私
- API key 只保存在系统凭据库（Windows 凭据管理器），不写入本目录文件。
- 对话原文只保存在本机数据库；导出与诊断产物默认脱敏。
""".format(version=version)


def build_zip(out_dir: Path, exe: Path, version: str) -> Path:
    out_dir.mkdir(parents=True, exist_ok=True)
    zip_path = out_dir / ("Ramaria_%s_cli_x64.zip" % version)
    with zipfile.ZipFile(zip_path, "w", zipfile.ZIP_DEFLATED) as archive:
        archive.write(exe, arcname=EXE_NAME)
        archive.writestr("README-CLI.txt", readme_text(version))
    return zip_path


def sha256_of(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest().upper()


def main() -> int:
    reconfigure_streams()
    args = parse_args()
    root = Path(args.root).resolve()
    if not (root / "crates" / CLI_PACKAGE / "Cargo.toml").is_file():
        raise SetupError("--root 不是 Ramaria 仓库根目录: %s" % root)
    out_dir = Path(args.out_dir).resolve()

    version = resolve_version(root)
    print("[build] 版本 %s" % version)

    exe = run_build(root)
    print("[build] 可执行文件 %s" % exe)

    zip_path = build_zip(out_dir, exe, version)
    size = zip_path.stat().st_size
    print("")
    print("[ok] 产物 %s" % zip_path)
    print("[ok] 大小 %d 字节（%.1f MB）" % (size, size / (1024 * 1024)))
    print("[ok] SHA-256 %s" % sha256_of(zip_path))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except SetupError as error:
        print("[error] %s" % error, file=sys.stderr)
        sys.exit(2)
    except BuildError as error:
        print("[error] %s" % error, file=sys.stderr)
        sys.exit(1)
