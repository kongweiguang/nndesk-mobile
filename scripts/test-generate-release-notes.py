#!/usr/bin/env python3
# @author kongweiguang
"""针对 nndesk-mobile/scripts/generate-release-notes.py 的自动化自检。"""

from __future__ import annotations

import importlib.util
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "generate-release-notes.py"

spec = importlib.util.spec_from_file_location("mobile_generate_release_notes", SCRIPT)
assert spec is not None and spec.loader is not None
notes_mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notes_mod)


def _git(repo: Path, *args: str) -> None:
    """在测试临时仓库执行 git 命令并固定提交者身份。"""
    subprocess.run(
        [
            "git",
            "-c",
            "user.name=Test User",
            "-c",
            "user.email=test@example.com",
            *args,
        ],
        cwd=repo,
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )


def main() -> None:
    """验证首次发布无上一标签场景与跨标签区间分类、去重与产物清单输出。"""
    assert notes_mod.classify("feat(android-session): 实现沉浸式远控视窗") == (
        "新功能",
        "实现沉浸式远控视窗",
    )
    assert notes_mod.classify("fix(ios-ui): 修复输入响应器竞态") == (
        "修复",
        "修复输入响应器竞态",
    )
    assert notes_mod.classify("chore(release): 同步版本号至 0.1.0") is None

    with tempfile.TemporaryDirectory(prefix="nndesk-mobile-notes-test-") as tmp:
        repo = Path(tmp) / "repo"
        repo.mkdir()
        _git(repo, "init")
        (repo / "README.md").write_text("init\n", encoding="utf-8")
        _git(repo, "add", "README.md")
        _git(repo, "commit", "-m", "feat(android): 首个移动端版本")
        _git(repo, "tag", "v0.1.0")

        first_out = Path(tmp) / "v0.1.0.md"
        subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--tag",
                "v0.1.0",
                "--repository",
                str(repo),
                "--out",
                str(first_out),
            ],
            check=True,
        )
        first_md = first_out.read_text(encoding="utf-8")
        assert "## nnDesk Mobile v0.1.0" in first_md
        assert "### 新功能\n\n- 首个移动端版本" in first_md
        assert "nnDesk-Mobile-v0.1.0-android-arm64-v8a.apk" in first_md
        assert "nnDesk-Mobile-v0.1.0-android-x86_64.apk" in first_md
        assert "nnDesk-Mobile-v0.1.0-android-universal.apk" in first_md
        assert "nnDesk-Mobile-v0.1.0-ios-arm64-unsigned.ipa" in first_md
        assert "Full Changelog" not in first_md

        (repo / "README.md").write_text("v0.1.1\n", encoding="utf-8")
        _git(repo, "add", "README.md")
        _git(repo, "commit", "-m", "fix(ios): 修复后台恢复帧丢弃")
        _git(repo, "tag", "v0.1.1")

        second_out = Path(tmp) / "v0.1.1.md"
        subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--tag",
                "v0.1.1",
                "--repository",
                str(repo),
                "--out",
                str(second_out),
            ],
            check=True,
        )
        second_md = second_out.read_text(encoding="utf-8")
        assert "### 修复\n\n- 修复后台恢复帧丢弃" in second_md
        assert "首个移动端版本" not in second_md
        assert "compare/v0.1.0...v0.1.1" in second_md

    print("nndesk-mobile generate-release-notes.py self-tests passed.")


if __name__ == "__main__":
    main()
